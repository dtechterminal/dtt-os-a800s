//! Live pipeline: SPS parsing, RTP depacketizing, the RTSP client against
//! the fake server and fMP4 output decoded by ffprobe (ports of the Go
//! TestSPSParsing, TestDepacketizer*, TestRTSPClientAgainstFakeServer and
//! TestFMP4Decodes), plus muxer timeline and re-init cases.

mod common;

use std::sync::Arc;

use camweb::live::depack::{AccessUnit, Depacketizer, RtpPacket};
use camweb::live::fmp4::{ParamSets, video_info_for};
use camweb::live::h26x::{Codec, is_key_nal, parse_h264_sps};
use camweb::live::rtsp::{AuSink, RtspStream, parse_sdp, resolve_control, run_rtsp};
use camweb::live::rtspfake::{FakeRtspConfig, FakeRtspServer, packetize};
use camweb::live::{LIVE_FRAG, LIVE_INIT, LIVE_KEY_FRAG, LIVE_META, LiveMuxer};
use common::{TempDir, have_ffprobe, need_ffmpeg, ps_from, test_stream};

#[test]
fn sps_parsing() {
    if !need_ffmpeg() {
        return;
    }
    for codec in [Codec::H264, Codec::H265] {
        let aus = test_stream(codec);
        let vi = video_info_for(codec, &ps_from(codec, &aus)).expect("video info");
        assert_eq!((vi.width, vi.height), (640, 360), "{codec:?}");
        let prefix = if codec == Codec::H264 {
            "avc1."
        } else {
            "hvc1.1.6.L"
        };
        assert!(
            vi.codec.starts_with(prefix),
            "{codec:?}: codec string {}",
            vi.codec
        );
        eprintln!("{codec:?} codec={}", vi.codec);
    }
}

/// 1920x1080 H.264 is coded as 1920x1088 with an 8-line crop: the frame
/// cropping must be applied. Encoded by ffmpeg so the SPS is real.
#[test]
fn sps_cropping_1080p() {
    if !need_ffmpeg() {
        return;
    }
    let dir = TempDir::new();
    for (codec, enc, fmt) in [
        (Codec::H264, "libx264", "h264"),
        (Codec::H265, "libx265", "hevc"),
    ] {
        let f = dir
            .path()
            .join(format!("c.{fmt}"))
            .to_string_lossy()
            .into_owned();
        camweb::device::mock::ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1920x1080:rate=25",
            "-frames:v",
            "1",
            "-c:v",
            enc,
            "-pix_fmt",
            "yuv420p",
            "-x265-params",
            "log-level=error",
            "-f",
            fmt,
            &f,
        ])
        .or_else(|_| {
            camweb::device::mock::ffmpeg(&[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=25",
                "-frames:v",
                "1",
                "-c:v",
                enc,
                "-pix_fmt",
                "yuv420p",
                "-f",
                fmt,
                &f,
            ])
        })
        .expect("ffmpeg");
        let b = std::fs::read(&f).expect("read");
        let aus = vec![
            camweb::live::h26x::split_annex_b(&b)
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect(),
        ];
        let vi = video_info_for(codec, &ps_from(codec, &aus)).expect("video info");
        assert_eq!((vi.width, vi.height), (1920, 1080), "{codec:?}");
    }
}

#[test]
fn sps_truncated_is_an_error() {
    assert!(parse_h264_sps(&[0x67, 0x64]).is_err());
    let ps = ParamSets {
        sps: Some(vec![0x67, 0x64, 0, 0x1f]),
        pps: Some(vec![0x68]),
        vps: None,
    };
    assert!(video_info_for(Codec::H264, &ps).is_err());
    assert!(
        video_info_for(Codec::H265, &ps).is_err(),
        "incomplete H.265 parameter sets"
    );
}

#[test]
fn depacketizer_round_trip() {
    if !need_ffmpeg() {
        return;
    }
    for codec in [Codec::H264, Codec::H265] {
        let aus = test_stream(codec);
        let mut dp = Depacketizer::new(codec, ParamSets::default());
        let mut seq: u16 = 0;
        let mut got = Vec::new();
        for (i, au) in aus.iter().enumerate() {
            // small MTU forces FU-A / FU
            for pl in packetize(codec, au, 300, true) {
                let p = RtpPacket {
                    marker: pl.marker,
                    pt: 96,
                    seq,
                    ts: (i * 3600) as u32,
                    payload: pl.payload,
                };
                got.extend(dp.push(&p));
                seq = seq.wrapping_add(1);
            }
        }
        assert_eq!(got.len(), aus.len(), "{codec:?}");
        for (i, au) in aus.iter().enumerate() {
            assert_eq!(got[i].nals, *au, "{codec:?} AU {i}");
        }
        assert!(got[0].key, "{codec:?}: first AU not marked key");
    }
}

