# dtt-updater

Signed updates for DTT OS on the 70mai A800S (PLAN §5, D4, D5). Two crates:

| Crate | Runs on | What |
|---|---|---|
| `dtt-updater` (this directory) | camera | verifies and installs packages, A/B slot switch through the U-Boot environment, service-scope updates, boot-chain refusal, the socket camweb talks to |
| `dtt-release` (`release/`) | the maintainer's computer | builds payloads (zstd, deltas), signs the manifest with the offline release key, packs and verifies packages |

**Phase 0 has not run.** Every partition offset and size below is a prediction from the 2.2.31ww firmware image (PHASE0.md §4, Evidence E1/E2). Nothing here has run on a camera. Lines marked PHASE0 depend on it.

## What an update can change

| Scope | Component | Written to | After install |
|---|---|---|---|
| `reboot` | `slot` (the whole userland image, `os/` `slot.img`) | the inactive slot partition | trial boot of the new slot, automatic fallback |
| `service` | `camweb`, `netd` (`[pkg] components`) | `/pkg/<running slot>/bin/<name>` (UBI `dtt` volume) | `dtt-supervisor` restarts the service; the old binary comes back if it is not healthy within 20 s |

A `slot` package has exactly one component. The kernel is never updated (the stock 4.9.84 kernel stays until Phase 5). IPL, IPL_CUST, UBOOT, CIS and KEY_CUST can never be written; see "Boot-chain refusal".

## Package format (`dtt-update-manifest-v1`)

```
"DTTUPD01"                       8 bytes magic
manifest length                  u32 little-endian, at most 65536
manifest                         UTF-8 JSON (the exact signed bytes)
signature                        64 bytes, Ed25519
payloads                         one per component, in manifest order, back to back
```

No trailing bytes. The package file is what camweb uploads (`PUT /api/v1/update/package/{sha256}`, API.md §11); its SHA-256 is the upload id.

**Signature.** Ed25519 (RFC 8032 PureEdDSA, `verify_strict`: no small-order keys, canonical S) over the 87-byte message

```
"dtt-update-manifest-v1\0" || SHA-512(manifest bytes)
```

The prefix binds the signature to this format, so a signature from the same key over anything else can never pass. The pre-hash keeps the signed message short and fixed-size, so it fits hardware signers that limit input length. The signature is checked **before** the manifest JSON is parsed. `release_key_id` must equal the id of the key that verified it: the first 8 bytes of SHA-256(public key) as 16 hex characters (CONTRACTS "Key ids").

**Manifest.** Unknown fields are refused.

```json
{"format": "dtt-update-manifest-v1", "product": "dtt-os-a800s", "hardware": ["A800S-1"],
 "version": "1.2.0", "counter": 42, "min_counter": 40, "created_at": "2026-12-18T10:00:00Z",
 "release_key_id": "0123456789abcdef", "restart": "service",
 "components": [{"name": "camweb", "scope": "service",
                 "size_bytes": 1686676, "sha256": "<installed content>",
                 "payload_size_bytes": 81234, "payload_sha256": "<bytes in the package>",
                 "compression": "zstd",
                 "delta": {"from_sha256": "<content it applies to>", "algo": "zstd-patch"}}]}
```

- `counter` ≥ 1, `min_counter` ≤ `counter`. `restart` is `reboot` if any component has scope `reboot`.
- `compression`: `none` (then payload = content) or `zstd`.
- `delta.algo` `zstd-patch`: one zstd frame whose dictionary is the old content (zstd `--patch-from`). The camera decodes it with `ruzstd` (pure Rust, MIT) by loading the old content as a raw-content dictionary; `tests/delta.rs` decodes a fixture made by the zstd 1.6.0 CLI. `dtt-release prepare` makes the delta only when it is smaller than a plain zstd payload.
- Decoding is bounded: output is limited to `size_bytes` and to the target's `max_bytes`, and the zstd window to 32 MiB.

## Install order and checks

`verify` (also run first by `install`):

