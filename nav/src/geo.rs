//! Small geometry on micro-degree coordinates. Distances are on a sphere, good to a few parts
//! in a thousand, which is all a road map needs.

/// A point: `x` longitude, `y` latitude, micro-degrees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pt {
    /// Longitude, micro-degrees.
    pub x: i32,
    /// Latitude, micro-degrees.
    pub y: i32,
}

/// Metres per micro-degree of latitude.
pub const M_PER_UDEG: f64 = 0.111_194_926_6;

impl Pt {
    /// From degrees.
    pub fn from_deg(lat: f64, lon: f64) -> Pt {
        Pt {
            x: (lon * 1e6).round() as i32,
            y: (lat * 1e6).round() as i32,
        }
    }
    /// Latitude in degrees.
    pub fn lat(self) -> f64 {
        f64::from(self.y) / 1e6
    }
    /// Longitude in degrees.
    pub fn lon(self) -> f64 {
        f64::from(self.x) / 1e6
    }
}

/// `cos` of a latitude given in micro-degrees.
pub fn cos_lat(y: i32) -> f64 {
    (f64::from(y) / 1e6).to_radians().cos()
}

/// Distance in metres (flat approximation around the pair's mean latitude; under 0.1 % off
/// below 100 km).
pub fn dist_m(a: Pt, b: Pt) -> f64 {
    let c = cos_lat(((i64::from(a.y) + i64::from(b.y)) / 2) as i32);
    let dx = (f64::from(b.x) - f64::from(a.x)) * c;
    let dy = f64::from(b.y) - f64::from(a.y);
    (dx * dx + dy * dy).sqrt() * M_PER_UDEG
}

/// Bearing from `a` to `b`, degrees clockwise from north, 0 to 360.
pub fn bearing_deg(a: Pt, b: Pt) -> f64 {
    let c = cos_lat(((i64::from(a.y) + i64::from(b.y)) / 2) as i32);
    let dx = (f64::from(b.x) - f64::from(a.x)) * c;
    let dy = f64::from(b.y) - f64::from(a.y);
    dx.atan2(dy).to_degrees().rem_euclid(360.0)
}

/// `b - a` folded into -180..180.
pub fn angle_diff(a: f64, b: f64) -> f64 {
    (b - a + 540.0).rem_euclid(360.0) - 180.0
}

/// The point of segment `a`–`b` nearest to `p`: (distance in metres, fraction along 0..1).
pub fn project(p: Pt, a: Pt, b: Pt) -> (f64, f64) {
    let c = cos_lat(p.y);
    let ax = (f64::from(a.x) - f64::from(p.x)) * c;
    let ay = f64::from(a.y) - f64::from(p.y);
    let bx = (f64::from(b.x) - f64::from(p.x)) * c;
    let by = f64::from(b.y) - f64::from(p.y);
    let (dx, dy) = (bx - ax, by - ay);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 {
        (-(ax * dx + ay * dy) / l2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (qx, qy) = (ax + t * dx, ay + t * dy);
    ((qx * qx + qy * qy).sqrt() * M_PER_UDEG, t)
}

/// The point at fraction `t` of `a`–`b`.
pub fn lerp(a: Pt, b: Pt, t: f64) -> Pt {
    Pt {
        x: (f64::from(a.x) + (f64::from(b.x) - f64::from(a.x)) * t).round() as i32,
        y: (f64::from(a.y) + (f64::from(b.y) - f64::from(a.y)) * t).round() as i32,
    }
}

/// Length of a line in metres.
pub fn length_m(pts: &[Pt]) -> f64 {
    pts.windows(2).map(|w| dist_m(w[0], w[1])).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_bearings() {
        // Vaduz castle to Schaan station: about 3.5 km, a little west of north.
        let a = Pt::from_deg(47.1394, 9.5244);
        let b = Pt::from_deg(47.1682, 9.5089);
        let d = dist_m(a, b);
        assert!((d - 3410.0).abs() < 40.0, "{d}");
        let br = bearing_deg(a, b);
        assert!((br - 340.0).abs() < 3.0, "{br}");
        assert!((angle_diff(350.0, 10.0) - 20.0).abs() < 1e-9);
        assert!((angle_diff(10.0, 350.0) + 20.0).abs() < 1e-9);
        // One degree of latitude.
        let d = dist_m(Pt::from_deg(0.0, 0.0), Pt::from_deg(1.0, 0.0));
        assert!((d - 111_195.0).abs() < 5.0, "{d}");
    }

    #[test]
    fn projection() {
        let a = Pt::from_deg(47.0, 9.0);
        let b = Pt::from_deg(47.0, 9.01);
        let p = Pt::from_deg(47.001, 9.005);
        let (d, t) = project(p, a, b);
        assert!((d - 111.2).abs() < 0.5, "{d}");
        assert!((t - 0.5).abs() < 1e-6);
        assert_eq!(project(Pt::from_deg(47.0, 8.99), a, b).1, 0.0);
    }
}