#[test]
fn depacketizer_drops_until_key_after_loss() {
    if !need_ffmpeg() {
        return;
    }
    let aus = test_stream(Codec::H264);
    let mut dp = Depacketizer::new(Codec::H264, ParamSets::default());
    let mut seq: u16 = 0;
    let mut got: Vec<AccessUnit> = Vec::new();
    for (i, au) in aus[..30].iter().enumerate() {
        for (k, pl) in packetize(Codec::H264, au, 100, true)
            .into_iter()
            .enumerate()
        {
            if i == 3 && k == 1 {
                seq += 1; // lose a packet inside frame 3
                continue;
            }
            let p = RtpPacket {
                marker: pl.marker,
                pt: 96,
                seq,
                ts: (i * 3600) as u32,
                payload: pl.payload,
            };
            got.extend(dp.push(&p));
            seq += 1;
        }
    }
    // Frames 0-2 delivered, 3..24 dropped (no key frame), 25+ delivered.
    assert_eq!(got.len(), 3 + 5);
    assert!(
        got[3].key && got[3].ts == 25 * 3600,
        "resync at key frame 25: ts={} key={}",
        got[3].ts,
        got[3].key
    );
}

/// Sequence numbers wrap at 65535 without being treated as loss.
#[test]
fn depacketizer_seq_wraparound() {
    let sps = vec![0x67, 0x42, 0, 0x1e, 0xab];
    let pps = vec![0x68, 0xce];
    let idr = vec![0x65, 1, 2, 3];
    let mut dp = Depacketizer::new(Codec::H264, ParamSets::default());
    let mut out = Vec::new();
    let mut seq: u16 = 65534;
    for (ts, au) in [
        (0u32, vec![sps.clone(), pps.clone(), idr.clone()]),
        (3600, vec![vec![0x41, 9]]),
    ] {
        for pl in packetize(Codec::H264, &au, 1200, true) {
            out.extend(dp.push(&RtpPacket {
                marker: pl.marker,
                pt: 96,
                seq,
                ts,
                payload: pl.payload,
            }));
            seq = seq.wrapping_add(1);
        }
    }
    assert_eq!(out.len(), 2);
    assert!(out[0].key && !out[1].key);
}

#[test]
fn sdp_parsing() {
    let sdp = "v=0\r\nm=audio 0 RTP/AVP 97\r\na=rtpmap:97 MPEG4-GENERIC/48000\r\n\
               m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
               a=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0IAHqs=,aM4=\r\na=control:track2\r\n";
    let st = parse_sdp(sdp).expect("sdp");
    assert_eq!(st.codec, Codec::H264);
    assert_eq!(st.pt, 96);
    assert_eq!(st.control, "track2");
    assert_eq!(st.ps.sps.as_deref(), Some(&[0x67, 0x42, 0, 0x1e, 0xab][..]));
    assert_eq!(st.ps.pps.as_deref(), Some(&[0x68, 0xce][..]));
    assert!(parse_sdp("v=0\r\nm=audio 0 RTP/AVP 0\r\n").is_err());
    assert_eq!(
        resolve_control("rtsp://h/x/", "track1"),
        "rtsp://h/x/track1"
    );
    assert_eq!(resolve_control("rtsp://h/x", "track1"), "rtsp://h/x/track1");
    assert_eq!(resolve_control("rtsp://h/x", "*"), "rtsp://h/x");
    assert_eq!(resolve_control("rtsp://h/x", "rtsp://o/t"), "rtsp://o/t");
}

struct Collect {
    st: Option<RtspStream>,
    got: Vec<AccessUnit>,
    stop: Arc<tokio::sync::Notify>,
    want: usize,
}

impl AuSink for Collect {
    fn on_stream(&mut self, st: &RtspStream) {
        self.st = Some(st.clone());
    }
    async fn on_au(&mut self, au: AccessUnit, _ps: &ParamSets) -> Result<(), String> {
        self.got.push(au);
        if self.got.len() == self.want {
            self.stop.notify_one();
        }
        Ok(())
    }
}

