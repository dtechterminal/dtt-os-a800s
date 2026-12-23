//! `fwpack.wasm`: the dash-cam half of the owner site. The page hands it the
//! owner's own 70mai file and the signed DTT OS set it fetched; it hands back
//! `FW_DR2800.bin`, built exactly as `dtt-fwpack pack --misc --boot-env stock
//! --mma-heap 0x10000000` builds it (the tested set-up, `sdcard::check_install`). Nothing
//! here does I/O: no 70mai byte leaves the page (D9).
//!
//! Plain C ABI, no bindings generator. The page:
//! 1. `dtt_alloc(len)` for each input and copies it into the returned pointer;
//! 2. calls an export, which returns 0 (done) or 1 (refused) and leaves a JSON
//!    report, `{"ok":…}` or `{"error":"…"}`, at `dtt_report_ptr/len`, and for a
//!    built image the bytes at `dtt_output_ptr/len`;
//! 3. copies what it needs, then `dtt_free` each input and `dtt_clear()`.
//!
//! It imports one function, `env.dtt_progress(done, total)`, called while the
//! customer image is compressed (the long part).
//!
//! The rules the page must not be able to skip live here, in the install export:
//! the set's signature against the pinned keys, each file against the signed
//! manifest, the stock file against the supported versions, and the built image
//! against `sdcard::check_install` (writes only KERNEL, RECOVERY, rootfs, MISC,
//! customer; never IPL, IPL_CUST, UBOOT, CIS or KEY_CUST).

use fwpack::{image, sdcard, sdset};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// In the data of a test build only; the site's build script refuses a wasm that
/// contains it.
pub const TEST_MARK: &str = "DTT-FWPACK-TEST-BUILD-NOT-FOR-RELEASE";

/// The only names the page writes to a card, and the name it must never write.
pub const CARD_FILES: [&str; 2] = [sdcard::CARD_IMAGE, sdcard::FORCE_FILE];
pub const NEVER_ON_CARD: &str = "EUIAUTH.txt";

pub fn build_kind() -> &'static str {
    if cfg!(feature = "test-stock") {
        TEST_MARK
    } else {
        "release"
    }
}

/// What the page shows before it asks for anything.
pub fn info() -> Value {
    json!({
        "build": build_kind(),
        "set_format": sdset::FORMAT,
        "card_files": CARD_FILES,
        "never_on_card": NEVER_ON_CARD,
        "never_written": sdcard::NEVER_WRITTEN,
        "supported_stock": supported_stock(),
    })
}

/// The 70mai images the page accepts, to write back unchanged (going back to
/// the 70mai software). A test build adds the synthetic image it also accepts.
fn supported_stock() -> Vec<Value> {
    let mut v: Vec<Value> = sdcard::KNOWN_STOCK
        .iter()
        .map(|k| json!({ "version": k.version, "packtime": k.packtime, "sha256": k.sha256 }))
        .collect();
    if cfg!(feature = "test-stock") {
        v.push(json!({
            "version": "synthetic test image",
            "packtime": sdcard::SYNTH_PACKTIME,
            "sha256": image::sha256_hex(&fwpack::synth::stock()),
        }));
    }
    v
}

fn stock_json(s: &sdcard::StockInfo) -> Value {
    json!({ "version": s.version, "packtime": s.packtime, "sha256": s.sha256, "bytes": s.bytes })
}

/// The owner's file is a supported, unmodified 70mai image.
pub fn identify(stock: &[u8]) -> Result<Value, String> {
    let (s, _) = sdcard::identify_stock(stock)?;
    Ok(stock_json(&s))
}

fn keys(keys_json: &[u8]) -> Result<Vec<[u8; 32]>, String> {
    let hex: Vec<String> =
        serde_json::from_slice(keys_json).map_err(|e| format!("release keys: {e}"))?;
    sdset::parse_keys(&hex.iter().map(String::as_str).collect::<Vec<_>>())
}

/// The signed set: which version it is, which files to fetch, whether it has the app.
pub fn verify_set(manifest: &[u8], sig: &[u8], keys_json: &[u8]) -> Result<Value, String> {
    let m = sdset::verify(manifest, sig, &keys(keys_json)?)?;
    serde_json::to_value(&m).map_err(|e| e.to_string())
}

