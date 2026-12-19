//! Writes the synthetic stock image and DTT OS set inputs the owner site's page
//! tests use (`web/build.sh --fixture`): no vendor bytes (D9).
//! `cargo run -p dtt-fwpack --example synth_fixture -- OUTDIR`
use fwpack::synth;
fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("OUTDIR"));
    std::fs::create_dir_all(out.join("misc")).expect("mkdir");
    let w = |n: &str, d: &[u8]| std::fs::write(out.join(n), d).expect(n);
    w("stock.bin", &synth::stock());
    // A well-formed 70mai-style image of a version nobody tested: the site refuses it.
    let unknown = synth::stock_image(
        "20250101000000",
        &[(
            "kernel.es",
            vec![0x27, 0x05, 0x19, 0x56, 0, 0, 0, 0],
            "nand erase.part KERNEL\nnand write.e 0x21000000 KERNEL {len}",
        )],
    );
    w("unknown-stock.bin", &unknown);
    w("slot.img", &synth::slot());
    for (n, d) in synth::misc_pictures() {
        w(&format!("misc/{n}"), &d);
    }
}
