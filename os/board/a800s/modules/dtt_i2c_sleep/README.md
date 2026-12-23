# dtt_i2c_sleep: the motion sensor's reads sleep

Our own kernel module for the stock 4.9.84 kernel of the A800S, GPL-2.0 ([COPYING](COPYING)). The stock I2C driver starts a transfer and then loops on the controller's "done" bit. recorderd reads the motion sensor 32 times a second and bus 2 runs at 100 kHz, so that loop is most of the 30 ms/s of its `motion-in` thread. This module does the same transfer and sleeps in place of the loop.

**Not yet run on the camera.** In lab images only, and nothing loads it at boot.

## Use

In a lab image (`DTT_DEBUG_LAB_DIR`, [os/README.md](../../../../README.md) "Debug image: lab access"):

```sh
dtt-lab-i2c-sleep on        # also while the recorder runs
dtt-lab-i2c-sleep status
dtt-lab-i2c-sleep off       # a reboot does it too
```

| Counter | Meaning |
|---|---|
| `transfers` | done by the module |
| `passed` | other chips and other kinds of transfer, given to the stock function |
| `fallbacks` | went wrong here and were done again by the stock function; at 5 the stock driver has the bus for good (until `off` and `on`) |
| `polls` | extra waits of 10 to 20 µs because a transfer took longer than calculated |

The kernel log has one line for `on`, one for `off`, and one for each fallback (five at most).

## What it takes over

One kind of transfer: bus 2, address 0x4c, a write of one byte and a read of 1 to 32 bytes with no other flags, not in atomic context. Everything else goes to `ms_i2c_xfer` with its arguments unchanged: the power chip at 0x30, 0x27, writes to the sensor, `comGsnr.ko`'s single messages. Buses 0 and 1 keep the stock algorithm and never come here.

Anything unexpected (no acknowledge, no "done" within 20 ms, not idle after the stop) resets the controller as the stock driver does and gives the whole transfer to `ms_i2c_xfer`, whose result the caller gets. The fifth time in all puts the stock algorithm back.

It does not load if the bus is not the stock driver's, the controller is not at 0x1f223400 or not in DMA mode without interrupts, or the kernel has no high-resolution timers. The module loader itself refuses another kernel (vermagic).

**Unload.** `master_xfer` is only called with the adapter's bus lock held (every stock module goes through `i2c_transfer`; none imports `__i2c_transfer`, `ms_i2c_xfer` or `MDrv_HWI2C_*`), so with the lock taken nobody is inside the module. The I2C core and i2c-dev also look at `adap->algo` without the lock, so our copy of the algorithm is not freed: each load leaves 64 bytes behind, with only stock functions in them.

## The stock steps

Read from the disassembly of the stock kernel (2.2.31ww). Registers are byte offsets as the driver counts them; offset `r` is at `((r >> 1) << 2) + (r & 1)` from the base.

| Step | Stock function | Here |
|---|---|---|
| 0x00 bit 0 on, 1 µs, off, 1 µs | `ms_i2c_xfer_common` | `reset_controller` |
| 0x46 bit 5 off: stop at the end (before the read twice) | `HAL_HWI2C_DMA_SetTxfrStop` | `sleep_read` |
| read 0x5d; 0x5c = 7-bit address | `HAL_HWI2C_DMA_SetSlaveAddr` | `set_slave` |
| write: 0x4a = the byte, 0x52 = 1, 0x54 and 0x56 = 0 | `HAL_HWI2C_DMA_WriteBytes` | `sleep_read` |
| read: 0x52 = 0, 0x54 and 0x56 = length, 0x60 \|= 0x90, 0x42 and 0x44 = buffer | `HAL_HWI2C_DMA_ReadBytes`, `_SetMiuAddr` | `sleep_read` |
| 0x40 bit 1 on, off; bit 3 on, off; 0x48 bit 0 on (clears done) | `HAL_HWI2C_DMA_WaitDone` | `reset_dma` |
| 0x46 bit 6 = read; 0x5e bit 0 on: start | same | `run` |
| **loop** until 0x48 bit 0, 30,000 times at most | same | **sleep** (9 bits a byte, 10 µs a bit), then every 10 to 20 µs, 20 ms at most |
| 0x48 bit 0 on; 0x05 bit 0 set = no acknowledge | same | `run` |
| 0x03 bit 0 on; wait for 0x0a bits 0-4 = 0 or 0x08 bit 0; 0x08 bit 0 on | `HAL_HWI2C_Stop` | `stop` |