1. Magic, lengths, signature with the built-in keyring → `bad_signature`.
2. `product`, `hardware` → `wrong_product`.
3. Anti-rollback: `counter` must be greater than the current counter and at least the floor → `rollback` (below).
4. No other trial boot pending → `busy`.
5. Component rules (names, scope, one `slot` alone, sizes within the target partition) → `bad_manifest`, `no_space`. A slot install before `arm` → `not_armed`.
6. Every payload's size and SHA-256 → `bad_hash`. Delta base matches what is installed → `delta_base`.

`install` then decodes each component **into memory** and checks the content SHA-256 before anything is written.

- **Slot:** the boot-chain guard checks the target partition again; the slot partition is erased (bad blocks skipped) and written; the slot is read back and compared; `/pkg/<target>/bin` is cleared; `pending` is saved in `/data/updater/state.json`; then **one** environment write sets the trial (`dtt_len_<X>`, `dtt_try=<X>3`). The camera reboots.
- **NAND write protection.** The stock 2.2.31ww kernel has a write-protect driver, and `bringup.sh` turns it on at boot (`echo 2 > /dev/apk_nand_protect`). We keep it on. `MtdFlash::write_image` and `FwEnvTool::apply` lower it (`0`) for their own write only, and raise it again (`2`) afterwards on every path (`src/protect.rs`, `tests/protect.rs`). mdev gives group `mtdw` write access to the device. If the device does not exist there is nothing to lower. PHASE0: confirm that `0` unlocks the slot and ENV partitions. If it does not, the write or the read-back fails before anything is armed.
- **Service:** `<name>.new` is written and fsynced, the current file moves to `<name>.prev`, `.new` is renamed into place, `dtt-supervisor` restarts the service and the updater waits for it to stay up. If it does not, `.prev` is restored and restarted, and the result is `unhealthy`. If it does, the counter and floor are raised.

## A/B slots through the U-Boot environment

The stock U-Boot (2.2.31ww) has the simple command parser only: no `if`, no `setexpr`, no `bootcount`, no `test`. It does have `run`, `setenv`, `saveenv`, `${var}` expansion, `nand read.e` and `bootm`, and a failing command does not stop a `;` list. Evidence: the U-Boot strings in the vendor image, and the stock `bootcmd` (PHASE0.md §4). The boot counter is therefore a chain of variables, not arithmetic. `dtt-updater boot-script` prints exactly what `arm` writes:

```
bootcmd     = run dtt_t_${dtt_try}; run dtt_boot_${dtt_slot}; run dtt_boot_a; run dtt_boot_b
dtt_t_       = echo
dtt_t_b3     = setenv dtt_try b2; saveenv; run dtt_boot_b
dtt_t_b2     = setenv dtt_try b1; saveenv; run dtt_boot_b
dtt_t_b1     = setenv dtt_try; saveenv; run dtt_boot_b
(the same for a)
dtt_boot_a   = setenv bootargs ${dtt_args} initrd=0x21000000,${dtt_len_a} dtt.slot=a; nand read.e 0x21000000 rootfs ${dtt_len_a}; nand read.e 0x22000000 KERNEL 0x240000; bootm 0x22000000
dtt_boot_b   = setenv bootargs ${dtt_args} initrd=0x21000000,${dtt_len_b} dtt.slot=b; nand read.e 0x21000000 0x4EE0000 ${dtt_len_b}; nand read.e 0x22000000 RECOVERY 0x240000; bootm 0x22000000
dtt_args     = <stock bootargs without initrd=, with our mtdparts> panic=5
dtt_slot     = a          (the confirmed slot)
dtt_stock_bootcmd = <the stock bootcmd, kept for reference and manual recovery>
```

