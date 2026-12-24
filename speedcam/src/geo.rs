//! Flat-earth geometry around the car. Every distance the service cares about is under 2 km,
//! where a local equirectangular projection is within centimetres of the great circle.

/// Mean Earth radius, metres.
pub const EARTH_R_M: f64 = 6_371_008.8;
/// Metres per degree of latitude.
pub const M_PER_DEG: f64 = EARTH_R_M * std::f64::consts::PI / 180.0;

/// East and north offset of `(lat, lon)` from `(lat0, lon0)`, metres.
pub fn offset_m(lat0: f64, lon0: f64, lat: f64, lon: f64) -> (f64, f64) {
    let east = (lon - lon0) * M_PER_DEG * ((lat0 + lat) * 0.5).to_radians().cos();
    let north = (lat - lat0) * M_PER_DEG;
    (east, north)
}

/// Distance (m) and bearing (degrees from north, 0–360) from the first point to the second.
pub fn dist_bearing(lat0: f64, lon0: f64, lat: f64, lon: f64) -> (f64, f64) {
    let (e, n) = offset_m(lat0, lon0, lat, lon);
    (e.hypot(n), norm360(e.atan2(n).to_degrees()))
}

/// The point `d` metres from `(lat, lon)` towards `bearing` degrees (tests and simulation).
pub fn travel(lat: f64, lon: f64, bearing: f64, d: f64) -> (f64, f64) {
    let b = bearing.to_radians();
    let nlat = lat + d * b.cos() / M_PER_DEG;
    let nlon = lon + d * b.sin() / (M_PER_DEG * ((lat + nlat) * 0.5).to_radians().cos());
    (nlat, nlon)
}

/// Into [0, 360).
pub fn norm360(a: f64) -> f64 {
    let r = a.rem_euclid(360.0);
    if r >= 360.0 { 0.0 } else { r }
}

/// Smallest angle between two bearings, 0–180.
pub fn angle_diff(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    if d > 180.0 { 360.0 - d } else { d }
}

/// Bearing `a` seen from bearing `b`: positive clockwise, -180 to 180.
pub fn turn(a: f64, b: f64) -> f64 {
    (a - b + 540.0).rem_euclid(360.0) - 180.0
}

/// Along-track (ahead positive) and cross-track (absolute) parts of a distance `d` at
/// `delta` degrees off the course.
pub fn along_cross(d: f64, delta_deg: f64) -> (f64, f64) {
    let r = delta_deg.to_radians();
    (d * r.cos(), (d * r.sin()).abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_bearings() {
        // 0.01° of latitude is about 1112 m.
        let (d, b) = dist_bearing(12.97, 77.59, 12.98, 77.59);
        assert!((d - 1111.9).abs() < 1.0, "{d}");
        assert!(b.abs() < 1e-6);
        let (lat, lon) = travel(12.97, 77.59, 135.0, 500.0);
        let (d, b) = dist_bearing(12.97, 77.59, lat, lon);
        assert!((d - 500.0).abs() < 0.05, "{d}");
        assert!((b - 135.0).abs() < 0.01, "{b}");
        assert_eq!(angle_diff(350.0, 10.0), 20.0);
        assert_eq!(angle_diff(10.0, 190.0), 180.0);
        assert_eq!(norm360(-30.0), 330.0);
        assert_eq!((turn(10.0, 350.0), turn(350.0, 10.0)), (20.0, -20.0));
        let (a, c) = along_cross(100.0, 30.0);
        assert!((a - 86.6).abs() < 0.1 && (c - 50.0).abs() < 1e-9);
    }
}