/// Files after their names: `u32le name length, name, u32le data length, data`, repeated.
pub fn unpack_files(mut b: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut out = BTreeMap::new();
    let take = |b: &mut &[u8]| -> Result<Vec<u8>, String> {
        let (n, rest) = b.split_at_checked(4).ok_or("file list cut short")?;
        let n = u32::from_le_bytes(n.try_into().unwrap()) as usize;
        let (d, rest) = rest.split_at_checked(n).ok_or("file list cut short")?;
        *b = rest;
        Ok(d.to_vec())
    };
    while !b.is_empty() {
        let name = String::from_utf8(take(&mut b)?).map_err(|_| "file name is not UTF-8")?;
        let data = take(&mut b)?;
        if out.insert(name.clone(), data).is_some() {
            return Err(format!("{name} given twice"));
        }
    }
    Ok(out)
}

pub struct Built {
    pub report: Value,
    pub image: Vec<u8>,
}

/// The install image: `files` holds the set's files by their manifest `file`
/// names (the slot image and each MISC picture).
pub fn build_install(
    stock: &[u8],
    manifest: &[u8],
    sig: &[u8],
    keys_json: &[u8],
    files: &BTreeMap<String, Vec<u8>>,
    packtime: &str,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Built, String> {
    let m = sdset::verify(manifest, sig, &keys(keys_json)?)?;
    let (stock_info, _) = sdcard::identify_stock(stock)?;
    let get = |f: &sdset::SetFile| {
        files
            .get(&f.file)
            .ok_or(format!("{} was not downloaded", f.file))
    };
    let slot = get(&m.slot)?;
    sdset::check_file(&m.slot.file, m.slot.size_bytes, &m.slot.sha256, slot)?;
    let mut misc = BTreeMap::new();
    for f in &m.misc {
        let d = files
            .get(&f.file)
            .ok_or(format!("{} was not downloaded", f.file))?;
        sdset::check_file(&f.file, f.size_bytes, &f.sha256, d)?;
        misc.insert(f.name.clone(), d.clone());
    }
    let out = sdcard::build_install(stock, slot, &misc, packtime, progress)?;
    sdcard::check_install(&out.image)?;
    Ok(Built {
        report: json!({
            "file": sdcard::CARD_IMAGE,
            "bytes": out.image.len(),
            "sha256": image::sha256_hex(&out.image),
            "packtime": out.packtime,
            "set": m.set,
            "version": m.version,
            "stock": stock_json(&stock_info),
            "vendor_bytes": out.vendor_bytes,
            "misc_bytes": out.misc_bytes,
        }),
        image: out.image,
    })
}

/// Putting the 70mai software back: only a supported, unmodified 70mai image
/// (the same check as install), written with `FORCEUPD.txt` (PLAN §8).
pub fn check_restore(stock: &[u8]) -> Result<Value, String> {
    let v = identify(stock)?;
    Ok(json!({ "stock": v, "files": CARD_FILES }))
}

/// A file found on the card is a DTT OS image this site would write.
pub fn check_ours(img: &[u8]) -> Result<Value, String> {
    let p = sdcard::check_ours(img)?;
    Ok(json!({ "packtime": p.packtime, "sha256": image::sha256_hex(img) }))
}

// ---- the C ABI ----

#[derive(Default)]
struct Out {
    report: Vec<u8>,
    output: Vec<u8>,
}

thread_local! {
    static OUT: RefCell<Out> = RefCell::new(Out::default());
}

fn finish(r: Result<(Value, Vec<u8>), String>) -> u32 {
    let (code, report, output) = match r {
        Ok((v, o)) => (0, json!({ "ok": v }), o),
        Err(e) => (1, json!({ "error": e }), Vec::new()),
    };
    OUT.with(|o| {
        *o.borrow_mut() = Out {
            report: report.to_string().into_bytes(),
            output,
        };
    });
    code
}

/// # Safety
/// `ptr..ptr+len` must be memory `dtt_alloc` returned (or `len` 0).
unsafe fn slice<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

#[cfg(target_arch = "wasm32")]
mod host {
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn dtt_progress(done: f64, total: f64);
    }
    pub fn progress(done: u64, total: u64) {
        unsafe { dtt_progress(done as f64, total as f64) }
    }
}
#[cfg(not(target_arch = "wasm32"))]
mod host {
    pub fn progress(_: u64, _: u64) {}
}

#[unsafe(no_mangle)]
pub extern "C" fn dtt_alloc(len: usize) -> *mut u8 {
    let mut v = std::mem::ManuallyDrop::new(Vec::<u8>::with_capacity(len.max(1)));
    v.as_mut_ptr()
}

/// # Safety
/// `ptr` and `len` as given to and returned by one `dtt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dtt_free(ptr: *mut u8, len: usize) {
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
}