- **Trial.** With `dtt_try=b3`, each boot decrements and saves the counter, then boots B. When it reaches empty, `dtt_t_` is a no-op and `run dtt_boot_${dtt_slot}` boots the confirmed slot. A slot that hangs uses its 3 tries, then falls back. A slot that fails to load (`bootm` returns) falls through to the next `run` in the same power cycle. A kernel panic reboots (`panic=5`).
- **Confirm.** Linux knows its slot from `dtt.slot=` on the command line. The supervisor starts the updater at boot for this (see "On demand"). `dtt-updater serve` confirms a trial when every critical service has been up for 60 s: one environment write sets `dtt_slot`, clears `dtt_try`, and records `dtt_counter`/`dtt_floor`. If the trial is not healthy after 300 s, it asks the supervisor to reboot, which spends a try.
- **Fallback.** `boot-check` at service start sees "running slot ≠ trial slot, no tries left", clears `pending` and reports `rolled_back` in `status`.
- **Kernel.** Slot A boots the stock kernel in KERNEL, slot B the identical copy in RECOVERY (both 4 MiB; the uImage is 0x215217 bytes; the stock 0x240000 read stays). The kernel read length is not changed (D4).
- **Never saved:** `bootargs` (built per boot). The env guard refuses any script that `saveenv`s after `setenv bootargs`.
- **Environment writes.** There is a single environment copy (`fw_env.config`: `/dev/mtd5 0x0 0x20000 0x40000`, no redundant copy), so writes are kept to the minimum: `arm` once, one write per install, one per confirm. Each trial boot also writes once (U-Boot `saveenv`). Writes go through `fw_setenv -s` (one script, one write), after `FwEnvTool` checks that `fw_env.config` names the environment partition, and only that: sysfs name `ENV0`, 0x40000 bytes at 0x380000 (`guard::is_env_partition`). `fw_printenv` and `fw_setenv` keep their lock file in the updater's own `/run/dtt/updater` (`-l`), not in `/run`, which the updater cannot write.
- **Lost environment.** U-Boot's built-in default environment has **no** `bootcmd` (`bootdelay=0 baudrate=115200 mtdids=... mtdparts=...`). A CRC failure means no autoboot, but the compiled-in SD-card upgrade check (`FW_DR2800.bin` + `FORCEUPD.txt`) still runs, so SD recovery still works (PLAN §8). PHASE0: confirm.
- **`arm`** (first install only, run by the maintainer over the serial console or by the first slot update). It checks that slot A holds the image it was told (length and SHA-256), keeps the stock `bootcmd` in `dtt_stock_bootcmd`, and writes the variables above in one write.

**Deferred: the exact-length rootfs read on SD install** (owner, 19 Dec 2026: not now; ENV is
left alone). Until `arm` runs, the camera boots with the `bootcmd` 70mai's update script
saved, which reads 0x780000 of `rootfs`, so the slot must stay under it (os/README.md "Sizes").
The design, for when the slot needs more: our `FW_DR2800.bin` script (tools/fwpack `pack`)
sets `bootcmd` the way 70mai's own script does (`setenv bootcmd '…; nand read.e 0x21000000
rootfs <len>; …'`, the stock command with the slot's exact 2048-padded length in both reads)
just before the `saveenv` it already does for `PackTime`: no extra write, ENV0 only, nothing
of IPL, IPL_CUST, UBOOT, CIS or KEY_CUST. The stock `bootargs` already pass
`initrd=0x21000000,0x900000`. The limit becomes the partition less two erase blocks for
bad-block skipping, 0x8C0000 (+1.25 MiB), not 0x900000. The risk is the one every `saveenv`
has: there is one environment copy, and power lost during the write leaves a bad CRC, so no
autoboot (U-Boot's default environment has no `bootcmd`); the SD-card update check still
runs, so an SD install recovers it. The same change from Linux (`arm`) would be one
`fw_setenv -s`, then `fw_printenv` read back (CRC checked) and compared before any reboot,
on DC power. D4 approves environment writes "from Linux", so the SD-script write needs the
owner's approval; `tools/emu` must also check it against the stock U-Boot command parser.

The U-Boot simulator in `tests/common/mod.rs` runs these variables exactly as the stock parser would (it panics on any other command). `tests/flow.rs` covers trial and confirm, a slot that hangs (3 tries then fallback), a slot that does not load (fallback in the same power cycle), and a data wipe.

## Anti-rollback

The current counter is the highest of `/etc/dtt/release.json` (built into the slot by `os/`), `/data/updater/state.json`, and the environment's `dtt_counter`. The floor is the higher of state and the environment's `dtt_floor`, raised to the manifest's `min_counter` on confirm. A package needs `counter > current` and `counter ≥ floor`. Wiping `/data` does not reset it, because the environment keeps it; `tests/flow.rs` checks this. Nothing in software stops someone with the serial console from editing the environment. The counter protects against downgrade over the API, not against physical access (PLAN §11).

## Boot-chain refusal

The updater cannot write the boot chain, in code, independent of any configuration (`src/guard.rs`, `tests/boot_chain.rs`):

- **By name.** A partition name is normalised (uppercase, alphanumerics only, trailing digits removed). It is refused if it is or starts with `IPL`, `IPLCUST`, `UBOOT`, `CIS`, `KEYCUST` or `SPL`, or is `NPT`, `ENV` or `BOOT` (so `ENV0` too). The environment is reachable only through `BootEnv`, never as a flash write.
- **By offset.** Any partition that starts below 0x380000 (the end of UBOOT1, the first byte of ENV) is refused, and so is one with size 0 or an overflowing end. This holds even if the partition is renamed.
- **By type.** `Flash::write_image` takes a `WritablePartition`, which only `guard::check_writable` can make. `MtdFlash` checks again right before opening the device, verifies the node is the MTD character device for that index (major 90, minor 2N), and erases only that partition.
- **Layout.** A layout that names a protected partition, or a U-Boot source offset inside the boot chain, does not load.
- **Environment.** Only `bootcmd` and `dtt_*` variables can be set. Boot scripts may only use `run`, `setenv`, `saveenv`, `echo`, `nand read.e` (never of a protected partition) and `bootm`. No `nand write`, `erase`, `mtdparts` or `writecis`.
- **Device nodes.** `dtt-updater mtd-perms` (mdev, at boot) makes the nodes of protected partitions read-only, root-only: `/dev/mtdN` becomes the read-only minor (the one `/dev/mtdNro` uses), and `/dev/mtdblockN` stays with the block layer's read-only flag (`BLKROSET`; the node is removed if the flag cannot be set). Stock vendor code that reads them, as it does on stock firmware (the stock UI reads KEY_CUST through `/dev/mtdblock9`), still can; the kernel refuses writes through either, even for root. It gives only the slot partitions and ENV0 (by `guard::is_env_partition`) to group `mtdw` (the updater's group). No other user can open flash for writing.

