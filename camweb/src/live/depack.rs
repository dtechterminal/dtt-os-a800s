//! RTP parsing and depacketizing (RFC 6184 H.264 FU-A/STAP-A, RFC 7798 H.265
//! FU/AP) into access units, with key-frame resync after packet loss.

use super::fmp4::ParamSets;
use super::h26x::{Codec, is_key_nal, is_param_set, nal_type};

#[derive(Clone, Debug, Default)]
pub struct RtpPacket {
    pub marker: bool,
    pub pt: u8,
    pub seq: u16,
    pub ts: u32,
    pub payload: Vec<u8>,
}

pub fn parse_rtp(b: &[u8]) -> Result<RtpPacket, &'static str> {
    if b.len() < 12 || b[0] >> 6 != 2 {
        return Err("not an RTP v2 packet");
    }
    let cc = usize::from(b[0] & 0x0f);
    let mut off = 12 + 4 * cc;
    if b[0] & 0x10 != 0 {
        // extension
        if b.len() < off + 4 {
            return Err("short RTP extension");
        }
        off += 4 + 4 * usize::from(u16::from_be_bytes([b[off + 2], b[off + 3]]));
    }
    let mut end = b.len() as isize;
    if b[0] & 0x20 != 0 && end > 0 {
        // padding
        end -= isize::from(b[b.len() - 1]);
    }
    if off as isize > end {
        return Err("short RTP packet");
    }
    Ok(RtpPacket {
        marker: b[1] & 0x80 != 0,
        pt: b[1] & 0x7f,
        seq: u16::from_be_bytes([b[2], b[3]]),
        ts: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
        payload: b[off..end as usize].to_vec(),
    })
}

/// One decoded-order video frame.
#[derive(Clone, Debug, Default)]
pub struct AccessUnit {
    pub ts: u32,
    pub key: bool,
    pub nals: Vec<Vec<u8>>,
}

/// Turns RTP packets into access units and tracks the current parameter sets.
pub struct Depacketizer {
    codec: Codec,
    pub ps: ParamSets,
    fu: Option<Vec<u8>>,
    cur: Vec<Vec<u8>>,
    cur_ts: u32,
    have_cur: bool,
    last_seq: u16,
    have_seq: bool,
    corrupt: bool,
    need_key: bool,
}

impl Depacketizer {
    pub fn new(codec: Codec, ps: ParamSets) -> Self {
        Depacketizer {
            codec,
            ps,
            fu: None,
            cur: Vec::new(),
            cur_ts: 0,
            have_cur: false,
            last_seq: 0,
            have_seq: false,
            corrupt: false,
            need_key: true,
        }
    }

    /// Consumes one RTP packet and returns any completed access units.
    pub fn push(&mut self, p: &RtpPacket) -> Vec<AccessUnit> {
        if self.have_seq && p.seq != self.last_seq.wrapping_add(1) {
            self.fu = None;
            self.corrupt = true;
        }
        self.last_seq = p.seq;
        self.have_seq = true;

        let mut out = Vec::new();
        if self.have_cur
            && p.ts != self.cur_ts
            && let Some(au) = self.flush()
        {
            out.push(au);
        }
        self.cur_ts = p.ts;
        self.have_cur = true;
        match self.codec {
            Codec::H265 => self.push_h265(&p.payload),
            Codec::H264 => self.push_h264(&p.payload),
        }
        if p.marker
            && let Some(au) = self.flush()
        {
            out.push(au);
        }
        out
    }

    fn add_nal(&mut self, n: &[u8]) {
        if !n.is_empty() {
            self.cur.push(n.to_vec());
        }
    }

    fn add_fu(&mut self) {
        if let Some(fu) = self.fu.take()
            && !fu.is_empty()
        {
            self.cur.push(fu);
        }
    }

    fn push_h264(&mut self, p: &[u8]) {
        if p.is_empty() {
            return;
        }
        match p[0] & 0x1f {
            1..=23 => self.add_nal(p),
            24 => {
                // STAP-A
                let mut p = &p[1..];
                while p.len() >= 2 {
                    let n = usize::from(u16::from_be_bytes([p[0], p[1]]));
                    if p.len() < 2 + n {
                        self.corrupt = true;
                        return;
                    }
                    self.add_nal(&p[2..2 + n]);
                    p = &p[2 + n..];
                }
            }
            28 => {
                // FU-A
                if p.len() < 2 {
                    return;
                }
                let hdr = p[1];
                if hdr & 0x80 != 0 {
                    let mut fu = Vec::with_capacity(p.len() * 4);
                    fu.push((p[0] & 0xe0) | (hdr & 0x1f));
                    fu.extend_from_slice(&p[2..]);
                    self.fu = Some(fu);
                } else if let Some(fu) = self.fu.as_mut() {
                    fu.extend_from_slice(&p[2..]);
                } else {
                    self.corrupt = true;
                    return;
                }
                if hdr & 0x40 != 0 {
                    self.add_fu();
                }
            }
            _ => {}
        }
    }

    fn push_h265(&mut self, p: &[u8]) {
        if p.len() < 2 {
            return;
        }
        match (p[0] >> 1) & 0x3f {
            0..=47 => self.add_nal(p),
            48 => {
                // aggregation packet
                let mut p = &p[2..];
                while p.len() >= 2 {
                    let n = usize::from(u16::from_be_bytes([p[0], p[1]]));
                    if p.len() < 2 + n {
                        self.corrupt = true;
                        return;
                    }
                    self.add_nal(&p[2..2 + n]);
                    p = &p[2 + n..];
                }
            }
            49 => {
                // fragmentation unit
                if p.len() < 3 {
                    return;
                }
                let hdr = p[2];
                if hdr & 0x80 != 0 {
                    let mut fu = Vec::with_capacity(p.len() * 4);
                    fu.push((p[0] & 0x81) | ((hdr & 0x3f) << 1));
                    fu.push(p[1]);
                    fu.extend_from_slice(&p[3..]);
                    self.fu = Some(fu);
                } else if let Some(fu) = self.fu.as_mut() {
                    fu.extend_from_slice(&p[3..]);
                } else {
                    self.corrupt = true;
                    return;
                }
                if hdr & 0x40 != 0 {
                    self.add_fu();
                }
            }
            _ => {}
        }
    }

    fn flush(&mut self) -> Option<AccessUnit> {
        let nals = std::mem::take(&mut self.cur);
        let ts = self.cur_ts;
        let corrupt = self.corrupt;
        self.have_cur = false;
        self.corrupt = false;
        if corrupt {
            self.need_key = true;
        }
        if nals.is_empty() {
            return None;
        }
        let mut key = false;
        for n in &nals {
            if is_param_set(self.codec, n) {
                self.store_param(n);
            } else if is_key_nal(self.codec, n) {
                key = true;
            }
        }
        if corrupt {
            self.need_key = true;
            return None;
        }
        if self.need_key {
            if !key || !self.ps.complete(self.codec) {
                return None;
            }
            self.need_key = false;
        }
        Some(AccessUnit { ts, key, nals })
    }

    fn store_param(&mut self, n: &[u8]) {
        let t = nal_type(self.codec, n);
        let c = Some(n.to_vec());
        match (self.codec, t) {
            (Codec::H265, 32) => self.ps.vps = c,
            (Codec::H265, 33) => self.ps.sps = c,
            (Codec::H265, 34) => self.ps.pps = c,
            (Codec::H264, 7) => self.ps.sps = c,
            (Codec::H264, 8) => self.ps.pps = c,
            _ => {}
        }
    }
}