#[unsafe(no_mangle)]
pub extern "C" fn dtt_report_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().report.as_ptr())
}
#[unsafe(no_mangle)]
pub extern "C" fn dtt_report_len() -> usize {
    OUT.with(|o| o.borrow().report.len())
}
#[unsafe(no_mangle)]
pub extern "C" fn dtt_output_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().output.as_ptr())
}
#[unsafe(no_mangle)]
pub extern "C" fn dtt_output_len() -> usize {
    OUT.with(|o| o.borrow().output.len())
}
#[unsafe(no_mangle)]
pub extern "C" fn dtt_clear() {
    OUT.with(|o| *o.borrow_mut() = Out::default());
}

#[unsafe(no_mangle)]
pub extern "C" fn dtt_info() -> u32 {
    finish(Ok((info(), Vec::new())))
}

/// # Safety
/// Inputs from `dtt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dtt_identify_stock(p: *const u8, n: usize) -> u32 {
    finish(identify(unsafe { slice(p, n) }).map(|v| (v, Vec::new())))
}

/// # Safety
/// Inputs from `dtt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dtt_check_restore(p: *const u8, n: usize) -> u32 {
    finish(check_restore(unsafe { slice(p, n) }).map(|v| (v, Vec::new())))
}

/// # Safety
/// Inputs from `dtt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dtt_check_ours(p: *const u8, n: usize) -> u32 {
    finish(check_ours(unsafe { slice(p, n) }).map(|v| (v, Vec::new())))
}

/// # Safety
/// Inputs from `dtt_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dtt_verify_set(
    mp: *const u8,
    mn: usize,
    sp: *const u8,
    sn: usize,
    kp: *const u8,
    kn: usize,
) -> u32 {
    let r = unsafe { verify_set(slice(mp, mn), slice(sp, sn), slice(kp, kn)) };
    finish(r.map(|v| (v, Vec::new())))
}

