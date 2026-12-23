//! `maxspeed` values.

/// km/h of a `maxspeed` value: `50`, `30 mph`, `RU:urban`. `None` for anything that is not one
/// limit (`none`, `signals`, `50;70`) or not a likely one.
pub fn kmh(v: &str) -> Option<u8> {
    let v = v.trim();
    if let Some((country, zone)) = v.split_once(':') {
        return zone_limit(country, zone);
    }
    let (n, factor) = match v.strip_suffix("mph") {
        Some(n) => (n, 1.609_344),
        None => (v.strip_suffix("km/h").unwrap_or(v), 1.0),
    };
    let k = (n.trim().parse::<f64>().ok()? * factor).round();
    (5.0..=200.0).contains(&k).then_some(k as u8)
}

/// The general limits OSM writes as `CC:zone`, where the cameras with them are (taginfo, Dec
/// 2026: nearly all `RU:urban`). Others are left unknown rather than guessed.
fn zone_limit(country: &str, zone: &str) -> Option<u8> {
    Some(match (country, zone) {
        ("RU", "urban") => 60,
        ("RU", "rural") => 90,
        ("RU", "motorway") => 110,
        ("RU", "living_street") => 20,
        ("AT" | "BE" | "CZ" | "DE" | "ES" | "FR" | "IT" | "PL" | "RO" | "SK" | "UA", "urban") => 50,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::kmh;

    #[test]
    fn values() {
        for (v, want) in [
            ("50", Some(50)),
            (" 90 ", Some(90)),
            ("30 mph", Some(48)),
            ("70mph", Some(113)),
            ("100 km/h", Some(100)),
            ("RU:urban", Some(60)),
            ("DE:urban", Some(50)),
            ("GB:nsl_single", None),
            ("none", None),
            ("signals", None),
            ("50;70", None),
            ("0", None),
            ("500", None),
            ("", None),
        ] {
            assert_eq!(kmh(v), want, "{v:?}");
        }
    }
}