## Release and signing (S13)

The release key is an Ed25519 key that **never touches CI or a networked build machine**. CI builds and attests the artifacts (`.github/workflows/release.yml`). The maintainer signs the manifest on an offline machine and packs the package.

```sh
# Once, offline: make the key and record its public half.
dtt-release keygen --out /media/usb/dtt-release.key       # 0600, refuses to overwrite
dtt-release pubkey --key-file /media/usb/dtt-release.key   # → 64 hex, the built-in public key

# Build the updater with the public key (comma-separated list, for rotation):
DTT_RELEASE_PUBKEYS=<64 hex> cargo build --release --target armv7-unknown-linux-musleabihf -p dtt-updater

# Per release, on the build machine (from the CI artifacts):
dtt-release prepare --out rel/ --version 1.2.0 --counter 42 --min-counter 40 \
    --public-key <hex> --slot slot.img --slot-base previous-slot.img
#   or: --service camweb=camweb,previous-camweb

# Offline: copy rel/manifest.json over, sign, copy manifest.sig back.
dtt-release sign --dir rel/ --public-key <hex> --key-file /media/usb/dtt-release.key
#   key from stdin, e.g. an age-encrypted file: age -d key.age | dtt-release sign ... --key-file -
#   or from a hardware token via ssh-agent:      dtt-release sign ... --ssh-agent

# Back on the build machine:
dtt-release pack --dir rel/ --out dtt-os-1.2.0.dttpkg    # prints the package SHA-256
dtt-release verify --package dtt-os-1.2.0.dttpkg --public-key <hex>
```

`sign` signs the manifest file it is given, verifies the signature against `--public-key` before writing `manifest.sig`, and does nothing else (no network, no payloads needed). `created_at` comes from `SOURCE_DATE_EPOCH` when set, so `prepare` is reproducible.

### Dash-cam SD sets for the owner site

