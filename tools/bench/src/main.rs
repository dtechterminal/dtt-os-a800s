//! `dtt-bench`: CPU cost of DTT OS hot paths on the camera (docs/research/toolchain.md).
//!
//! Two uses:
//! - under `qemu-arm` with an instruction-counting plugin: `dtt-bench count NAME N` runs the
//!   setup for N operations and then the N operations; `--setup-only` stops after the setup.
//!   Instructions per operation = (count(N) - count(N, setup only)) / N.
//! - once on the camera (read-only; tools/bench/README.md): `dtt-bench all` prints the CPU
//!   features the kernel reports and wall-clock time per operation.
//!
//! It writes nothing: no files, no sockets, only stdout.

use std::collections::HashMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

use camweb::live::LiveMuxer;
use camweb::live::depack::{Depacketizer, parse_rtp};
use camweb::live::fmp4::ParamSets;
use camweb::live::h26x::Codec;
use camweb::live::rtspfake::packetize;
use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{AeadInOut as _, KeyInit as _};
use dtt_core::auth::{BodyHash, ClientSigner, SignedRequest, Verifier};
use dtt_core::encoding::sha256;
use dtt_core::incident::{DeviceKey, Hashed, ManifestBuilder, ManifestInfo};
use dtt_core::pairing::{Bundle, PairingClient, PairingMethod, PairingServer};
use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};
use sha2::{Digest as _, Sha256};

#[cfg(feature = "alloc-dlmalloc")]
#[global_allocator]
static ALLOC: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

// With both features (e.g. `--all-features`), dlmalloc wins.
#[cfg(all(feature = "alloc-rlsf", feature = "alloc-dlmalloc"))]
use rlsf as _;
#[cfg(all(feature = "alloc-rlsf", not(feature = "alloc-dlmalloc")))]
#[global_allocator]
static ALLOC: rlsf::GlobalTlsf = rlsf::GlobalTlsf::new();

const ALLOCATOR: &str = if cfg!(feature = "alloc-dlmalloc") {
    "dlmalloc"
} else if cfg!(feature = "alloc-rlsf") {
    "rlsf (TLSF)"
} else {
    "system (musl malloc on the camera)"
};

/// Build variant, set by tools/bench/build.sh (`baseline` or `cortex-a7-neon`).
const VARIANT: &str = match option_env!("DTT_BENCH_VARIANT") {
    Some(v) => v,
    None => "unlabelled",
};

const MIB: usize = 1 << 20;
const FRAGMENT: usize = 4 * MIB;

/// One operation, prepared by `setup`; calling it again runs the next operation.
type Op = Box<dyn FnMut()>;

struct Workload {
    name: &'static str,
    about: &'static str,
    /// Payload bytes per operation (0 for request-shaped work).
    bytes: usize,
    /// Operations per timed batch: roughly 0.1 to 1 s on a ~1 GHz Cortex-A7 (three batches run).
    device_n: u64,
    setup: fn(u64) -> Op,
}

