//! Finding a place by name in a pack's search section: towns, streets (with the town they
//! are in) and points of interest. For the phone, which holds the section in memory; a plain
//! scan, a few milliseconds per megabyte.

use crate::format::{Name, kind};
use crate::geo::{self, Pt};
use crate::varint::Cur;

/// A place found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// [`kind`]: a place size, [`kind::STREET`] or [`kind::POI`].
    pub kind: u8,
    /// Where it is.
    pub pos: Pt,
    /// Its stored name ([`Name`]).
    pub name: String,
    /// The stored name of the town or village it is in or near; empty for towns themselves.
    pub place: String,
}

/// Lower case without the accents of Latin letters, so "malbun" finds "Malbun" and
/// "zurich" finds "Zürich". Other scripts are only lower-cased.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        out.push(match c {
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è'..='ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
            'ì'..='ï' | 'ī' | 'į' | 'ı' => 'i',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ś' | 'š' | 'ş' => 's',
            'ź' | 'ż' | 'ž' => 'z',
            'ł' => 'l',
            'ď' | 'đ' => 'd',
            'ť' | 'ţ' => 't',
            'ř' => 'r',
            'ğ' => 'g',
            c => c,
        });
    }
    out
}

struct Rec<'a> {
    kind: u8,
    pos: Pt,
    ctx: u32,
    name: &'a str,
}

fn record<'a>(c: &mut Cur<'a>) -> Option<Rec<'a>> {
    let b = c.b;
    let head = b.get(c.i..c.i + 9)?;
    let (k, x, y) = (
        head[0],
        i32::from_le_bytes(head[1..5].try_into().ok()?),
        i32::from_le_bytes(head[5..9].try_into().ok()?),
    );
    c.i += 9;
    let ctx = u32::try_from(c.get()?).ok()?;
    let len = usize::try_from(c.get()?).ok()?;
    let name = std::str::from_utf8(b.get(c.i..c.i.checked_add(len)?)?).ok()?;
    c.i += len;
    Some(Rec {
        kind: k,
        pos: Pt { x, y },
        ctx,
        name,
    })
}

/// How well a name answers the words asked for: `None` no, else smaller is better.
fn score(words: &[String], name: &str, place: &str) -> Option<u32> {
    let n = Name::parse(name);
    let own: Vec<String> = [n.local, n.latin].iter().map(|s| fold(s)).collect();
    let place = {
        let p = Name::parse(place);
        format!("{} {}", fold(p.local), fold(p.latin))
    };
    let starts = |hay: &str, w: &str| {
        hay.split(|c: char| !c.is_alphanumeric())
            .any(|x| x.starts_with(w))
    };
    let mut in_name = 0;
    for w in words {
        if own.iter().any(|o| starts(o, w)) {
            in_name += 1;
        } else if !starts(&place, w) {
            return None;
        }
    }
    if in_name == 0 {
        return None;
    }
    let whole = words.join(" ");
    Some(if own.contains(&whole) {
        0
    } else if own.iter().any(|o| o.starts_with(&whole)) {
        1
    } else {
        2
    })
}

/// The places whose names answer `query`, best first, at most `max`. Every word of the query
/// must begin a word of the name, or of the name of the town it is in ("bergstrasse vaduz").
/// Places come before streets and points; with `near`, nearer ones first among equals.
pub fn search(section: &[u8], query: &str, near: Option<Pt>, max: usize) -> Vec<Found> {
    let words: Vec<String> = fold(query)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    if words.is_empty() || section.len() < 4 {
        return Vec::new();
    }
    let recs = &section[4..];
    let count = u32::from_le_bytes(section[..4].try_into().unwrap());
    let mut c = Cur::new(recs);
    let mut hits: Vec<(u32, u8, f64, usize, Found)> = Vec::new();
    for _ in 0..count {
        let Some(r) = record(&mut c) else { break };
        let place = match r.ctx {
            0 => "",
            at => record(&mut Cur {
                b: recs,
                i: at as usize - 1,
            })
            .map_or("", |p| p.name),
        };
        let Some(s) = score(&words, r.name, place) else {
            continue;
        };
        let rank = if kind::is_place(r.kind) {
            r.kind - kind::CITY
        } else {
            16 + (r.kind - kind::POI)
        };
        let dist = near.map_or(0.0, |n| geo::dist_m(n, r.pos));
        hits.push((
            s,
            rank,
            dist,
            r.name.len(),
            Found {
                kind: r.kind,
                pos: r.pos,
                name: r.name.to_string(),
                place: place.to_string(),
            },
        ));
    }
    hits.sort_by(|a, b| {
        (a.0, a.1)
            .cmp(&(b.0, b.1))
            .then(a.2.total_cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });
    hits.into_iter().take(max).map(|h| h.4).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use crate::reader::Pack;

    #[test]
    fn the_town_is_searchable() {
        let mut p = Pack::open(fixture::town_pack(), 16).unwrap();
        let sec = p.search_section().unwrap();
        let names = |q: &str| -> Vec<String> {
            search(&sec, q, None, 10)
                .iter()
                .map(|f| Name::parse(&f.name).local.to_string())
                .collect()
        };
        assert_eq!(names("testby")[0], "Testby");
        assert_eq!(names("TEST")[..2], ["Testby", "Fuel Testby"]);
        // Accents fold both ways, and the Latin form finds the local name.
        assert_eq!(names("austurbaer"), Vec::<String>::new());
        assert_eq!(names("austurbær"), ["Austurbær"]);
        assert_eq!(names("Austurby"), ["Austurbær"]);
        // A street has one entry per neighbourhood of about 2 km it runs through.
        assert!(!names("b str").is_empty() && names("b str").iter().all(|n| n == "B Street"));
        let mut st = names("street test");
        st.dedup();
        assert_eq!(st.len(), 5, "the streets of Testby: {st:?}");
        assert!(names("zzz").is_empty() && names("  ").is_empty());
        let f = &search(&sec, "east road", None, 3)[0];
        assert_eq!(
            (f.kind, Name::parse(&f.name).local),
            (kind::STREET, "East Road")
        );
        assert!(!f.place.is_empty());
        // Nearer first among equals.
        let far = search(&sec, "street", Some(fixture::at(0.0, 1000.0)), 1);
        assert_eq!(Name::parse(&far[0].name).local, "E Street");
        assert_eq!(fold("ZÜRICH Łódź"), "zurich lodz");
        // Cut short, the section gives what it has and no panic.
        for n in 0..sec.len() {
            search(&sec[..n], "street", None, 5);
        }
    }
}
