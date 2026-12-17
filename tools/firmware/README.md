# Firmware analysis helpers

Used for [docs/research/a800s-firmware.md](../../docs/research/a800s-firmware.md). Python 3 with `pyelftools` and `capstone` in a virtualenv outside the repo. Run with `python -I`. Inputs are vendor firmware files kept outside the repo.

| Script | Use |
|---|---|
| `split.py FW_DR2800.bin outdir` | Split an official image into its partition payloads using the update-script header. |
| `xref.py lib.so STRING…` | Find Thumb code that loads the given strings (ldr/add-pc pairs). |
| `plt.py lib.so SYMBOL…` | Resolve PLT stubs and list call sites of exported functions. |
| `da.py lib.so 0xADDR N [back]` | Disassemble N Thumb instructions with strings, symbols and literals resolved. |
| `sym.py lib.so` | List function symbols. |

Status: working on firmware 2.2.31ww. No tests; the evidence is the research note.
