//! `dtt-navpack`: builds map packs for DTT Dashcam from OpenStreetMap extracts, and inspects,
//! draws and routes on them. See docs/NAVIGATION.md.

mod osm;
mod pbf;
mod routecmd;

use dtt_nav::format::{self, sec};
use dtt_nav::geo::Pt;
use dtt_nav::reader::{FileSource, Pack};
use dtt_nav::render::{self, Overlay, Theme, TileCache, View};
use std::path::Path;
use std::time::Instant;

type Res<T> = Result<T, Box<dyn std::error::Error>>;
/// `--name value` pairs in the order given.
type Opts = Vec<(String, String)>;

const USAGE: &str = "dtt-navpack: map packs for DTT Dashcam

  build IN.osm.pbf OUT.dttmap [--name NAME] [--bbox W,S,E,N]
        [--detail W,S,E,N]... [--base-class motorway|trunk|primary|secondary|tertiary]
      Builds a pack. --bbox keeps one box of the extract. With --detail, only those boxes
      keep every road; elsewhere only roads of --base-class (default tertiary) and up.
  info PACK              Sizes, counts, dates.
  verify PACK            Reads the whole file and checks every checksum.
  render PACK OUT.png --at LAT,LON [--mpp M] [--up DEG] [--night] [--size WxH] [--car DEG]
      Draws the map as the camera does (names are listed, not drawn).

  bench-draw PACK --from LAT,LON --to LAT,LON [--frames N] [--mpp M] [--night] [--north]
      Draws N frames of a drive between two points (heading up, 896x416) and prints the
      time per frame. With --frames 0 only the setup runs (for instruction counts).
  route PACK LAT,LON LAT,LON [--png OUT.png] [--pages N] [--avoid-tolls] [--quiet]
      Finds the fastest route and lists what the driver is told.
  route-check PACK [--starts N] [--goals M] [--seed S] [--pages N] [--no-reference]
      Routes N x M random pairs and checks each: it adds up, breaks no restriction, and
      costs exactly what a plain Dijkstra over the whole graph finds.
  search PACK WORDS [--near LAT,LON]
      Finds places, streets and points by name, as the app does.
  fixture OUT
      Writes the made-up test town (dtt-nav's fixture, in Iceland's empty middle) as a pack,
      for tests that need a file.

Map data: (c) OpenStreetMap contributors, ODbL. A pack carries that credit.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("build") => build(&args[1..]),
        Some("info") => info(&args[1..]),
        Some("verify") => verify(&args[1..]),
        Some("render") => render_cmd(&args[1..]),
        Some("bench-draw") => bench_draw(&args[1..]),
        Some("route") => routecmd::route_cmd(&args[1..]),
        Some("route-check") => routecmd::route_check(&args[1..]),
        Some("search") => routecmd::search_cmd(&args[1..]),
        Some("fixture") => fixture(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("dtt-navpack: {e}");
        std::process::exit(1);
    }
}

/// Splits arguments into positionals and `--flag [value]` options.
pub fn parse(args: &[String], valued: &[&str]) -> Res<(Vec<String>, Opts)> {
    let (mut pos, mut opts) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(name) = a.strip_prefix("--") {
            if valued.contains(&name) {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                opts.push((name.to_string(), v.clone()));
            } else {
                opts.push((name.to_string(), String::new()));
            }
        } else {
            pos.push(a.clone());
        }
        i += 1;
    }
    Ok((pos, opts))
}

fn opt<'a>(opts: &'a [(String, String)], name: &str) -> Option<&'a str> {
    opts.iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

pub fn open(path: &str, pages: usize) -> Res<Pack<FileSource>> {
    Ok(Pack::open(FileSource::open(Path::new(path))?, pages)?)
}

