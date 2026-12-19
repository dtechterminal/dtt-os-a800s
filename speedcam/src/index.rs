//! Spatial grid over the stored list. The records are already sorted by 0.01° cell
//! (`dtt_core::speedcams::cell_key`, row-major), so the cells of one grid row that a search
//! box covers are one contiguous run of records: a search is one binary search pair per row,
//! with no extra memory beyond the records themselves (one 20-byte `Camera` each: 1.0 MB at
//! the 50,000-camera limit, 25 KB for the 1,244 Indian cameras netbus.in lists today).

use dtt_core::speedcams::{Camera, cell_key, cell_of};

use crate::geo::{M_PER_DEG, dist_bearing};

/// The cameras, sorted by cell.
#[derive(Debug, Default, Clone)]
pub struct Index {
    pub cameras: Vec<Camera>,
}

/// One camera near the car.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Near {
    /// Record number in the list.
    pub idx: u32,
    pub dist_m: f64,
    /// Bearing from the car to the camera, degrees.
    pub bearing_deg: f64,
}

impl Index {
    /// `cameras` must be in cell order (as `read_store` checks).
    pub fn new(cameras: Vec<Camera>) -> Index {
        Index { cameras }
    }

    pub fn len(&self) -> usize {
        self.cameras.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cameras.is_empty()
    }

    fn key(c: &Camera) -> u32 {
        let (r, col) = cell_of(c.lat_e7, c.lon_e7);
        cell_key(r, col)
    }

    /// Every camera within `radius_m` of the point, appended to `out` (cleared first).
    pub fn near(&self, lat: f64, lon: f64, radius_m: f64, out: &mut Vec<Near>) {
        out.clear();
        if self.cameras.is_empty() || !lat.is_finite() || !lon.is_finite() {
            return;
        }
        let dlat = radius_m / M_PER_DEG;
        let dlon = radius_m / (M_PER_DEG * lat.to_radians().cos().max(0.01));
        let e7 = |v: f64, lim: f64| (v.clamp(-lim, lim) * 1e7).round() as i32;
        let (r0, c0) = cell_of(e7(lat - dlat, 90.0), e7(lon - dlon, 180.0));
        let (r1, c1) = cell_of(e7(lat + dlat, 90.0), e7(lon + dlon, 180.0));
        for row in r0..=r1 {
            let lo = cell_key(row, c0);
            let hi = cell_key(row, c1);
            let a = self.cameras.partition_point(|c| Self::key(c) < lo);
            let b = self.cameras.partition_point(|c| Self::key(c) <= hi);
            for (i, c) in self.cameras[a..b.max(a)].iter().enumerate() {
                let (d, brg) = dist_bearing(lat, lon, c.lat(), c.lon());
                if d <= radius_m {
                    out.push(Near {
                        idx: (a + i) as u32,
                        dist_m: d,
                        bearing_deg: brg,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dtt_core::speedcams::{Kind, Layer};

    fn cam(lat: f64, lon: f64) -> Camera {
        Camera {
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
            kind: Kind::SpeedFixed,
            limit_kmh: None,
            bearing_ddeg: None,
            bidirectional: true,
            layer: Layer::Govt,
        }
    }

    fn sorted(mut v: Vec<Camera>) -> Index {
        v.sort_by_key(Index::key);
        Index::new(v)
    }

    /// Brute force and the grid agree on a dense random field, across cell edges.
    #[test]
    fn grid_matches_brute_force() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let cams: Vec<Camera> = (0..20_000)
            .map(|_| cam(12.9 + rnd() * 0.2, 77.5 + rnd() * 0.2))
            .collect();
        let idx = sorted(cams.clone());
        let mut out = Vec::new();
        for _ in 0..200 {
            let (lat, lon) = (12.9 + rnd() * 0.2, 77.5 + rnd() * 0.2);
            idx.near(lat, lon, 1500.0, &mut out);
            let want = idx
                .cameras
                .iter()
                .filter(|c| dist_bearing(lat, lon, c.lat(), c.lon()).0 <= 1500.0)
                .count();
            assert_eq!(out.len(), want);
            for n in &out {
                let c = idx.cameras[n.idx as usize];
                assert!((dist_bearing(lat, lon, c.lat(), c.lon()).0 - n.dist_m).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn negative_coordinates_and_empty() {
        let idx = sorted(vec![
            cam(-33.8688, 151.2093),
            cam(-33.8700, 151.2100),
            cam(40.0, -74.0),
        ]);
        let mut out = Vec::new();
        idx.near(-33.869, 151.209, 500.0, &mut out);
        assert_eq!(out.len(), 2);
        idx.near(40.0005, -74.0005, 100.0, &mut out);
        assert_eq!(out.len(), 1);
        Index::default().near(0.0, 0.0, 1000.0, &mut out);
        assert!(out.is_empty());
        idx.near(f64::NAN, 0.0, 1000.0, &mut out);
        assert!(out.is_empty());
    }

    /// The memory figure above (speedcam/README.md "Memory").
    #[test]
    fn a_camera_is_20_bytes_in_memory() {
        assert_eq!(std::mem::size_of::<Camera>(), 20);
    }

    /// 200,000 cameras: a search stays well under a millisecond on the host.
    #[test]
    fn scales_to_the_limit() {
        let mut v = Vec::with_capacity(200_000);
        for i in 0..200_000u32 {
            let lat = 8.0 + (i % 1000) as f64 * 0.029;
            let lon = 68.0 + (i / 1000) as f64 * 0.145;
            v.push(cam(lat, lon));
        }
        let idx = sorted(v);
        let mut out = Vec::new();
        let t = std::time::Instant::now();
        for k in 0..1000 {
            idx.near(20.0 + k as f64 * 0.001, 78.0, 1500.0, &mut out);
        }
        assert!(t.elapsed().as_millis() < 2000, "{:?}", t.elapsed());
    }
}