const WORKLOADS: &[Workload] = &[
    Workload {
        name: "hmac-verify",
        about: "Verifier::verify of a signed GET (headers, canonical string, HMAC-SHA256, nonce cache)",
        bytes: 0,
        device_n: 3000,
        setup: hmac_verify,
    },
    Workload {
        name: "pair-camera",
        about: "PairingServer::start: the camera's SPAKE2 side (two scalar multiplications)",
        bytes: 0,
        device_n: 30,
        setup: pair_camera,
    },
    Workload {
        name: "pair-full",
        about: "Whole pairing: both SPAKE2 sides, confirm, sealed bundle, open",
        bytes: 0,
        device_n: 10,
        setup: pair_full,
    },
    Workload {
        name: "ed25519-sign",
        about: "DeviceKey::sign of a 2 KiB incident manifest",
        bytes: 0,
        device_n: 200,
        setup: ed25519_sign,
    },
    Workload {
        name: "ed25519-verify",
        about: "Ed25519 verify of a 2 KiB manifest signature",
        bytes: 0,
        device_n: 100,
        setup: ed25519_verify,
    },
    Workload {
        name: "sha256-4m",
        about: "SHA-256 of one 4 MiB fragment",
        bytes: FRAGMENT,
        device_n: 10,
        setup: sha256_4m,
    },
    Workload {
        name: "manifest-4m",
        about: "ManifestBuilder::add_fragment of 4 MiB (fragment hash + running file hash)",
        bytes: FRAGMENT,
        device_n: 5,
        setup: manifest_4m,
    },
    Workload {
        name: "chacha20poly1305-4m",
        about: "ChaCha20-Poly1305 encryption of 4 MiB in place (S7 encrypted recordings)",
        bytes: FRAGMENT,
        device_n: 5,
        setup: chacha_4m,
    },
    Workload {
        name: "fmp4-relay",
        about: "Live relay of 1 MiB of H.265: parse RTP, depacketize, fMP4 fragment, frame",
        bytes: MIB,
        device_n: 30,
        setup: fmp4_relay,
    },
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("info") => {
            info();
            0
        }
        Some("list") => {
            for w in WORKLOADS {
                println!("{:<20} {}", w.name, w.about);
            }
            0
        }
        Some("count") => count(&args[1..]),
        Some("run") => {
            run(&args[1..]);
            0
        }
        Some("all") => {
            info();
            println!();
            run(&[]);
            0
        }
        _ => {
            eprintln!(
                "usage: dtt-bench info | list | all | run [NAME...] | count NAME N [--setup-only]"
            );
            2
        }
    };
    std::process::exit(code);
}

fn find(name: &str) -> Option<&'static Workload> {
    WORKLOADS.iter().find(|w| w.name == name)
}

/// `count NAME N [--setup-only]`: for instruction counting under qemu.
fn count(args: &[String]) -> i32 {
    let (Some(w), Some(n)) = (
        args.first().and_then(|a| find(a)),
        args.get(1).and_then(|a| a.parse::<u64>().ok()),
    ) else {
        eprintln!("usage: dtt-bench count NAME N [--setup-only]");
        return 2;
    };
    let setup_only = args.iter().any(|a| a == "--setup-only");
    let mut op = (w.setup)(n);
    if !setup_only {
        for _ in 0..n {
            op();
        }
    }
    0
}

/// Wall-clock run: one warm-up operation, then three timed batches of `device_n` operations.
/// Reports the fastest batch (least disturbed by the recorder and other processes) and how much
/// slower the slowest was.
fn run(names: &[String]) {
    println!("variant {VARIANT}, allocator {ALLOCATOR}");
    println!(
        "{:<20} {:>6} {:>12} {:>8} {:>9}  notes",
        "workload", "ops", "time/op", "spread", "MB/s"
    );
    for w in WORKLOADS {
        if !names.is_empty() && !names.iter().any(|n| n == w.name) {
            continue;
        }
        let n = w.device_n;
        let mut op = (w.setup)(3 * n + 1);
        op();
        let mut batches = [Duration::ZERO; 3];
        for b in &mut batches {
            let t = Instant::now();
            for _ in 0..n {
                op();
            }
            *b = t.elapsed() / n as u32;
        }
        let best = *batches.iter().min().expect("three batches");
        let worst = *batches.iter().max().expect("three batches");
        let spread = format!(
            "+{:.0}%",
            (worst.as_secs_f64() / best.as_secs_f64() - 1.0) * 100.0
        );
        let mbs = if w.bytes > 0 {
            format!("{:.2}", w.bytes as f64 / best.as_secs_f64() / 1e6)
        } else {
            "-".to_owned()
        };
        println!(
            "{:<20} {:>6} {:>12} {:>8} {:>9}  {}",
            w.name,
            n,
            fmt_dur(best),
            spread,
            mbs,
            note(w, best)
        );
    }
}

/// What the measured time means for the PLAN §7 budget (one core = 100%).
fn note(w: &Workload, per: Duration) -> String {
    let s = per.as_secs_f64();
    match w.name {
        "hmac-verify" => format!("{:.2}% of one core at 50 requests/s", 50.0 * s * 100.0),
        "sha256-4m" | "manifest-4m" | "chacha20poly1305-4m" => {
            let at = |mbit: f64| mbit / 8.0 * 1e6 / w.bytes as f64 * s * 100.0;
            format!(
                "{:.0}% / {:.0}% of one core at 60 / 80 Mbit/s",
                at(60.0),
                at(80.0)
            )
        }
        "fmp4-relay" => format!(
            "{:.1}% of one core per 4 Mbit/s viewer stream",
            4.0 / 8.0 * 1e6 / w.bytes as f64 * s * 100.0
        ),
        _ => String::new(),
    }
}