fn build(args: &[String]) -> Res<()> {
    let (pos, opts) = parse(args, &["name", "bbox", "detail", "base-class"])?;
    let [input, output] = pos.as_slice() else {
        return Err("build IN.osm.pbf OUT.dttmap".into());
    };
    let mut o = osm::Options {
        base_class: format::kind::TERTIARY,
        ..Default::default()
    };
    for (n, v) in &opts {
        match n.as_str() {
            "bbox" => o.bbox = Some(osm::BBox::parse(v).ok_or("--bbox W,S,E,N in degrees")?),
            "detail" => o
                .detail
                .push(osm::BBox::parse(v).ok_or("--detail W,S,E,N in degrees")?),
            "base-class" => {
                o.base_class = match v.as_str() {
                    "motorway" => format::kind::MOTORWAY,
                    "trunk" => format::kind::TRUNK,
                    "primary" => format::kind::PRIMARY,
                    "secondary" => format::kind::SECONDARY,
                    "tertiary" => format::kind::TERTIARY,
                    _ => {
                        return Err("--base-class motorway|trunk|primary|secondary|tertiary".into());
                    }
                }
            }
            _ => {}
        }
    }
    let t0 = Instant::now();
    let mut p = pbf::Pbf::open(Path::new(input))?;
    let (mut inp, notes) = osm::read(&mut p, &o)?;
    let t_read = t0.elapsed();
    inp.name = opt(&opts, "name").map(str::to_string).unwrap_or_else(|| {
        let stem = Path::new(input)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("map");
        stem.split(['.', '-']).next().unwrap_or("map").to_string()
    });
    inp.built_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let (file, stats) = dtt_nav::build::write(&inp);
    // A pack the reader would refuse later must not leave the builder.
    let mut checked = dtt_nav::reader::Pack::open(file, 64)?;
    checked.walk()?;
    let file = checked.into_source();
    std::fs::write(output, &file)?;
    let in_len = std::fs::metadata(input)?.len();
    println!(
        "{output}: {:.2} MB from a {:.2} MB extract ({:.0} %), read {:.1} s, built {:.1} s",
        file.len() as f64 / 1e6,
        in_len as f64 / 1e6,
        file.len() as f64 * 100.0 / in_len as f64,
        t_read.as_secs_f64(),
        (t0.elapsed() - t_read).as_secs_f64()
    );
    println!(
        "  roads {} ({:.0} km routable), junctions {}, edges {}, turn restrictions {}, places and names to search {}",
        inp.roads.len(),
        stats.road_km,
        stats.nodes,
        stats.edges,
        stats.restrictions,
        stats.search
    );
    println!(
        "  tiles: {} street, {} town, {} country",
        stats.tiles[0], stats.tiles[1], stats.tiles[2]
    );
    if stats.dropped_pairs > 0 {
        println!(
            "  {} road pieces in cut-off networks are drawn but not routed",
            stats.dropped_pairs
        );
    }
    if notes.open_coast > 0 {
        println!(
            "  the coastline leaves the extract ({} open pieces): no sea is drawn",
            notes.open_coast
        );
    }
    if notes.missing_nodes > 0 {
        println!(
            "  {} ways reach outside the extract and were left out",
            notes.missing_nodes
        );
    }
    Ok(())
}

fn sec_name(id: u32) -> &'static str {
    match id {
        sec::TILES0 => "map, street level",
        sec::TILES1 => "map, town level",
        sec::TILES2 => "map, country level",
        sec::NODES => "graph junctions",
        sec::EDGES => "graph edges",
        sec::SHAPES => "edge shapes",
        sec::NAMES => "road names",
        sec::RESTR => "turn restrictions",
        sec::CELLS => "position index",
        sec::SEARCH => "search index",
        sec::PAGECRC => "page checksums",
        _ => "?",
    }
}

fn fixture(args: &[String]) -> Res<()> {
    let [out] = args else {
        return Err("fixture OUT".into());
    };
    std::fs::write(out, dtt_nav::fixture::town_pack())?;
    Ok(())
}

fn info(args: &[String]) -> Res<()> {
    let [path] = args else {
        return Err("info PACK".into());
    };
    let p = open(path, 16)?;
    let h = &p.header;
    println!("{} ({})", h.name, h.credit);
    println!(
        "  id {}  built {}  data {}",
        h.id_hex(),
        h.built_unix,
        h.data_unix
    );
    println!(
        "  box {:.4},{:.4} to {:.4},{:.4}  {:.2} MB",
        h.min.lat(),
        h.min.lon(),
        h.max.lat(),
        h.max.lon(),
        h.file_len as f64 / 1e6
    );
    println!(
        "  junctions {}  edges {}  restrictions {}",
        p.node_count(),
        p.edge_count(),
        p.restriction_count()
    );
    for s in &h.sections {
        println!("  {:>12} bytes  {}", s.len, sec_name(s.id));
    }
    Ok(())
}

fn verify(args: &[String]) -> Res<()> {
    let [path] = args else {
        return Err("verify PACK".into());
    };
    let mut p = open(path, 16)?;
    let n = p.verify()?;
    let most = p.walk()?;
    println!(
        "{path}: ok, {n} bytes in {} sections",
        p.header.sections.len()
    );
    println!(
        "largest: tile {} bytes, {} ways out of a junction, {} points in a line, {} edges in a cell",
        most[0], most[1], most[2], most[3]
    );
    Ok(())
}

pub fn latlon(s: &str) -> Res<Pt> {
    let (a, b) = s.split_once(',').ok_or("LAT,LON")?;
    Ok(Pt::from_deg(a.trim().parse()?, b.trim().parse()?))
}

