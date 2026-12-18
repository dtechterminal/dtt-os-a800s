//! A minimal mDNS responder (RFC 6762) for `dashcam.local` (CONTRACTS "Camera address"), run
//! only while the camera is on home Wi-Fi. It answers A (and ANY) questions for that one name
//! with the camera's home address and ignores everything else.
//!
//! "Only on home Wi-Fi" holds three ways: netd starts the responder only when the home link
//! has an address, the socket joins the mDNS group only on that address, and packets from
//! outside the home subnet are dropped (the hotspot firewall also drops 5353).
//!
//! Not implemented: probing and conflict resolution (a second DTT camera on the same network
//! would answer for the same name), AAAA and NSEC records.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

pub const HOST: &str = "dashcam.local";
pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const PORT: u16 = 5353;
const TYPE_A: u16 = 1;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
const TTL: u32 = 120;
const LEGACY_TTL: u32 = 10;

/// Where an answer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dest {
    /// To the group (224.0.0.251:5353).
    Multicast,
    /// Back to the sender (unicast-response bit, or a legacy resolver not on port 5353).
    Unicast,
}

fn encode_name(name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + 2);
    for label in name.trim_end_matches('.').split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out
}

/// Reads a (possibly compressed) name at `pos`; returns the lower-case dotted name and the
/// position after it in the original stream.
fn read_name(pkt: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut name = String::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *pkt.get(pos)? as usize;
        if len & 0xc0 == 0xc0 {
            let ptr = ((len & 0x3f) << 8) | *pkt.get(pos + 1)? as usize;
            end.get_or_insert(pos + 2);
            jumps += 1;
            if jumps > 16 || ptr >= pkt.len() {
                return None;
            }
            pos = ptr;
            continue;
        }
        if len & 0xc0 != 0 {
            return None;
        }
        if len == 0 {
            return Some((name, end.unwrap_or(pos + 1)));
        }
        let label = pkt.get(pos + 1..pos + 1 + len)?;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(label).to_ascii_lowercase());
        if name.len() > 255 {
            return None;
        }
        pos += 1 + len;
    }
}

fn u16_at(p: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?]))
}

fn u32_at(p: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *p.get(i)?,
        *p.get(i + 1)?,
        *p.get(i + 2)?,
        *p.get(i + 3)?,
    ]))
}

fn a_record(name: &[u8], ip: Ipv4Addr, class: u16, ttl: u32) -> Vec<u8> {
    let mut r = name.to_vec();
    r.extend_from_slice(&TYPE_A.to_be_bytes());
    r.extend_from_slice(&class.to_be_bytes());
    r.extend_from_slice(&ttl.to_be_bytes());
    r.extend_from_slice(&4u16.to_be_bytes());
    r.extend_from_slice(&ip.octets());
    r
}

/// The unsolicited announcement sent when the responder starts.
pub fn announcement(host: &str, ip: Ipv4Addr) -> Vec<u8> {
    let mut out = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    out.extend(a_record(&encode_name(host), ip, CLASS_IN | 0x8000, TTL));
    out
}