#[test]
fn rtsp_client_against_fake_server() {
    if !need_ffmpeg() {
        return;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    for codec in [Codec::H264, Codec::H265] {
        let aus = test_stream(codec);
        rt.block_on(async {
            let srv =
                FakeRtspServer::start("127.0.0.1:0", FakeRtspConfig::new(codec, aus.clone(), 100))
                    .expect("srv");
            let stop = Arc::new(tokio::sync::Notify::new());
            let mut sink = Collect {
                st: None,
                got: Vec::new(),
                stop: stop.clone(),
                want: 30,
            };
            let url = format!("rtsp://{}/liveRTSP/av4", srv.addr());
            let res = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                run_rtsp(&url, stop.notified(), &mut sink),
            )
            .await
            .expect("timed out");
            res.expect("run_rtsp");
            let st = sink.st.expect("stream info");
            assert!(
                st.codec == codec && st.ps.sps.is_some(),
                "{codec:?}: stream info {st:?}"
            );
            assert!(
                sink.got.len() >= 30,
                "{codec:?}: got {} AUs",
                sink.got.len()
            );
            for i in 0..30 {
                let want = &aus[i % aus.len()];
                assert_eq!(sink.got[i].nals.len(), want.len(), "{codec:?}: AU {i}");
                assert_eq!(sink.got[i].nals.last(), want.last(), "{codec:?}: AU {i}");
            }
        });
    }
}

/// The A800S recorder's live555 stops sending ~3 s after the client's last request; the
/// client's keepalive must come sooner, or the picture freezes after 88 frames. Its replies can
/// arrive with stray bytes in front ("07RTSP/1.0 200 OK" on the camera).
#[test]
fn rtsp_keepalive_keeps_a_strict_server_streaming() {
    if !need_ffmpeg() {
        return;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let mut cfg = FakeRtspConfig::new(Codec::H264, test_stream(Codec::H264), 30);
        cfg.liveness = Some(std::time::Duration::from_millis(2500));
        // And replies that arrive misaligned, as on the camera, do not end the stream.
        cfg.keepalive_junk = b"07".to_vec();
        let srv = FakeRtspServer::start("127.0.0.1:0", cfg).expect("srv");
        let stop = Arc::new(tokio::sync::Notify::new());
        // 6 s at 30 fps: well past the server's 2.5 s.
        let mut sink = Collect {
            st: None,
            got: Vec::new(),
            stop: stop.clone(),
            want: 180,
        };
        let url = format!("rtsp://{}/liveRTSP/av0", srv.addr());
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(12),
            run_rtsp(&url, stop.notified(), &mut sink),
        )
        .await
        .expect("stream froze: the keepalive did not reach the server in time");
        res.expect("run_rtsp");
        assert!(sink.got.len() >= 180, "got {} AUs", sink.got.len());
    });
}

/// Parameter sets only in-band (not in the SDP), sent without aggregation.
#[test]
fn rtsp_in_band_parameter_sets() {
    if !need_ffmpeg() {
        return;
    }
    let aus = test_stream(Codec::H265);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let mut cfg = FakeRtspConfig::new(Codec::H265, aus, 100);
        cfg.in_sdp = false;
        cfg.use_agg = false;
        let srv = FakeRtspServer::start("127.0.0.1:0", cfg).expect("srv");
        let stop = Arc::new(tokio::sync::Notify::new());
        let mut sink = Collect {
            st: None,
            got: Vec::new(),
            stop: stop.clone(),
            want: 10,
        };
        let url = format!("rtsp://{}/liveRTSP/av5", srv.addr());
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_rtsp(&url, stop.notified(), &mut sink),
        )
        .await
        .expect("timed out")
        .expect("run_rtsp");
        assert!(sink.st.expect("stream").ps.sps.is_none());
        assert!(sink.got[0].key, "first delivered AU must be a key frame");
    });
}

#[test]
fn rtsp_connection_refused() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    struct Nop;
    impl AuSink for Nop {
        fn on_stream(&mut self, _: &RtspStream) {}
        async fn on_au(&mut self, _: AccessUnit, _: &ParamSets) -> Result<(), String> {
            Ok(())
        }
    }
    let err = rt
        .block_on(run_rtsp(
            "rtsp://127.0.0.1:1/x",
            std::future::pending(),
            &mut Nop,
        ))
        .unwrap_err();
    assert_eq!(err, "dial tcp 127.0.0.1:1: connect: connection refused");
}

