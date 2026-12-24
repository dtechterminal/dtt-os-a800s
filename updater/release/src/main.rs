//! `dtt-release`: build, sign (offline), pack and verify DTT OS update packages.
//!
//! ```text
//! dtt-release keygen --out FILE
//! dtt-release pubkey --key-file FILE|-
//! dtt-release prepare --out DIR --version V --counter N [--min-counter M] [--hardware ID]...
//!                     --public-key HEX [--slot IMG [--slot-base OLD_IMG]]
//!                     [--service NAME=FILE[,BASE_FILE]]...
//! dtt-release sign    --dir DIR --public-key HEX (--key-file FILE|- | --ssh-agent [SOCKET])
//! dtt-release pack    --dir DIR --out FILE
//! dtt-release verify  --package FILE --public-key HEX
//! dtt-release release-index --tag vX.Y.Z --published-at RFC3339 --public-key HEX
//!                     --camera FILE.dttpkg
//!                     --app flavor=F,package=P,version_code=N,version_name=V,cert_sha256=HEX,file=APK
//!                     (twice: full and live) [--addon NAME=FILE.dttpkg]... [--out release.json]
//! dtt-release sdset-prepare --out DIR --set ID --version V --counter N --public-key HEX
//!                     --slot IMG --misc NAME=FILE... [--app LABEL=FILE]...
//! dtt-release sdset-sign   --dir DIR --public-key HEX (--key-file FILE|- | --ssh-agent [SOCKET])
//! dtt-release sdset-verify --dir DIR --public-key HEX
//! ```
//! See updater/README.md "Release and signing".

use std::path::{Path, PathBuf};

use dtt_release::{
    Input, ReleaseSpec, agent, pack, prepare, read_seed, sha256_hex, sign_with_seed,
};
use dtt_updater::keys::{self, Keyring};
use dtt_updater::package::Package;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("keygen") => keygen(&args[1..]),
        Some("pubkey") => pubkey(&args[1..]),
        Some("prepare") => cmd_prepare(&args[1..]),
        Some("sign") => cmd_sign(&args[1..]),
        Some("pack") => cmd_pack(&args[1..]),
        Some("verify") => cmd_verify(&args[1..]),
        Some("release-index") => cmd_release_index(&args[1..]),
        Some("sdset-prepare") => sdset_prepare(&args[1..]),
        Some("sdset-sign") => sdset_sign(&args[1..]),
        Some("sdset-verify") => sdset_verify(&args[1..]),
        _ => {
            eprintln!(
                "usage: dtt-release keygen|pubkey|prepare|sign|pack|verify|release-index|sdset-prepare|sdset-sign|sdset-verify ... (see updater/README.md)"
            );
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("dtt-release: {e}");
        std::process::exit(1);
    }
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn opts(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == name)
        .map(|w| w[1].clone())
        .collect()
}

fn need(args: &[String], name: &str) -> Result<String, String> {
    opt(args, name).ok_or_else(|| format!("{name} is required"))
}

fn read(p: &str) -> Result<Vec<u8>, String> {
    std::fs::read(p).map_err(|e| format!("{p}: {e}"))
}

fn public_key(args: &[String]) -> Result<[u8; 32], String> {
    let hex = need(args, "--public-key")?;
    dtt_updater::unhex::<32>(&hex)
        .ok_or_else(|| "--public-key must be 64 hex characters".to_string())
}

fn keygen(args: &[String]) -> Result<(), String> {
    let out = PathBuf::from(need(args, "--out")?);
    if out.exists() {
        return Err(format!("{} exists; not overwriting a key", out.display()));
    }
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut seed[..]).map_err(|e| e.to_string())?;
    let hex = zeroize::Zeroizing::new(format!("{}\n", dtt_updater::hex(&seed[..])));
    write_private(&out, hex.as_bytes())?;
    let (_, vk) = sign_with_seed(&seed, b"");
    println!("public_key {}", dtt_updater::hex(vk.as_bytes()));
    println!("key_id     {}", keys::key_id(vk.as_bytes()));
    eprintln!(
        "Secret seed written to {} (mode 0600). Keep it offline (updater/README.md).",
        out.display()
    );
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(bytes).map_err(|e| e.to_string())
}

fn pubkey(args: &[String]) -> Result<(), String> {
    let seed = read_seed(Path::new(&need(args, "--key-file")?))?;
    let (_, vk) = sign_with_seed(&seed, b"");
    println!("public_key {}", dtt_updater::hex(vk.as_bytes()));
    println!("key_id     {}", keys::key_id(vk.as_bytes()));
    Ok(())
}