- The bus is 100 kHz: the device tree has `i2c-speed = 2` for bus 2, for which `_MDrv_HWI2C_SetClk` sets the 12 MHz clock and counts of 55 and 57. That the controller adds 8 clocks a bit is inferred (all the driver's speeds then come out round). If it were wrong, only `polls` would show it.
- The stock read is "read mode 0": a write with a stop, then a read, no repeated start. The same here.
- The buffer is ours, a page from `dma_alloc_coherent(NULL, …)` as the stock driver's. The stock read sets its own address every time, so the two do not disturb each other.
- Structure offsets (`struct i2c_adapter`, `i2c_algorithm`, `i2c_lock_operations`, `i2c_msg`, `platform_device`, `dma_map_ops`) are from the disassembly of `i2c_transfer`, `__i2c_transfer`, `i2c_get_adapter`, `i2c_adapter_lock_bus`, `mstar_i2c_probe` and `MDrv_HWI2C_DMA_Alloc`; `check_layouts()` compares them when the module is compiled.

## Build

```sh
./build.sh             # Docker; replaces dtt_i2c_sleep.ko
./build.sh --verify    # builds and compares with the .ko that is here
```

`os/build.sh` does not build it: the `.ko` is in the repository, so an image build costs nothing more. `build.sh` uses kernel.org's `linux-4.9.84.tar.xz` (checked against its SHA-256), GCC 9 of Debian 11 and [kernel.config](kernel.config); it prepares the kernel's headers and scripts and builds no kernel. The kernel has no symbol versions, so a wrong structure layout would load: hence `check_layouts()` and `check.py`. [stock.symvers](stock.symvers) lists the names we import, each exported by the stock kernel; any other name fails the build. The module carries the hash of what it was made from (`source-id`); `post-build.sh` and a test of the supervisor crate refuse a `.ko` older than its source.

## Checks

| Check | Command | Result (22 Dec 2026) |
|---|---|---|
| What the module loader compares, against a stock module | `python3 check.py dtt_i2c_sleep.ko --stock-module comGsnr.ko` | 9 of 9 |
| The `.ko` beside the stock kernel's own code in Unicorn, on a model of the controller that the stock driver set up. Register accesses, results, other addresses, failures, five of them, unload, refusals | `python3 check.py dtt_i2c_sleep.ko --kernel Image --symbols kallsyms.txt` (`pip install unicorn`; vendor files, not in the repository) | 75 of 75. The accesses are the stock driver's, one for one, but for the repeated reads of "done" and the buffer's address |
| Load and unload 300 times with six threads on the bus, on a real 4.9.84 kernel, SMP and preemptible, in QEMU; then every kind of failure | `test/run.sh` | no error in about 150,000 transfers compared; 56 runs in parallel groups of 14, all passed |

Both tests fail with a module that unloads without the lock, frees its copy, never gives up or takes any address. The QEMU test compiles the module with another register address (its controller is a page of RAM); the Unicorn check uses the `.ko` itself.

What only the camera can show: the real controller's behaviour with sleeps in between, the time per bit, and the saving (docs/RECORDERD-VALIDATION.md V33).

## GPL

The module and its test module are GPL-2.0, unlike the rest of the repository. Whoever gets the `.ko` must get its source, build files and licence: they are all in this directory. A release's `sources.tar` has the whole of `os/` (`dtt-os/`), so it already carries them (os/README.md "Our kernel modules").