/// # Safety
/// Inputs from `dtt_alloc`. `files` as [`unpack_files`] reads it; `packtime` 14 ASCII digits.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn dtt_build_install(
    stock_p: *const u8,
    stock_n: usize,
    man_p: *const u8,
    man_n: usize,
    sig_p: *const u8,
    sig_n: usize,
    keys_p: *const u8,
    keys_n: usize,
    files_p: *const u8,
    files_n: usize,
    pt_p: *const u8,
    pt_n: usize,
) -> u32 {
    let r = (|| {
        let (stock, man, sig, keys, files, pt) = unsafe {
            (
                slice(stock_p, stock_n),
                slice(man_p, man_n),
                slice(sig_p, sig_n),
                slice(keys_p, keys_n),
                slice(files_p, files_n),
                slice(pt_p, pt_n),
            )
        };
        let pt = std::str::from_utf8(pt).map_err(|_| "PackTime is not text")?;
        let files = unpack_files(files)?;
        let b = build_install(stock, man, sig, keys, &files, pt, &mut host::progress)?;
        Ok((b.report, b.image))
    })();
    finish(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use fwpack::synth;

    pub fn pack_files(f: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
        let mut b = Vec::new();
        for (n, d) in f {
            b.extend((n.len() as u32).to_le_bytes());
            b.extend(n.as_bytes());
            b.extend((d.len() as u32).to_le_bytes());
            b.extend(d);
        }
        b
    }

    /// A set signed with a throwaway key, its files, and the key list.
    fn set() -> (Vec<u8>, Vec<u8>, Vec<u8>, fwpack::lfs::Files) {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let mut files = BTreeMap::new();
        files.insert("slot.img".to_string(), synth::slot());
        let pics = synth::misc_pictures();
        let misc: Vec<Value> = pics
            .iter()
            .map(|(n, d)| {
                files.insert(n.clone(), d.clone());
                json!({"name": n, "file": n, "size_bytes": d.len(), "sha256": image::sha256_hex(d)})
            })
            .collect();
        let slot = &files["slot.img"];
        let m = json!({
            "format": sdset::FORMAT, "product": sdset::PRODUCT, "hardware": [sdset::HARDWARE],
            "set": "a800s-0.1.0", "version": "0.1.0", "counter": 1,
            "install": sdset::InstallOptions::tested(),
            "created_at": "2026-12-19T00:00:00Z", "release_key_id": sdset::key_id(&pk),
            "slot": {"file": "slot.img", "size_bytes": slot.len(), "sha256": image::sha256_hex(slot)},
            "misc": misc,
        })
        .to_string()
        .into_bytes();
        let sig = sk.sign(&sdset::signed_message(&m)).to_bytes().to_vec();
        let hex: String = pk.iter().map(|b| format!("{b:02x}")).collect();
        (m, sig, json!([hex]).to_string().into_bytes(), files)
    }

    fn report() -> Value {
        OUT.with(|o| serde_json::from_slice(&o.borrow().report).unwrap())
    }

    #[test]
    fn info_names_the_card_rules() {
        let i = info();
        assert_eq!(i["card_files"], json!(["FW_DR2800.bin", "FORCEUPD.txt"]));
        assert_eq!(i["never_on_card"], "EUIAUTH.txt");
        assert_eq!(i["build"] == TEST_MARK, cfg!(feature = "test-stock"));
        assert!(i["supported_stock"][0]["version"] == "2.2.31ww");
        let n = i["supported_stock"].as_array().unwrap().len();
        assert_eq!(n, if cfg!(feature = "test-stock") { 2 } else { 1 });
    }

    #[test]
    fn files_round_trip_and_bad_lists_are_refused() {
        let mut f = BTreeMap::new();
        f.insert("a".to_string(), vec![1, 2, 3]);
        f.insert("b.jpg".to_string(), vec![]);
        let b = pack_files(&f);
        assert_eq!(unpack_files(&b).unwrap(), f);
        assert!(unpack_files(&b[..b.len() - 1]).is_err());
        let mut twice = b.clone();
        twice.extend(&b[..b.len() / 2 + 1]);
        assert!(unpack_files(&twice).is_err());
    }

    #[test]
    fn no_pinned_key_means_nothing_is_built() {
        let (m, sig, _, files) = set();
        let e = build_install(
            &synth::stock(),
            &m,
            &sig,
            b"[]",
            &files,
            "20261219120000",
            &mut |_, _| {},
        )
        .err()
        .unwrap();
        assert!(e.contains("no DTT release key"), "{e}");
    }

    #[test]
    fn a_changed_file_or_manifest_is_refused() {
        let (m, sig, keys, mut files) = set();
        let mut bad = m.clone();
        let i = bad.len() - 3;
        bad[i] ^= 1;
        assert!(
            verify_set(&bad, &sig, &keys)
                .unwrap_err()
                .contains("does not verify")
        );
        files.get_mut("slot.img").unwrap()[100] ^= 1;
        let e = build_install(
            &synth::stock(),
            &m,
            &sig,
            &keys,
            &files,
            "20261219120000",
            &mut |_, _| {},
        )
        .err()
        .unwrap();
        // The release build refuses the synthetic stock first; both are refusals.
        assert!(
            e.contains("slot.img: sha256") || e.contains("not one DTT OS"),
            "{e}"
        );
    }

    #[test]
    fn the_abi_reports_json() {
        let stock = synth::stock();
        let code = unsafe { dtt_identify_stock(stock.as_ptr(), stock.len()) };
        let r = report();
        if cfg!(feature = "test-stock") {
            assert_eq!(code, 0, "{r}");
            assert_eq!(r["ok"]["packtime"], sdcard::SYNTH_PACKTIME);
        } else {
            assert_eq!(code, 1);
            assert!(r["error"].as_str().unwrap().contains("not one DTT OS"));
        }
        let junk = b"PK\x03\x04";
        assert_eq!(unsafe { dtt_check_ours(junk.as_ptr(), junk.len()) }, 1);
        dtt_clear();
        assert_eq!(dtt_report_len(), 0);
    }

    /// The image the page builds is the one `dtt-fwpack` builds (tests/equivalence.rs
    /// in dtt-fwpack proves `sdcard::build_install` equals the command line).
    #[cfg(feature = "test-stock")]
    #[test]
    fn the_abi_builds_what_the_library_builds() {
        let (m, sig, keys, files) = set();
        let stock = synth::stock();
        let packed = pack_files(&files);
        let pt = b"20261219120000";
        let code = unsafe {
            dtt_build_install(
                stock.as_ptr(),
                stock.len(),
                m.as_ptr(),
                m.len(),
                sig.as_ptr(),
                sig.len(),
                keys.as_ptr(),
                keys.len(),
                packed.as_ptr(),
                packed.len(),
                pt.as_ptr(),
                pt.len(),
            )
        };
        let r = report();
        assert_eq!(code, 0, "{r}");
        let out = OUT.with(|o| o.borrow().output.clone());
        let lib = sdcard::build_install(
            &stock,
            &files["slot.img"],
            &synth::misc_pictures(),
            "20261219120000",
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(out, lib.image);
        assert_eq!(r["ok"]["sha256"], image::sha256_hex(&out));
        sdcard::check_ours(&out).unwrap();
    }
}
