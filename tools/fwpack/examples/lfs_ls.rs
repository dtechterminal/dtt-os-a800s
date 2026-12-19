//! Lists a littlefs image's files with their sha256 (`cargo run --example lfs_ls -- misc.es`).
use sha2::{Digest, Sha256};
fn main() {
    let p = std::env::args().nth(1).expect("image path");
    let img = std::fs::read(&p).expect("read");
    for (n, d) in fwpack::lfs::read(&img).expect("littlefs") {
        println!(
            "{n} {} {}",
            d.len(),
            fwpack::image::hex_lower(&Sha256::digest(&d))
        );
    }
}