The owner site (os.dtechterminal.com `/dashcam/`) builds the first-install `FW_DR2800.bin` in the browser from the owner's own 70mai file (D9) and a **SD set**: the slot image and the MISC pictures, signed with the same release key. Format `dtt-sdcard-set-v1` (`tools/fwpack/src/sdset.rs`): `manifest.json` names `set`, `version`, `counter`, `release_key_id`, `slot` and each `misc` picture (and optionally `app` files) with size and SHA-256; `manifest.sig` is Ed25519 (`verify_strict`) over `"dtt-sdcard-set-v1" || 0x00 || SHA-512(manifest)` (82 bytes). The context differs from update packages, so a set signature is never a package signature or the reverse. The site pins the public keys from `DTT_RELEASE_PUBKEYS` (`tools/fwpack/web/build.sh`).

```sh
dtt-release sdset-prepare --out set/ --set a800s-0.1.0 --version 0.1.0 --counter 1 --public-key <hex> \
    --slot os/out/slot.img --misc boot0_480x854.jpg=os/board/a800s/misc/boot0_480x854.jpg ...  # all seven
#   [--app "DTT for Android=dtt.apk"]
dtt-release sdset-sign   --dir set/ --public-key <hex> (--key-file FILE | --ssh-agent)          # offline
dtt-release sdset-verify --dir set/ --public-key <hex>   # what the site checks: signature, then every file
```

`set/` then holds exactly the objects for R2 `dashcam/<set>/` (webflash/SITE.md "Dash cam"). No vendor byte is in a set.

### Key options

| Option | Raw Ed25519 over our message? | Notes |
|---|---|---|
| Key file (32-byte seed, hex or raw) on an offline computer, stored encrypted (age) on two USB sticks | yes | Simplest; the key exists as a file, so the offline computer is the security boundary |
| **OpenPGP card applet (YubiKey 5, Nitrokey 3) holding an Ed25519 key, used through `gpg-agent --enable-ssh-support` → `--ssh-agent`** | yes: an `ssh-ed25519` key signs the raw message | **Recommended.** The key is generated on the token or imported once from the offline backup, and never leaves it. Touch policy on. The message is 87 bytes, well inside card limits |
| PIV Ed25519 (YubiKey firmware 5.7+) via PKCS#11 | yes | Works, but needs a PKCS#11 bridge to an ssh-agent; not wired up here |
| YubiHSM 2 | yes | More than one person needs |
| FIDO2 `sk-ssh-ed25519@openssh.com` (`ssh-keygen -t ed25519-sk`) | **no** | It signs `SHA-256(application) ‖ flags ‖ counter ‖ SHA-256(message)`, not the message, so no Ed25519 verifier accepts it as a signature over our message. `dtt-release sign --ssh-agent` refuses `sk-` keys with an explanation |

Recommendation: generate the key on the offline computer, write an encrypted backup (age, passphrase) to two USB sticks kept apart, import it into a YubiKey OpenPGP applet with touch required, and sign with `--ssh-agent`. A lost token is then recoverable from the backup. A leaked key is handled by shipping a release that carries the new public key, signed with the old one, then retiring the old one.

## Failure codes

`bad_hash`, `bad_signature`, `rollback`, `wrong_product`, `no_space` (API.md §11), plus proposed additions:

| Code | Meaning |
|---|---|
| `bad_manifest` | header, JSON or field values malformed; unknown op on the socket |
| `delta_base` | the delta's `from_sha256` is not what is installed |
| `refused` | the boot-chain guard refused a write, or a package path outside staging |
| `busy` | a trial boot is pending |
| `unhealthy` | a service-scope update did not come up; the previous binary was restored |
| `not_armed` | a slot update before the boot script is in the environment |
| `io` | flash, file or environment I/O |
| `rolled_back` | (`status.code` only) the last trial boot fell back |

## On demand

The updater does not run on a normal boot (supervisor/README.md "Boot tiers"). The supervisor starts `dtt-updater serve --idle-exit-s 120`:

- when camweb asks for it (`{"op":"start","name":"updater"}`, rule `start:updater`) before it talks to the socket. That start is immediate and does not depend on cardv's state. camweb waits for `/run/dtt/updater.sock` to appear, and starts it again if a later connection fails;
- at boot, when `/data/updater/pending` exists: after camweb has come up and `/tmp/cardv_rec` plus 2 s, or 20 s at most, so a trial is confirmed or rolled back even if cardv or camweb never come up. `FileState` keeps that empty file exactly while `state.json` has `pending` (written, fsynced, before the environment write that arms the trial; removed when the trial is confirmed or its fallback recorded). `serve` also removes a marker left without a pending install.

