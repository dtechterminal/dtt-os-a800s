# dtt-install

The program that puts DTT Dashcam on a memory card, for people without a Rust toolchain. Every release
has it for Windows (x86_64), macOS (Apple silicon and Intel in one file) and Linux (x86_64, aarch64; static), each in an
archive with the signed DTT Dashcam files beside it (`dtt-dashcam/`, RELEASING.md). How to use it is
in the main [README](../../README.md#with-the-installer-instead). The release workflow runs the same
program to make the release's ready `FW_DR2800.bin` (RELEASING.md "The ready card file").

```
dtt-install [--files FOLDER] [70MAI_FILE [CARD_OR_FOLDER]]
```

Without a file or a card it asks, so a double click is enough. It looks for the 70mai file next to
itself, in the current folder and in Downloads (any `.bin`, by SHA-256), and lists the memory cards.

1. **DTT Dashcam files** (`bundle.rs`): `manifest.json` must carry a valid signature of a key in
   `updater/keys/release-pubkeys.txt` (built in), every file its signed size and SHA-256.
2. **70mai file** (`stock.rs`): one of `fwpack::sdcard::KNOWN_STOCK`, unmodified. A folder, a ZIP,
   a damaged, modified, unknown or DTT Dashcam file each get their own message.
3. **Card** (`card.rs`, `volumes.rs`): refused are a card that is not FAT, a folder on the card
   instead of its top, the computer's own disk, a card with files that change how the bootloader updates
   (`FORCEUPD.txt`, `EUIAUTH`, `SKIPMD5`, `UPD…`), and a card with another `FW_DR2800.bin`, which may
   be the owner's only copy of 70mai's. A plain folder is fine; the owner copies the file.
4. **Building**: `fwpack::sdcard::build_install`, the function the web installer runs too. It has one
   boot set-up, `--boot-env stock --mma-heap 0x10000000`, and no option for another; `check_install` checks it
   again before the file is written. Our start-up and update pictures go to MISC (D19).
5. **Writing**: to `DTTINST.TMP`, flushed, renamed to `FW_DR2800.bin`, read back and compared. The
   computer may answer the read from its memory, so a card that loses data later is caught by the
   camera instead: its bootloader checks the file's MD5 before it installs.

No network code and no crate beyond `dtt-fwpack`'s. Exit status: 0 written, 1 refused, 2 wrong usage.

Tests: `cargo test -p dtt-install` (CI: Linux, Windows, macOS), and `tools/release/test.sh`, which
runs a `test-stock` build on the synthetic 70mai file of `fwpack::synth`. Such a build carries a mark
that `tools/release/package-installers.py` refuses.
