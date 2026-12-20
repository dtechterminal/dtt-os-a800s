//! Mains frequency by country, for the camera's anti-flicker (API.md §10.3).
//!
//! Lights on the mains flicker at twice its frequency; the auto exposure avoids banding when it
//! knows which. The phone tells the camera its country (ISO 3166-1 alpha-2) when it sets the
//! time; camweb turns it into the anti-flicker setting unless a person chose one.

/// Countries on 60 Hz throughout (the mains tables by country). Everywhere else is 50 Hz, except
/// [`SPLIT`].
#[rustfmt::skip]
const HZ60: &[&str] = &[
    // North America and US territories.
    "US", "CA", "MX", "PR", "VI", "GU", "AS", "MP", "UM", "BM", "BS", "KY", "TC", "VG",
    // Central America.
    "BZ", "GT", "SV", "HN", "NI", "CR", "PA",
    // Caribbean.
    "CU", "DO", "HT", "AW", "TT", "AG", "KN", "MS",
    // South America.
    "BR", "CO", "VE", "EC", "PE", "SR", "GY",
    // Asia and the Pacific.
    "KR", "TW", "PH", "SA", "FM", "MH", "PW",
    // Africa.
    "LR",
];

/// Countries split between 50 and 60 Hz: the setting is left as it is.
const SPLIT: &[&str] = &["JP"];

/// A country code as sent (`in`, ` IN `), upper-cased; `None` unless two ASCII letters.
pub fn country_code(s: &str) -> Option<String> {
    let s = s.trim();
    (s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic())).then(|| s.to_ascii_uppercase())
}

/// The mains frequency in `country` (50 or 60), or `None` for a split country or a code that is
/// not two letters.
pub fn mains_hz(country: &str) -> Option<u32> {
    let c = country_code(country)?;
    if SPLIT.contains(&c.as_str()) {
        None
    } else if HZ60.contains(&c.as_str()) {
        Some(60)
    } else {
        Some(50)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countries() {
        assert_eq!(mains_hz("IN"), Some(50));
        assert_eq!(mains_hz("in"), Some(50));
        assert_eq!(mains_hz("DE"), Some(50));
        assert_eq!(mains_hz("AR"), Some(50));
        assert_eq!(mains_hz("US"), Some(60));
        assert_eq!(mains_hz("br"), Some(60));
        assert_eq!(mains_hz("KR"), Some(60));
        assert_eq!(mains_hz("SA"), Some(60));
        assert_eq!(mains_hz("JP"), None);
        assert_eq!(mains_hz(""), None);
        assert_eq!(mains_hz("IND"), None);
        assert_eq!(mains_hz("1N"), None);
        assert_eq!(country_code(" gb "), Some("GB".into()));
    }
}