pub fn write_png(path: &str, w: u32, h: u32, rgba: &[u8]) -> Res<()> {
    let f = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut e = png::Encoder::new(f, w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(rgba)?;
    Ok(())
}

fn render_cmd(args: &[String]) -> Res<()> {
    let (pos, opts) = parse(args, &["at", "mpp", "up", "size", "car"])?;
    let [pack, out] = pos.as_slice() else {
        return Err("render PACK OUT.png --at LAT,LON".into());
    };
    let mut p = open(pack, 64)?;
    let (w, h) = match opt(&opts, "size") {
        Some(s) => {
            let (a, b) = s.split_once('x').ok_or("--size WxH")?;
            (a.parse()?, b.parse()?)
        }
        None => (896, 512),
    };
    let center = latlon(opt(&opts, "at").ok_or("--at LAT,LON")?)?;
    let up: f64 = opt(&opts, "up").map(str::parse).transpose()?.unwrap_or(0.0);
    let view = View {
        center,
        m_per_px: opt(&opts, "mpp")
            .map(str::parse)
            .transpose()?
            .unwrap_or(2.0),
        up_deg: up,
        w,
        h,
        anchor: [w as f32 / 2.0, h as f32 / 2.0],
    };
    let theme = if opt(&opts, "night").is_some() {
        Theme::Night
    } else {
        Theme::Day
    };
    let car = opt(&opts, "car")
        .map(str::parse::<f64>)
        .transpose()?
        .map(|d| (center, d));
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut cache = TileCache::new(2 << 20);
    let t = Instant::now();
    let (labels, st) = render::draw(
        &mut p,
        &mut cache,
        &view,
        theme,
        &Overlay {
            car,
            ..Overlay::default()
        },
        &mut px,
    )?;
    let first = t.elapsed();
    let t = Instant::now();
    render::draw(
        &mut p,
        &mut cache,
        &view,
        theme,
        &Overlay {
            car,
            ..Overlay::default()
        },
        &mut px,
    )?;
    let next = t.elapsed();
    write_png(out, w as u32, h as u32, &px)?;
    println!(
        "{out}: {} tiles, {} features, {} segments; first frame {:.1} ms, next {:.1} ms; {} page reads, {} KiB of tiles cached",
        st.tiles,
        st.features,
        st.segments,
        first.as_secs_f64() * 1e3,
        next.as_secs_f64() * 1e3,
        p.io.page_reads,
        cache.used() / 1024
    );
    let names: Vec<String> = labels
        .iter()
        .take(12)
        .map(|l| format::Name::parse(&l.name).local.to_string())
        .collect();
    println!("  names: {}", names.join(" · "));
    Ok(())
}

/// A drive in a straight line between two points, one frame every `1/frames` of the way.
fn bench_draw(args: &[String]) -> Res<()> {
    let (pos, opts) = parse(args, &["from", "to", "frames", "mpp", "cache"])?;
    let [pack] = pos.as_slice() else {
        return Err("bench-draw PACK --from LAT,LON --to LAT,LON".into());
    };
    let mut p = open(pack, 64)?;
    let a = latlon(opt(&opts, "from").ok_or("--from")?)?;
    let b = latlon(opt(&opts, "to").ok_or("--to")?)?;
    let frames: u32 = opt(&opts, "frames")
        .map(str::parse)
        .transpose()?
        .unwrap_or(60);
    let mpp: f64 = opt(&opts, "mpp")
        .map(str::parse)
        .transpose()?
        .unwrap_or(2.0);
    let theme = if opt(&opts, "night").is_some() {
        Theme::Night
    } else {
        Theme::Day
    };
    let up = if opt(&opts, "north").is_some() {
        0.0
    } else {
        dtt_nav::geo::bearing_deg(a, b)
    };
    let (w, h) = (896, 416);
    let mut px = vec![0u8; (w * h * 4) as usize];
    let mut cache = TileCache::new(
        opt(&opts, "cache")
            .map(str::parse)
            .transpose()?
            .unwrap_or(2 << 20),
    );
    let (mut tiles, mut feats, mut segs) = (0u64, 0u64, 0u64);
    let t = Instant::now();
    for i in 0..frames {
        let at = dtt_nav::geo::lerp(a, b, f64::from(i) / f64::from(frames.max(2) - 1));
        let view = View {
            center: at,
            m_per_px: mpp,
            up_deg: up,
            w,
            h,
            anchor: [448.0, 300.0],
        };
        let over = Overlay {
            car: Some((at, up)),
            ..Overlay::default()
        };
        let (_, st) = render::draw(&mut p, &mut cache, &view, theme, &over, &mut px)?;
        tiles += u64::from(st.tiles);
        feats += u64::from(st.features);
        segs += u64::from(st.segments);
    }
    let n = f64::from(frames.max(1));
    println!(
        "{frames} frames at {mpp} m/px: {:.2} ms a frame; per frame {:.1} tiles, {:.0} features, {:.0} segments; {} tiles decoded, {} page reads, cache {} KiB",
        t.elapsed().as_secs_f64() * 1e3 / n,
        tiles as f64 / n,
        feats as f64 / n,
        segs as f64 / n,
        cache.decoded,
        p.io.page_reads,
        cache.used() / 1024
    );
    Ok(())
}