/// Muxes access units into fMP4 and checks that ffprobe decodes every
/// frame at the right size.
#[test]
fn fmp4_decodes() {
    if !need_ffmpeg() || !have_ffprobe() {
        return;
    }
    for codec in [Codec::H264, Codec::H265] {
        let aus = test_stream(codec);
        let mut out = Vec::new();
        let mut mux = LiveMuxer::new(codec);
        let ps = ps_from(codec, &aus);
        let mut frames = 0;
        for (i, au) in aus.iter().enumerate() {
            let a = AccessUnit {
                ts: (1000 + i * 3600) as u32,
                key: au.iter().any(|n| is_key_nal(codec, n)),
                nals: au.clone(),
            };
            for (kind, p) in mux.handle(&a, &ps) {
                if kind == LIVE_INIT || kind == LIVE_FRAG || kind == LIVE_KEY_FRAG {
                    out.extend_from_slice(&p);
                }
                if kind == LIVE_FRAG || kind == LIVE_KEY_FRAG {
                    frames += 1;
                }
            }
        }
        let dir = TempDir::new();
        let file = dir.path().join("live.mp4");
        std::fs::write(&file, &out).expect("write");
        let res = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
            .args([
                "-show_entries",
                "stream=codec_name,width,height,nb_read_frames",
                "-of",
                "json",
            ])
            .arg(&file)
            .output()
            .expect("ffprobe");
        assert!(
            res.status.success(),
            "{codec:?}: ffprobe {}",
            String::from_utf8_lossy(&res.stderr)
        );
        let pr: serde_json::Value = serde_json::from_slice(&res.stdout).expect("ffprobe json");
        let s = &pr["streams"][0];
        let want_name = if codec == Codec::H264 { "h264" } else { "hevc" };
        assert_eq!(s["codec_name"], want_name, "{codec:?}: {pr}");
        assert_eq!(
            (s["width"].as_i64(), s["height"].as_i64()),
            (Some(640), Some(360)),
            "{codec:?}"
        );
        assert_eq!(s["nb_read_frames"], frames.to_string(), "{codec:?}");
    }
}

/// Decode times stay monotonic across a timestamp jump, and a parameter-set
/// change re-sends metadata and the init segment.
#[test]
fn muxer_timeline_and_reinit() {
    if !need_ffmpeg() {
        return;
    }
    let aus = test_stream(Codec::H264);
    let ps = ps_from(Codec::H264, &aus);
    let mut mux = LiveMuxer::new(Codec::H264);
    let tfdt = |frag: &[u8]| -> u64 {
        let i = frag.windows(4).position(|w| w == b"tfdt").expect("tfdt");
        u64::from_be_bytes(frag[i + 8..i + 16].try_into().expect("8 bytes"))
    };
    let mut dts = Vec::new();
    let mut ts: u32 = 0;
    for (i, au) in aus.iter().take(30).enumerate() {
        ts = if i == 10 {
            ts.wrapping_sub(500_000)
        } else {
            ts.wrapping_add(3600)
        }; // jump back at 10
        let a = AccessUnit {
            ts,
            key: au.iter().any(|n| is_key_nal(Codec::H264, n)),
            nals: au.clone(),
        };
        for (kind, p) in mux.handle(&a, &ps) {
            if kind == LIVE_FRAG || kind == LIVE_KEY_FRAG {
                dts.push(tfdt(&p));
            }
        }
    }
    assert!(
        dts.windows(2).all(|w| w[1] > w[0]),
        "non-monotonic decode times: {dts:?}"
    );

    // New SPS (different level byte) on the next key frame: meta + init again.
    let mut ps2 = ps.clone();
    if let Some(s) = ps2.sps.as_mut() {
        s[3] = s[3].wrapping_add(1);
    }
    let key = AccessUnit {
        ts: ts + 3600,
        key: true,
        nals: aus[0].clone(),
    };
    let kinds: Vec<u8> = mux.handle(&key, &ps2).into_iter().map(|(k, _)| k).collect();
    assert_eq!(kinds, vec![LIVE_META, LIVE_INIT, LIVE_KEY_FRAG]);
    let again: Vec<u8> = mux
        .handle(
            &AccessUnit {
                ts: ts + 7200,
                ..key.clone()
            },
            &ps2,
        )
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(
        again,
        vec![LIVE_KEY_FRAG],
        "same parameter sets: no re-init"
    );
}