/// RFC 3339 UTC from `SOURCE_DATE_EPOCH` (reproducible builds) or the clock.
fn created_at() -> String {
    let secs = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        });
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn cmd_prepare(args: &[String]) -> Result<(), String> {
    let out = PathBuf::from(need(args, "--out")?);
    let pk = public_key(args)?;
    let key_id = keys::key_id(&pk);
    let version = need(args, "--version")?;
    let counter: u64 = need(args, "--counter")?
        .parse()
        .map_err(|_| "--counter N")?;
    let min_counter: u64 = opt(args, "--min-counter")
        .map(|v| v.parse().map_err(|_| "--min-counter N"))
        .transpose()?
        .unwrap_or(0);
    let mut hardware = opts(args, "--hardware");
    if hardware.is_empty() {
        hardware.push("A800S-1".into());
    }
    let created = created_at();
    let mut owned: Vec<(String, Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    if let Some(slot) = opt(args, "--slot") {
        owned.push((
            "slot".into(),
            read(&slot)?,
            opt(args, "--slot-base").map(|b| read(&b)).transpose()?,
        ));
    }
    for s in opts(args, "--service") {
        let (name, files) = s.split_once('=').ok_or("--service NAME=FILE[,BASE]")?;
        let (file, base) = match files.split_once(',') {
            Some((f, b)) => (f, Some(read(b)?)),
            None => (files, None),
        };
        owned.push((name.into(), read(file)?, base));
    }
    if owned.is_empty() {
        return Err("nothing to release: give --slot or --service".into());
    }
    let inputs: Vec<Input> = owned
        .iter()
        .map(|(n, c, b)| Input {
            name: n,
            content: c,
            base: b.as_deref(),
        })
        .collect();
    let spec = ReleaseSpec {
        version: &version,
        counter,
        min_counter,
        hardware,
        created_at: &created,
        release_key_id: &key_id,
    };
    let (manifest, payloads) = prepare(&spec, &inputs)?;
    std::fs::create_dir_all(out.join("payloads")).map_err(|e| e.to_string())?;
    std::fs::write(out.join("manifest.json"), &manifest).map_err(|e| e.to_string())?;
    for (i, p) in payloads.iter().enumerate() {
        std::fs::write(out.join("payloads").join(format!("{i}.bin")), p)
            .map_err(|e| e.to_string())?;
    }
    println!(
        "manifest {} ({} bytes), sha256 {}",
        out.join("manifest.json").display(),
        manifest.len(),
        sha256_hex(&manifest)
    );
    println!(
        "signed message to check on the offline machine: {}",
        dtt_updater::hex(&keys::signed_message(&manifest))
    );
    Ok(())
}

fn cmd_sign(args: &[String]) -> Result<(), String> {
    let dir = PathBuf::from(need(args, "--dir")?);
    let manifest = read(dir.join("manifest.json").to_str().ok_or("path")?)?;
    // Refuse to sign anything the camera would refuse to parse.
    dtt_updater::manifest::Manifest::parse(&manifest).map_err(|e| e.to_string())?;
    let pk = public_key(args)?;
    let sig = if let Some(kf) = opt(args, "--key-file") {
        let seed = read_seed(Path::new(&kf))?;
        let (sig, vk) = sign_with_seed(&seed, &manifest);
        if vk.as_bytes() != &pk {
            return Err("the key file is not the release key given by --public-key".into());
        }
        sig
    } else if args.iter().any(|a| a == "--ssh-agent") {
        let sock = opt(args, "--ssh-agent")
            .filter(|s| !s.starts_with("--"))
            .or_else(|| std::env::var("SSH_AUTH_SOCK").ok())
            .ok_or("no SSH agent socket (SSH_AUTH_SOCK)")?;
        agent::sign(Path::new(&sock), &pk, &keys::signed_message(&manifest))?
    } else {
        return Err("give --key-file FILE or --ssh-agent".into());
    };
    // Check before writing: the camera uses exactly this verification.
    let kr = Keyring::from_hex_list(&dtt_updater::hex(&pk)).map_err(|e| e.to_string())?;
    kr.verify(&manifest, &sig)
        .map_err(|e| format!("signature check failed: {e}"))?;
    std::fs::write(dir.join("manifest.sig"), sig).map_err(|e| e.to_string())?;
    println!(
        "signed with key {}; wrote {}",
        keys::key_id(&pk),
        dir.join("manifest.sig").display()
    );
    Ok(())
}

fn cmd_pack(args: &[String]) -> Result<(), String> {
    let dir = PathBuf::from(need(args, "--dir")?);
    let out = PathBuf::from(need(args, "--out")?);
    let manifest = std::fs::read(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    let sig: [u8; 64] = std::fs::read(dir.join("manifest.sig"))
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "manifest.sig must be 64 bytes")?;
    let m = dtt_updater::manifest::Manifest::parse(&manifest).map_err(|e| e.to_string())?;
    let mut payloads = Vec::new();
    for i in 0..m.components.len() {
        payloads.push(
            std::fs::read(dir.join("payloads").join(format!("{i}.bin")))
                .map_err(|e| e.to_string())?,
        );
    }
    let (bytes, id) = pack(&manifest, &sig, &payloads)?;
    std::fs::write(&out, bytes).map_err(|e| e.to_string())?;
    println!("{} sha256 {id}", out.display());
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    let path = need(args, "--package")?;
    let pk = public_key(args)?;
    let kr = Keyring::from_hex_list(&dtt_updater::hex(&pk)).map_err(|e| e.to_string())?;
    let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let p = Package::open(&mut f, &kr).map_err(|e| e.to_string())?;
    p.check_payloads(&mut f).map_err(|e| e.to_string())?;
    let m = &p.manifest;
    println!(
        "ok: {} {} counter {} (min {}), key {}, components {:?}",
        m.product,
        m.version,
        m.counter,
        m.min_counter,
        p.key_id,
        m.components
            .iter()
            .map(|c| format!(
                "{}{}",
                c.name,
                if c.delta.is_some() { " (delta)" } else { "" }
            ))
            .collect::<Vec<_>>()
    );
    Ok(())
}

fn file_name(p: &str) -> Result<&str, String> {
    Path::new(p)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{p}: no file name"))
}

fn cmd_release_index(args: &[String]) -> Result<(), String> {
    let tag = need(args, "--tag")?;
    let published_at = need(args, "--published-at")?;
    let pk = public_key(args)?;
    let camera = need(args, "--camera")?;
    let camera_bytes = read(&camera)?;
    let mut addon_files = Vec::new();
    for a in opts(args, "--addon") {
        let (name, file) = a.split_once('=').ok_or("--addon NAME=FILE")?;
        addon_files.push((name.to_string(), file.to_string(), read(file)?));
    }
    let mut addons = Vec::new();
    for (name, file, bytes) in &addon_files {
        addons.push(dtt_release::index::AddonInput {
            name,
            asset: file_name(file)?,
            bytes,
        });
    }
    struct App {
        fields: std::collections::BTreeMap<String, String>,
        bytes: Vec<u8>,
    }
    let mut apps = Vec::new();
    for spec in opts(args, "--app") {
        let mut fields = std::collections::BTreeMap::new();
        for kv in spec.split(',') {
            let (k, v) = kv
                .split_once('=')
                .ok_or_else(|| format!("--app: {kv:?} is not key=value"))?;
            if !matches!(
                k,
                "flavor" | "package" | "version_code" | "version_name" | "cert_sha256" | "file"
            ) {
                return Err(format!("--app: unknown key {k:?}"));
            }
            fields.insert(k.to_string(), v.to_string());
        }
        let file = fields.get("file").ok_or("--app needs file=")?.clone();
        apps.push(App {
            bytes: read(&file)?,
            fields,
        });
    }
    let mut inputs = Vec::new();
    for a in &apps {
        let f = |k: &str| -> Result<&str, String> {
            a.fields
                .get(k)
                .map(String::as_str)
                .ok_or_else(|| format!("--app needs {k}="))
        };
        inputs.push(dtt_release::index::AppInput {
            flavor: f("flavor")?,
            package: f("package")?,
            version_code: f("version_code")?
                .parse()
                .map_err(|_| "--app version_code=N")?,
            version_name: f("version_name")?,
            asset: file_name(f("file")?)?,
            bytes: &a.bytes,
            cert_sha256: f("cert_sha256")?,
        });
    }
    let json = dtt_release::index::release_index(&dtt_release::index::IndexInput {
        tag: &tag,
        published_at: &published_at,
        camera_asset: file_name(&camera)?,
        camera_bytes: &camera_bytes,
        public_key: &pk,
        apps: inputs,
        addons,
    })?;
    match opt(args, "--out") {
        Some(out) => std::fs::write(&out, json).map_err(|e| format!("{out}: {e}"))?,
        None => print!("{json}"),
    }
    Ok(())
}

/// A file name inside a set folder: what the site's R2 function serves.
fn set_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if !fwpack::sdset::safe_name(name) {
        return Err(format!("{name:?} is not a name the site serves"));
    }
    Ok(dir.join(name))
}