/// The answer to one received packet, if it asks for `host`.
pub fn answer(pkt: &[u8], src_port: u16, host: &str, ip: Ipv4Addr) -> Option<(Dest, Vec<u8>)> {
    let id = u16_at(pkt, 0)?;
    let flags = u16_at(pkt, 2)?;
    if flags & 0x8000 != 0 || flags & 0x7800 != 0 {
        return None; // a response, or not a standard query
    }
    let qd = u16_at(pkt, 4)?;
    let an = u16_at(pkt, 6)?;
    let want = host.trim_end_matches('.').to_ascii_lowercase();
    let mut pos = 12;
    let mut asked = None;
    for _ in 0..qd {
        let (name, p) = read_name(pkt, pos)?;
        let qtype = u16_at(pkt, p)?;
        let qclass = u16_at(pkt, p + 2)?;
        if asked.is_none()
            && name == want
            && (qtype == TYPE_A || qtype == TYPE_ANY)
            && qclass & 0x7fff == CLASS_IN
        {
            asked = Some((pos, p + 4, qclass & 0x8000 != 0));
        }
        pos = p + 4;
    }
    let (qstart, qend, unicast_bit) = asked?;
    // Known-answer suppression: the asker already has our record with at least half its TTL.
    for _ in 0..an {
        let (name, p) = read_name(pkt, pos)?;
        let rtype = u16_at(pkt, p)?;
        let ttl = u32_at(pkt, p + 4)?;
        let rdlen = u16_at(pkt, p + 8)? as usize;
        let rdata = pkt.get(p + 10..p + 10 + rdlen)?;
        if name == want && rtype == TYPE_A && rdata == ip.octets() && ttl >= TTL / 2 {
            return None;
        }
        pos = p + 10 + rdlen;
    }
    let name = encode_name(&want);
    if src_port != PORT {
        // Legacy unicast (RFC 6762 §6.7): echo id and question, no cache-flush bit, short TTL.
        let mut out = id.to_be_bytes().to_vec();
        out.extend_from_slice(&[0x84, 0, 0, 1, 0, 1, 0, 0, 0, 0]);
        let mut q = pkt[qstart..qend].to_vec();
        if pkt[qstart..qend].iter().any(|b| b & 0xc0 == 0xc0) {
            // a compressed question name cannot be copied alone
            q = name.clone();
            q.extend_from_slice(&TYPE_A.to_be_bytes());
            q.extend_from_slice(&CLASS_IN.to_be_bytes());
        }
        out.extend(q);
        out.extend(a_record(&name, ip, CLASS_IN, LEGACY_TTL));
        return Some((Dest::Unicast, out));
    }
    let mut out = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    out.extend(a_record(&name, ip, CLASS_IN | 0x8000, TTL));
    let dest = if unicast_bit {
        Dest::Unicast
    } else {
        Dest::Multicast
    };
    Some((dest, out))
}

fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    let m = crate::dhcp::netmask(prefix);
    u32::from(a) & u32::from(m) == u32::from(b) & u32::from(m)
}

/// A running responder; stops when dropped.
pub struct Responder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    pub local: SocketAddr,
    pub ip: Ipv4Addr,
}

