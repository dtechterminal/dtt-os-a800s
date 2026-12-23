//! Stills and thumbnails from the VENC JPEG channels (`pipeline.rs` creates and binds them).
//!
//! A JPEG channel receives pictures only while a still is taken: start, wait for one
//! picture, stop. Sizes: `Small` and `Thumb` from the front's 640×360 port (the thumbnail is
//! not scaled down further: it is about 20–40 kB), `Large` from VPE port 1 (1280×720),
//! `Photo` from the main port at full size (with the burn-in, as the clip). The rear has one
//! JPEG channel at its encoded size (1080p) for every size.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dtt_core::media::Camera;

use super::Backend;
use super::api::check;
use super::pipeline::chn;
use super::venc::{VencSource, info};
use crate::hal::{JpegEncoder, JpegSize, StreamId};

/// How long a still may take (first picture after the channel starts).
const DEADLINE: Duration = Duration::from_millis(1500);

/// The channel for a still.
pub fn channel(camera: Camera, size: JpegSize) -> u32 {
    match (camera, size) {
        (Camera::Rear, _) => chn::JPEG_REAR,
        (Camera::Front, JpegSize::Small | JpegSize::Thumb) => chn::JPEG_SMALL,
        (Camera::Front, JpegSize::Large) => chn::JPEG_LARGE,
        (Camera::Front, JpegSize::Photo) => chn::JPEG_PHOTO,
    }
}

/// `data` is a whole JPEG (SOI at the start, EOI in the last bytes).
pub fn is_jpeg(data: &[u8]) -> bool {
    data.starts_with(&[0xff, 0xd8])
        && data.len() > 4
        && data[data.len().saturating_sub(16)..]
            .windows(2)
            .any(|w| w == [0xff, 0xd9])
}

/// The engine's JPEG encoder on the camera.
pub struct VencJpeg(pub(super) Arc<Backend>);

impl JpegEncoder for VencJpeg {
    fn encode(&mut self, camera: Camera, size: JpegSize) -> io::Result<Vec<u8>> {
        if camera == Camera::Rear && self.0.rear_error.lock().expect("rear").is_some() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "rear camera has no signal",
            ));
        }
        let a = self.0.api;
        let c = channel(camera, size);
        if !super::pipeline::is_created(c) {
            // Its camera is being restarted, or did not come back.
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "no JPEG channel: the camera is down",
            ));
        }
        // The stream facts only label the access unit; nothing reads them here.
        let mut src = VencSource::new(a, c, info(StreamId::FRONT_LOW, 0, 0, 1));
        // SAFETY: plain call.
        check("MI_VENC_StartRecvPic (JPEG)", unsafe {
            (a.MI_VENC_StartRecvPic)(c)
        })?;
        let end = Instant::now() + DEADLINE;
        let mut out = Err(io::Error::new(io::ErrorKind::TimedOut, "no JPEG picture"));
        while Instant::now() < end {
            match src.read(100) {
                Ok(Some(au)) if is_jpeg(&au.data) => {
                    out = Ok(au.data);
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    out = Err(e);
                    break;
                }
            }
        }
        // SAFETY: plain call.
        unsafe { (a.MI_VENC_StopRecvPic)(c) };
        // A picture encoded after the stop is drained so the next still starts fresh.
        while let Ok(Some(_)) = src.read(0) {}
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_map_to_channels() {
        assert_eq!(channel(Camera::Front, JpegSize::Thumb), chn::JPEG_SMALL);
        assert_eq!(channel(Camera::Front, JpegSize::Large), chn::JPEG_LARGE);
        assert_eq!(channel(Camera::Front, JpegSize::Photo), chn::JPEG_PHOTO);
        assert_eq!(channel(Camera::Rear, JpegSize::Small), chn::JPEG_REAR);
    }

    #[test]
    fn jpeg_check() {
        assert!(is_jpeg(&[0xff, 0xd8, 1, 2, 3, 0xff, 0xd9]));
        assert!(is_jpeg(&[0xff, 0xd8, 1, 2, 3, 0xff, 0xd9, 0, 0]));
        assert!(!is_jpeg(&[0xff, 0xd8, 1, 2, 3]));
        assert!(!is_jpeg(&[0, 0, 0, 1, 0x40]));
    }
}