fn sdset_prepare(args: &[String]) -> Result<(), String> {
    let out = PathBuf::from(need(args, "--out")?);
    let pk = public_key(args)?;
    let set = need(args, "--set")?;
    let version = need(args, "--version")?;
    let counter: u64 = need(args, "--counter")?
        .parse()
        .map_err(|_| "--counter N")?;
    let slot = read(&need(args, "--slot")?)?;
    let mut misc = std::collections::BTreeMap::new();
    for m in opts(args, "--misc") {
        let (name, file) = m.split_once('=').ok_or("--misc NAME=FILE")?;
        misc.insert(name.to_string(), read(file)?);
    }
    let mut app = Vec::new();
    for a in opts(args, "--app") {
        let (label, file) = a.split_once('=').ok_or("--app LABEL=FILE")?;
        let name = Path::new(file)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("--app FILE has no file name")?;
        app.push((label.to_string(), name.to_string(), read(file)?));
    }
    let created = created_at();
    let spec = dtt_release::sdset::SetSpec {
        set: &set,
        version: &version,
        counter,
        created_at: &created,
        public_key: &pk,
    };
    let manifest = dtt_release::sdset::prepare(&spec, &slot, &misc, &app)?;
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let w = |name: &str, d: &[u8]| -> Result<(), String> {
        std::fs::write(set_file(&out, name)?, d).map_err(|e| e.to_string())
    };
    w("slot.img", &slot)?;
    for (n, d) in &misc {
        w(n, d)?;
    }
    for (_, n, d) in &app {
        w(n, d)?;
    }
    w("manifest.json", &manifest)?;
    println!(
        "set {set} in {}: manifest sha256 {}",
        out.display(),
        sha256_hex(&manifest)
    );
    println!(
        "signed message to check on the offline machine: {}",
        dtt_updater::hex(&fwpack::sdset::signed_message(&manifest))
    );
    Ok(())
}