`--idle-exit-s N`: once no trial waits for confirmation and no request came in for N s, `serve` removes its socket and exits 0; `restart = "on-failure"` leaves it stopped. Without the flag it never exits (as before).

If `/data` is lost during a trial (no marker, but `dtt_try` set), the updater does not start, the trial is not confirmed, and U-Boot falls back to the confirmed slot after its 3 tries: the safe direction.

## Socket (for camweb)

`dtt-updater serve` runs as user `updater` (no capabilities; groups `mtdw`, `media`, `dtt-update`, `dtt-ctl`). It listens on `/run/dtt/updater.sock` (mode 0660, group `dtt-update`). There is one JSON request per line, and one reply line. `install` first streams progress lines.

```
→ {"op":"status"}
← {"ok":true,"current":{"version":"1.2.0","counter":42},"floor":40,"armed":true,
   "running_slot":"a","confirmed_slot":"a","trial":null,"pending":null,"code":null}
→ {"op":"verify","path":"/mnt/mmc/.dtt-update/<sha256>"}
← {"ok":true,"state":"verified","version":"1.2.1"}
→ {"op":"install","path":"/mnt/mmc/.dtt-update/<sha256>"}
← {"event":"progress","state":"verifying","progress_pct":0}
← {"event":"progress","state":"installing","progress_pct":50}
← {"ok":true,"state":"idle","restarted":["camweb"]}        service scope
← {"ok":true,"state":"restarting","trial_slot":"b"}        slot: reboot follows
→ {"op":"confirm"}
← {"ok":true,"confirmed":false}
failure: {"ok":false,"code":"rollback","error":"counter 41 is not above the installed 42"}
```

A package path must resolve (after symlinks) to a file inside a staging directory: `/mnt/mmc/.dtt-update` or `/data/update`. camweb owns upload, resume and the API states (API.md §11). The updater owns verification and install. The camweb-side client is not written yet.

## Files

| Path | What |
|---|---|
| `/etc/dtt/layout.toml` | flash layout (`os/board/a800s/rootfs_overlay/etc/dtt/layout.toml`, PHASE0) |
| `/etc/dtt/release.json` | the running image's version and counter (written by `os/` post-build) |
| `/data/updater/state.json` | counter, floor, pending install, last error |
| `/pkg/<slot>/bin/<name>` | service overrides, per slot (a slot update starts clean). `/pkg` and `/data` are directories of one UBI volume, `dtt`, and share its free space (os/README.md) |

## Code map

`guard.rs` boot-chain refusal · `flash.rs` `Flash` trait, `FileFlash` (tests), `MtdFlash` (Linux MTD ioctls) · `env.rs` `BootEnv`, `UbootEnvFile` (tests), `FwEnvTool` · `slots.rs` boot script, trial and confirm · `package.rs`, `manifest.rs`, `keys.rs` format and signature · `delta.rs` zstd and patch decoding · `install.rs` the flow · `control.rs` the supervisor client. Tests use file-backed flash and environment only; no test touches a device.

## Depends on Phase 0

- `/proc/mtd`, sysfs `offset` on 4.9, erase size, and bad blocks: every number in `layout.toml`.
- `fw_printenv`: the real `bootcmd`/`bootargs`, whether `echo` exists in U-Boot, env size and CRC, and that only one copy exists.
- Whether `/dev/apk_nand_protect` (written `2` by the stock `demo.sh`) blocks MTD writes from Linux.
- Whether the 9 MiB at the end of `customer` is free once the vendor image is rebuilt (the stock squashfs uses 39.2 MiB of 62).
- Whether U-Boot boots RECOVERY as a normal kernel, and accepts an initrd length that is not the stock 0x900000.
- Trailing bytes after the archive: our slot commands pass the exact (2048-padded) length, and zero padding is skipped by the 4.9 initramfs unpacker. The stock `bootcmd` (used only if our variables are lost) reads 0x780000 and passes 0x900000, as it does for the stock image today; 4.9 then logs "junk in compressed archive" and keeps the unpacked files unless `CONFIG_BLK_DEV_RAM` is set. PHASE0: check the stock kernel config.