impl Responder {
    /// Answers for `host` with `ip` on the home link (`ip`/`prefix`). `bind` is
    /// `0.0.0.0:5353` on the camera; tests bind loopback with port 0 and no group (`join`).
    pub fn start(
        host: &str,
        ip: Ipv4Addr,
        prefix: u8,
        bind: SocketAddrV4,
        join: bool,
    ) -> io::Result<Responder> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_reuse_address(true)?;
        s.bind(&SocketAddr::V4(bind).into())?;
        if join {
            s.join_multicast_v4(&GROUP, &ip)?;
            s.set_multicast_if_v4(&ip)?;
            s.set_multicast_ttl_v4(255)?;
            s.set_multicast_loop_v4(false)?;
        }
        s.set_ttl_v4(255)?;
        let sock: UdpSocket = s.into();
        sock.set_read_timeout(Some(Duration::from_millis(300)))?;
        let local = sock.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let host = host.to_string();
        let thread = std::thread::Builder::new()
            .name("mdns".into())
            .spawn(move || run(sock, &host, ip, prefix, join, &st))?;
        Ok(Responder {
            stop,
            thread: Some(thread),
            local,
            ip,
        })
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(sock: UdpSocket, host: &str, ip: Ipv4Addr, prefix: u8, announce: bool, stop: &AtomicBool) {
    let group = SocketAddr::V4(SocketAddrV4::new(GROUP, PORT));
    if announce {
        let _ = sock.send_to(&announcement(host, ip), group);
    }
    let mut buf = [0u8; 1500];
    while !stop.load(Ordering::SeqCst) {
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(x) => x,
            Err(_) => continue, // timeout: check the stop flag
        };
        let SocketAddr::V4(from4) = from else {
            continue;
        };
        if !same_subnet(*from4.ip(), ip, prefix) {
            continue;
        }
        if let Some((dest, reply)) = answer(&buf[..n], from4.port(), host, ip) {
            let to = match dest {
                Dest::Unicast => from,
                Dest::Multicast => group,
            };
            let _ = sock.send_to(&reply, to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(id: u16, name: &str, qtype: u16, qu: bool) -> Vec<u8> {
        let mut p = id.to_be_bytes().to_vec();
        p.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        p.extend(encode_name(name));
        p.extend_from_slice(&qtype.to_be_bytes());
        p.extend_from_slice(&(CLASS_IN | if qu { 0x8000 } else { 0 }).to_be_bytes());
        p
    }

    const IP: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 50);

    #[test]
    fn multicast_answer() {
        let (d, r) = answer(&query(7, "DashCam.Local", TYPE_A, false), 5353, HOST, IP).unwrap();
        assert_eq!(d, Dest::Multicast);
        assert_eq!(&r[..12], &[0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(&r[r.len() - 4..], &[192, 168, 0, 50]);
        let (name, p) = read_name(&r, 12).unwrap();
        assert_eq!(name, "dashcam.local");
        assert_eq!(u16_at(&r, p + 2), Some(0x8001));
        assert_eq!(u32_at(&r, p + 4), Some(120));
        let (d, _) = answer(&query(7, HOST, TYPE_ANY, true), 5353, HOST, IP).unwrap();
        assert_eq!(d, Dest::Unicast);
    }

    #[test]
    fn legacy_unicast_echoes_id_and_question() {
        let q = query(0xbeef, HOST, TYPE_A, false);
        let (d, r) = answer(&q, 40000, HOST, IP).unwrap();
        assert_eq!(d, Dest::Unicast);
        assert_eq!(&r[..2], &[0xbe, 0xef]);
        assert_eq!(u16_at(&r, 4), Some(1));
        assert_eq!(&r[12..q.len()], &q[12..]);
        assert_eq!(u32_at(&r, r.len() - 10), Some(10));
    }

    #[test]
    fn ignores_others() {
        assert!(answer(&query(1, "printer.local", TYPE_A, false), 5353, HOST, IP).is_none());
        assert!(answer(&query(1, HOST, 28, false), 5353, HOST, IP).is_none()); // AAAA
        let mut resp = query(1, HOST, TYPE_A, false);
        resp[2] = 0x84;
        assert!(answer(&resp, 5353, HOST, IP).is_none());
        assert!(answer(&[0, 1, 0], 5353, HOST, IP).is_none());
        assert!(answer(&[], 5353, HOST, IP).is_none());
        // compression loop
        let mut lp = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12, 0, 1, 0, 1];
        assert!(answer(&lp, 5353, HOST, IP).is_none());
        lp[13] = 200;
        assert!(answer(&lp, 5353, HOST, IP).is_none());
    }

    #[test]
    fn compressed_second_question_and_known_answer() {
        // two questions: "x.local" A, then "dashcam" + pointer to "local"
        let mut p = vec![0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
        p.extend(encode_name("x.local"));
        p.extend_from_slice(&[0, 1, 0, 1]);
        p.push(7);
        p.extend_from_slice(b"dashcam");
        p.extend_from_slice(&[0xc0, 14, 0, 1, 0, 1]);
        assert!(answer(&p, 5353, HOST, IP).is_some());
        assert!(answer(&p, 1234, HOST, IP).is_some());
        // the same query with our record as a known answer (TTL 100 ≥ 60): no reply
        let mut q = query(0, HOST, TYPE_A, false);
        q[7] = 1;
        q.extend(a_record(&encode_name(HOST), IP, CLASS_IN, 100));
        assert!(answer(&q, 5353, HOST, IP).is_none());
        let mut q = query(0, HOST, TYPE_A, false);
        q[7] = 1;
        q.extend(a_record(&encode_name(HOST), IP, CLASS_IN, 30));
        assert!(answer(&q, 5353, HOST, IP).is_some());
    }

    #[test]
    fn responder_over_loopback() {
        let r = Responder::start(
            HOST,
            Ipv4Addr::LOCALHOST,
            8,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            false,
        )
        .unwrap();
        let c = UdpSocket::bind("127.0.0.1:0").unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.send_to(&query(0x1234, HOST, TYPE_A, false), r.local)
            .unwrap();
        let mut buf = [0u8; 512];
        let (n, _) = c.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..2], &[0x12, 0x34]);
        assert_eq!(&buf[n - 4..n], &[127, 0, 0, 1]);
        drop(r);
    }

    #[test]
    fn subnet() {
        assert!(same_subnet(Ipv4Addr::new(192, 168, 0, 9), IP, 24));
        assert!(!same_subnet(Ipv4Addr::new(192, 168, 1, 9), IP, 24));
    }
}