fn sdset_sign(args: &[String]) -> Result<(), String> {
    let dir = PathBuf::from(need(args, "--dir")?);
    let manifest = std::fs::read(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    // Refuse to sign anything the site would refuse to parse.
    fwpack::sdset::SetManifest::parse(&manifest)?;
    let pk = public_key(args)?;
    let sig = if let Some(kf) = opt(args, "--key-file") {
        let seed = read_seed(Path::new(&kf))?;
        let (sig, vk) = dtt_release::sdset::sign_with_seed(&seed, &manifest);
        if vk != pk {
            return Err("the key file is not the release key given by --public-key".into());
        }
        sig
    } else if args.iter().any(|a| a == "--ssh-agent") {
        let sock = opt(args, "--ssh-agent")
            .filter(|s| !s.starts_with("--"))
            .or_else(|| std::env::var("SSH_AUTH_SOCK").ok())
            .ok_or("no SSH agent socket (SSH_AUTH_SOCK)")?;
        agent::sign(
            Path::new(&sock),
            &pk,
            &fwpack::sdset::signed_message(&manifest),
        )?
    } else {
        return Err("give --key-file FILE or --ssh-agent".into());
    };
    // Check before writing: the site runs exactly this verification.
    fwpack::sdset::verify(&manifest, &sig, &[pk])
        .map_err(|e| format!("signature check failed: {e}"))?;
    std::fs::write(dir.join("manifest.sig"), sig).map_err(|e| e.to_string())?;
    println!(
        "signed with key {}; wrote {}",
        keys::key_id(&pk),
        dir.join("manifest.sig").display()
    );
    Ok(())
}

fn sdset_verify(args: &[String]) -> Result<(), String> {
    let dir = PathBuf::from(need(args, "--dir")?);
    let pk = public_key(args)?;
    let manifest = std::fs::read(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    let sig = std::fs::read(dir.join("manifest.sig")).map_err(|e| e.to_string())?;
    let m = dtt_release::sdset::verify_dir(&manifest, &sig, &pk, &mut |f| {
        std::fs::read(set_file(&dir, f)?).map_err(|e| format!("{f}: {e}"))
    })?;
    println!(
        "ok: {} {} counter {}, key {}, boot-env {} mma-heap {}, slot {} bytes, MISC {:?}{}",
        m.set,
        m.version,
        m.counter,
        m.release_key_id,
        m.install.boot_env,
        m.install.mma_heap,
        m.slot.size_bytes,
        m.misc.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        if m.app.is_empty() {
            String::new()
        } else {
            format!(
                ", app {:?}",
                m.app.iter().map(|a| a.label.as_str()).collect::<Vec<_>>()
            )
        }
    );
    Ok(())
}
