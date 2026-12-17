# Firmware analysis helpers

Used for [docs/research/a800s-firmware.md](../../docs/research/a800s-firmware.md). One Rust binary, `fwtool`, with a subcommand per helper. Inputs are vendor firmware files kept outside the repo; treat them as untrusted and never copy them into the repo. Run from the repo:

```sh
cargo run --release -p fwtool -- COMMAND ARGS...
```

| Command | Use |
|---|---|
| `split FW_DR2800.bin OUTDIR` | Split an official image into its partition payloads using the update-script header. Prints the header line, then name, offset, size and MD5 per payload. Refuses a partition name that would write outside `OUTDIR`. |
| `xref LIB.so STRING…` | Find Thumb code that loads the given strings (ldr/add-pc pairs). |
| `plt LIB.so SYMBOL…` | Resolve PLT stubs and list call sites of exported or imported functions. |
| `da LIB.so 0xADDR N [BACK]` | Disassemble N Thumb instructions from ADDR−BACK with strings, symbols and literals resolved. |
| `sym LIB.so 0xADDR…` | Name the function symbol that contains each address (`?` if none). |

Libraries come out of the `customer` payload with `unsquashfs` (e.g. `UI/lib/libzkgui.so`). Disassembly uses capstone 5.0.6 (bundled by the `capstone` crate); ELF parsing uses `object`.

Build: `cargo build --release -p fwtool` (needs a C compiler for the bundled capstone). Exit status 0 on success, 1 on an error, 2 on a usage error.

Status: working on firmware 2.2.31ww. No unit tests; the evidence is the research note.

Port check (18 Dec 2026, D3): `fwtool` replaced the former Python scripts (`split.py`, `sym.py`, `plt.py`, `xref.py`, `da.py`, pyelftools + capstone). Before they were deleted, both versions were run on the same inputs. `split` gave byte-identical payloads and identical output on all four images in `~/a800s-firmware/`. `sym` (303 addresses), `plt` (100 symbols), `xref` (44 strings) and `da` (10 start addresses, 300 instructions each) gave identical output on `libzkgui.so` from the stock 2.2.31ww `customer` partition, with Python capstone 5.0.6 and 5.0.9.