fn fmt_dur(d: Duration) -> String {
    let ns = d.as_nanos();
    if ns >= 10_000_000 {
        format!("{:.1} ms", ns as f64 / 1e6)
    } else {
        format!("{:.1} us", ns as f64 / 1e3)
    }
}

// ---- CPU facts ----

/// ARM `AT_HWCAP` bits (linux/arch/arm/include/uapi/asm/hwcap.h).
const HWCAP_BITS: &[(u32, &str)] = &[
    (6, "vfp"),
    (12, "neon"),
    (13, "vfpv3"),
    (14, "vfpv3d16"),
    (16, "vfpv4"),
    (17, "idiva"),
    (18, "idivt"),
    (19, "vfpd32"),
    (20, "lpae"),
];

#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
fn hwcap() -> Option<u64> {
    // SAFETY: getauxval only reads the process's auxiliary vector.
    // `c_ulong` is 32 bits on the camera and 64 on a Linux host.
    #[allow(clippy::useless_conversion)]
    let caps = u64::from(unsafe { libc::getauxval(libc::AT_HWCAP) });
    Some(caps)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn hwcap() -> Option<u64> {
    None
}

fn info() {
    println!("dtt-bench {}", env!("CARGO_PKG_VERSION"));
    println!(
        "build: variant {VARIANT}, target {}, allocator {ALLOCATOR}",
        std::env::consts::ARCH
    );
    let hw = hwcap().unwrap_or(0);
    if hwcap().is_none() {
        println!("AT_HWCAP: not available on this OS");
    } else if cfg!(target_arch = "arm") {
        let set: Vec<&str> = HWCAP_BITS
            .iter()
            .filter(|(b, _)| hw & (1 << b) != 0)
            .map(|(_, n)| *n)
            .collect();
        println!("AT_HWCAP 0x{hw:08x}: {}", set.join(" "));
        let need = [12u32, 16, 17, 19]; // what the cortex-a7-neon variant may use
        let ok = need.iter().all(|b| hw & (1 << b) != 0);
        println!(
            "cortex-a7-neon variant safe here (neon vfpv4 idiva vfpd32): {}",
            if ok { "yes" } else { "NO" }
        );
    } else {
        println!("AT_HWCAP 0x{hw:x} (not decoded on this architecture)");
    }
    for path in [
        "/proc/cpuinfo",
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_available_frequencies",
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
    ] {
        if let Ok(s) = std::fs::read_to_string(path) {
            println!("--- {path}\n{}", s.trim_end());
        }
    }
}

// ---- workloads ----

fn pattern(len: usize) -> Vec<u8> {
    // Deterministic, incompressible enough for hashing and ciphers.
    let mut x: u32 = 0x9e37_79b9;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

const KID: &str = "0123456789abcdef";
const EPOCH: &str = "fedcba9876543210";
const NOW: i64 = 1_800_000_000;

fn hmac_verify(n: u64) -> Op {
    let key = [7u8; 32];
    let mut signer = ClientSigner::new(KID, key);
    signer.observe(Some(&NOW.to_string()), Some(EPOCH), NOW);
    let headers: Vec<Vec<(&'static str, String)>> = (0..n)
        .map(|i| {
            let mut nonce = [0u8; 16];
            nonce[..8].copy_from_slice(&i.to_le_bytes());
            signer
                .sign_with_nonce("GET", "/api/v1/status", "", b"", NOW, nonce)
                .expect("sign")
                .to_pairs()
        })
        .collect();
    let keys: HashMap<String, [u8; 32]> = HashMap::from([(KID.to_owned(), key)]);
    let mut verifier = Verifier::with_limits(
        keys,
        EPOCH.to_owned(),
        120,
        Duration::from_secs(300),
        n as usize + 16,
    );
    let empty = sha256(b"");
    let mut i = 0;
    Box::new(move || {
        let h = &headers[i];
        i += 1;
        let req = SignedRequest {
            method: "GET",
            raw_path: "/api/v1/status",
            raw_query: "",
            body: BodyHash::Known(empty),
        };
        let lookup = |name: &str| {
            h.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        let v = verifier.verify(&req, lookup, NOW, Instant::now());
        assert!(v.is_ok(), "verify failed: {v:?}");
        black_box(v.ok());
    })
}

const CAMERA_ID: &str = "00112233445566ff";

fn bundle(device: &DeviceKey) -> Bundle {
    Bundle {
        v: 1,
        kid: String::new(),
        camera_id: CAMERA_ID.to_owned(),
        camera_name: "A800S".to_owned(),
        ssid: "DTT-A800S-3F9A".to_owned(),
        passphrase: "correct horse battery staple".to_owned(),
        security: "wpa2-psk".to_owned(),
        bssid: "02:00:00:00:3f:9a".to_owned(),
        address: "192.168.1.1".to_owned(),
        port: 8080,
        device_key: dtt_core::encoding::b64u(&device.public_key()),
        device_key_id: device.key_id(),
    }
}

/// Opened windows and phone messages for `n` pairings (phone side: setup only).
fn pairing_setup(n: u64) -> Vec<(PairingServer, PairingClient)> {
    (0..n)
        .map(|_| {
            let mut server = PairingServer::new(CAMERA_ID);
            let code = server.open_window(Instant::now());
            let client = PairingClient::start(&code, CAMERA_ID, "bench phone").expect("client");
            (server, client)
        })
        .collect()
}

fn pair_camera(n: u64) -> Op {
    let mut pairs = pairing_setup(n).into_iter();
    Box::new(move || {
        let (mut server, client) = pairs.next().expect("prepared");
        let reply = server
            .start(
                Instant::now(),
                PairingMethod::Code,
                "bench phone",
                "android",
                client.msg_b(),
                0,
            )
            .expect("start");
        black_box((reply, client));
    })
}

fn pair_full(_n: u64) -> Op {
    let device = DeviceKey::from_seed(&[3u8; 32]);
    let b = bundle(&device);
    let mut i = 0;
    Box::new(move || {
        i += 1;
        let now = Instant::now();
        let mut server = PairingServer::new(CAMERA_ID);
        let code = server.open_window(now);
        let client = PairingClient::start(&code, CAMERA_ID, "bench phone").expect("client");
        let reply = server
            .start(
                now,
                PairingMethod::Code,
                "bench phone",
                "android",
                client.msg_b(),
                0,
            )
            .expect("start");
        let session = client.finish(&reply.session, &reply.msg_a).expect("finish");
        let fin = server
            .finish(now, &reply.session, &session.confirm(), b.clone(), |_| {
                false
            })
            .expect("server finish");
        let result = session.open(&fin.kid, &fin.sealed).expect("open");
        black_box((result.kid, i));
    })
}

fn manifest_bytes() -> Vec<u8> {
    // About the size of a 1-minute clip's manifest (~15 fragments).
    let mut b = ManifestBuilder::new(manifest_info());
    for i in 0..15u8 {
        b.add_fragment(&[i; 64], Hashed::Live, "2026-12-18T10:00:00Z");
    }
    let m = b.finish("2026-12-18T10:01:00Z", "2026-12-18T10:01:01Z");
    let mut bytes = dtt_core::incident::manifest_bytes(&m);
    bytes.resize(2048, b' ');
    bytes
}

fn manifest_info() -> ManifestInfo {
    ManifestInfo {
        camera_id: CAMERA_ID.to_owned(),
        device_key_id: "0011223344556677".to_owned(),
        clip_id: "20261218-100000-F".to_owned(),
        reason: "event".to_owned(),
        path: "Event/Front/NO20261218-100000-000001F.MP4".to_owned(),
        time_valid: true,
        started_at: "2026-12-18T10:00:00Z".to_owned(),
    }
}

fn ed25519_sign(_n: u64) -> Op {
    let key = DeviceKey::from_seed(&[5u8; 32]);
    let msg = manifest_bytes();
    Box::new(move || {
        black_box(key.sign(black_box(&msg)));
    })
}

fn ed25519_verify(_n: u64) -> Op {
    let key = DeviceKey::from_seed(&[5u8; 32]);
    let msg = manifest_bytes();
    let sig = Signature::from_bytes(&key.sign(&msg));
    let vk = VerifyingKey::from_bytes(&key.public_key()).expect("public key");
    Box::new(move || {
        assert!(vk.verify(black_box(&msg), &sig).is_ok());
    })
}

fn sha256_4m(_n: u64) -> Op {
    let buf = pattern(FRAGMENT);
    Box::new(move || {
        black_box(Sha256::digest(black_box(&buf)));
    })
}

fn manifest_4m(_n: u64) -> Op {
    let buf = pattern(FRAGMENT);
    let mut b = ManifestBuilder::new(manifest_info());
    Box::new(move || {
        b.add_fragment(black_box(&buf), Hashed::Live, "2026-12-18T10:00:00Z");
    })
}

fn chacha_4m(_n: u64) -> Op {
    let mut buf = pattern(FRAGMENT);
    let cipher = ChaCha20Poly1305::new(&[9u8; 32].into());
    let mut counter: u64 = 0;
    Box::new(move || {
        let mut nonce = [0u8; 12];
        nonce[4..].copy_from_slice(&counter.to_le_bytes());
        counter += 1;
        let tag = cipher
            .encrypt_inout_detached(&nonce.into(), b"", buf.as_mut_slice().into())
            .expect("encrypt");
        black_box(tag);
    })
}

/// H.265 parameter sets of a 640x360 ffmpeg/x265 test pattern (our own encode, not camera data).
const VPS: &str = "40010c01ffff01600000030090000003000003003f959809";
const SPS: &str =
    "42010101600000030090000003000003003fa00502016965959a4932bc05a02000000300200000030321";
const PPS: &str = "4401c172b46240";

fn unhex(s: &str) -> Vec<u8> {
    dtt_core::encoding::unhex(s).expect("hex")
}

/// RTP packets (12-byte header + payload) for 1 MiB of video: a 25 fps stream with a 40 KiB
/// key frame (with VPS/SPS/PPS) every 25 frames and 8 KiB frames between, MTU 1400.
fn rtp_stream() -> Vec<Vec<u8>> {
    let (vps, sps, pps) = (unhex(VPS), unhex(SPS), unhex(PPS));
    let body = pattern(40 * 1024);
    let mut packets = Vec::new();
    let mut seq: u16 = 0;
    let mut total = 0usize;
    let mut frame: u32 = 0;
    while total < MIB {
        let key = frame.is_multiple_of(25);
        let size = if key { 40 * 1024 } else { 8 * 1024 };
        let mut nal = vec![if key { 19 << 1 } else { 1 << 1 }, 1];
        nal.extend_from_slice(&body[..size - 2]);
        let au = if key {
            vec![vps.clone(), sps.clone(), pps.clone(), nal]
        } else {
            vec![nal]
        };
        let payloads = packetize(Codec::H265, &au, 1400, true);
        let last = payloads.len() - 1;
        for (j, p) in payloads.into_iter().enumerate() {
            let mut b = Vec::with_capacity(12 + p.payload.len());
            b.push(0x80);
            b.push(96 | if j == last { 0x80 } else { 0 });
            b.extend_from_slice(&seq.to_be_bytes());
            b.extend_from_slice(&(frame * 3600).to_be_bytes());
            b.extend_from_slice(&0x1234_5678u32.to_be_bytes());
            b.extend_from_slice(&p.payload);
            packets.push(b);
            seq = seq.wrapping_add(1);
        }
        total += size;
        frame += 1;
    }
    packets
}

fn fmp4_relay(_n: u64) -> Op {
    let packets = rtp_stream();
    let mut depack = Depacketizer::new(Codec::H265, ParamSets::default());
    let mut mux = LiveMuxer::new(Codec::H265);
    let mut ts_base: u32 = 0;
    Box::new(move || {
        let mut out = 0usize;
        for raw in &packets {
            let mut p = parse_rtp(raw).expect("rtp");
            // Keep the timeline moving across repetitions of the same packets.
            p.ts = p.ts.wrapping_add(ts_base);
            for au in depack.push(&p) {
                let ps = depack.ps.clone();
                for (kind, payload) in mux.handle(&au, &ps) {
                    out += camweb::live::frame(kind, &payload).len();
                }
            }
        }
        ts_base = ts_base.wrapping_add(90_000 * 60);
        assert!(out > 0, "no fMP4 output");
        black_box(out);
    })
}
