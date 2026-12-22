#!/usr/bin/env python3
"""Checks dtt_i2c_sleep.ko against the stock A800S kernel (README.md "Checks").

    python3 check.py dtt_i2c_sleep.ko                     what the module loader compares
    python3 check.py dtt_i2c_sleep.ko --stock-module comGsnr.ko
                                                          the same against a stock module
    python3 check.py dtt_i2c_sleep.ko --kernel Image --symbols kallsyms.txt
                                                          and the module's own code run next to
                                                          the stock kernel's, in Unicorn

The last form needs `pip install unicorn`, the stock kernel's uncompressed Image and its
/proc/kallsyms. Both are vendor files: they stay out of the repo. It loads the .ko beside the
stock Image, lets the stock code set up bus 2 on a model of the controller, sends the same
transfers through the stock i2c_transfer with and without the module, and compares every
register access.
"""
import argparse
import os
import struct
import subprocess
import sys

VERMAGIC = "4.9.84 SMP preempt mod_unload ARMv7 thumb2 p2v8 "
MODULE_SIZE, MODULE_INIT, MODULE_EXIT = 0x200, 0xE8, 0x1CC
HERE = os.path.dirname(os.path.abspath(__file__))

results = {"ok": 0, "FAIL": 0}


def check(what, ok, detail=""):
    results["ok" if ok else "FAIL"] += 1
    print(f"{'ok  ' if ok else 'FAIL'} {what}{'' if ok or not detail else ': ' + str(detail)}")


# --- ELF ------------------------------------------------------------------------------------


class Elf:
    def __init__(self, path):
        b = self.b = open(path, "rb").read()
        assert b[:6] == b"\x7fELF\x01\x01", f"{path}: not a 32-bit little-endian ELF file"
        shoff, = struct.unpack_from("<I", b, 32)
        entsize, n, strndx = struct.unpack_from("<3H", b, 46)
        self.sec = [list(struct.unpack_from("<10I", b, shoff + i * entsize)) for i in range(n)]
        names = self.sec[strndx][4]
        self.names = [self.cstr(names + s[0]) for s in self.sec]
        symtab = next(s for s in self.sec if s[1] == 2)
        strs = self.sec[symtab[6]][4]
        self.syms = []
        for i in range(symtab[5] // 16):
            name, value, size, info, _, shndx = struct.unpack_from("<3I2BH", b, symtab[4] + i * 16)
            self.syms.append((self.cstr(strs + name), value, info, shndx))

    def cstr(self, off):
        return self.b[off:self.b.index(b"\0", off)].decode()

    def data(self, name):
        s = self.sec[self.names.index(name)]
        return self.b[s[4]:s[4] + s[5]]

    def relocs(self, index):
        for s in self.sec:
            if s[1] == 9 and s[7] == index:
                for i in range(s[5] // 8):
                    off, info = struct.unpack_from("<2I", self.b, s[4] + i * 8)
                    yield off, info & 0xFF, self.syms[info >> 8]

    def modinfo(self):
        return dict(e.split("=", 1) for e in self.data(".modinfo").decode().split("\0") if "=" in e)

    def this_module(self):
        i = self.names.index(".gnu.linkonce.this_module")
        at = {sym[0]: off for off, _, sym in self.relocs(i)}
        return self.sec[i][5], at.get("init_module"), at.get("cleanup_module")

    def undefined(self):
        return {s[0] for s in self.syms if s[3] == 0 and s[0]}


def check_static(ko, stock_module):
    info = ko.modinfo()
    check("vermagic", info.get("vermagic") == VERMAGIC, info.get("vermagic"))
    check("licence GPL", info.get("license") == "GPL", info.get("license"))
    src = subprocess.run(["sh", os.path.join(HERE, "source-id")], capture_output=True, text=True).stdout.strip()
    check("built from the source that is here", src and info.get("dtt_src") == src, (info.get("dtt_src"), src))
    want = (MODULE_SIZE, MODULE_INIT, MODULE_EXIT)
    check("struct module: size, init and exit", ko.this_module() == want, ko.this_module())
    with open(os.path.join(HERE, "stock.symvers")) as f:
        exports = {line.split("\t")[1] for line in f}
    check("imports only names in stock.symvers", ko.undefined() <= exports, ko.undefined() - exports)
    check("no symbol versions (the stock kernel has none)", "__versions" not in ko.names)
    if stock_module:
        s = Elf(stock_module)
        name = os.path.basename(stock_module)
        check(f"vermagic as in {name}", s.modinfo()["vermagic"] == info["vermagic"], s.modinfo()["vermagic"])
        check(f"struct module as in {name}", s.this_module() == ko.this_module(), s.this_module())
        check(f"no symbol versions in {name}", "__versions" not in s.names)


# --- The stock kernel and the module in Unicorn -----------------------------------------------

KBASE = 0xC0008000
REG = 0xFD223400  # 0x1f223400 in the stock kernel's static map
MOD, STACK, HEAP, HOOKS, STOP = 0xBFC00000, 0xC4000000, 0xC5000000, 0xC6000000, 0xC6000F00
DMA_VIRT, DMA_PHYS = 0xC7000000, 0x27000000
MIU_BASE = 0x20000000
NEVER = 1 << 62


class Controller:
    """Bus 2's controller as far as the DMA transfers use it; time in us."""

    def __init__(self, m):
        self.m, self.word, self.trace = m, {}, []
        self.mode = None  # nack-write, nack-read, hang-write, hang-read, slow, busy
        self.done_at, self.starts, self.memory = NEVER, [], bytes((i * 7 + 3) & 0xFF for i in range(256))
        self.pointer = 0

    def byte(self, r):
        return self.word.get(r & ~1, 0) >> (8 * (r & 1)) & 0xFF

    def read(self, off, size):
        r = off >> 2 << 1
        if self.m.now >= self.done_at:
            self.word[0x48] = self.word.get(0x48, 0) | 1
        self.trace.append(("r", r, size, None))
        return self.word.get(r, 0)

    def write(self, off, size, v):
        r = (off >> 2 << 1) + (off & 1)
        self.trace.append(("w", r, size, v))
        if size == 1:
            sh = 8 * (r & 1)
            new = self.word.get(r & ~1, 0) & ~(0xFF << sh) | v << sh
        else:
            new = v & 0xFFFF
        r &= ~1
        if r in (0x48, 0x08) and new & 1:  # write 1 to clear
            new &= ~1
            if r == 0x48:
                self.done_at = NEVER
        if r == 0x5E and new & 1:
            new &= ~1
            self.start()
        if r == 0x02 and new & 0x100:  # stop
            new &= ~0x100
        self.word[r] = new
        self.word[0x0A] = 3 if self.mode == "busy" else 0

    def start(self):
        w = self.word.get
        read, n = bool(w(0x46, 0) & 0x40), w(0x54, 0) | w(0x56, 0) << 16
        cmd = bytes(self.byte(0x4A + i) for i in range(self.byte(0x52)))
        self.starts.append((read, w(0x5C, 0), cmd, n))
        bits = 9 * (1 + (n if read else len(cmd))) + 2
        kind = "read" if read else "write"
        self.word[0x04] = 0x100 if self.mode == f"nack-{kind}" else 0
        self.done_at = NEVER if self.mode == f"hang-{kind}" else self.m.now + bits * (12 if self.mode == "slow" else 10)
        if read and self.mode is None or self.mode == "slow" and read:
            addr = (w(0x42, 0) | w(0x44, 0) << 16) + MIU_BASE
            data = bytes(self.memory[(self.pointer + i) & 0xFF] for i in range(n))
            self.m.uc.mem_write(addr - DMA_PHYS + DMA_VIRT, data)
        elif cmd:
            self.pointer = cmd[0]


class Machine:
    def __init__(self, image, symbols, ko):
        from unicorn import Uc, UC_ARCH_ARM, UC_MODE_THUMB, UC_HOOK_CODE, UC_HOOK_MEM_INVALID
        from unicorn import arm_const as a
        self.a = a
        self.uc = uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB)
        uc.ctl_set_cpu_model(a.UC_CPU_ARM_CORTEX_A7)
        self.now, self.log, self.slept, self.heap = 0, [], [], HEAP
        self.refs = {"adapter": 0, "dma": 0, "map": 0, "lock": 0, "mem": 0}
        self.sym, self.exports = {}, {}
        for line in open(symbols):
            p = line.split()
            if len(p) == 3 and p[0][:2] in ("c0",):
                self.sym.setdefault(p[2], int(p[0], 16))
        img = open(image, "rb").read()
        uc.mem_map(0xC0000000, 0x3000000)
        uc.mem_write(KBASE, img)
        for name, at in self.sym.items():
            if name.startswith("__ksymtab_"):
                self.exports[name[10:]], = struct.unpack("<I", uc.mem_read(at, 4))
        for base in (MOD, STACK, HEAP, HOOKS, DMA_VIRT):
            uc.mem_map(base, 0x10000)
        uc.mem_write(HOOKS, b"\x70\x47" * 0x800)  # bx lr
        self.ctl, self.ctl1 = Controller(self), Controller(self)
        at = {1: self.ctl1, 2: self.ctl}
        uc.mmio_map(0xFD223000, 0x1000, lambda uc, off, size, _: at[off >> 9].read(off & 0x1FF, size), None,
                    lambda uc, off, size, v, _: at[off >> 9].write(off & 0x1FF, size, v), None)
        other = {}
        for page in (0xFD007000, 0xFD207000):  # pads and clocks, for the driver's setup
            uc.mmio_map(page, 0x1000, lambda uc, off, size, at: other.get(at + off, 0), page,
                        lambda uc, off, size, v, at: other.__setitem__(at + off, v), page)
        self.hooks = {}
        uc.hook_add(UC_HOOK_CODE, self.code)
        uc.hook_add(UC_HOOK_MEM_INVALID, self.invalid)
        self.ti = STACK + 0x8000  # struct thread_info: preempt_count +4, task +0xc
        self.preempt(0)
        self.irqs_off(False)
        w32 = self.w32
        # Parts of the kernel a transfer or the driver's setup calls and that need no real one.
        self.hook("CamOsMutexInit", lambda *r: 0)
        self.hook("CamOsMutexLock", lambda *r: 0)
        self.hook("CamOsMutexUnlock", lambda *r: 0)
        self.hook("CamOsPrintf", lambda *r: self.log.append("stock: " + self.cstr(r[0])) or 0)
        self.hook("printk", lambda *r: self.log.append(self.printk(r)) or 0)
        self.hook("i2c_set_srcclk", lambda *r: 1)
        self.hook("i2c_remove_srcclk", lambda *r: 1)
        self.hook("HAL_HWI2C_ExtraDelay", lambda *r: self.advance(1))
        self.hook("usleep_range", self.usleep)
        self.hook("ktime_get", self.ktime_get)
        self.hook("i2c_get_adapter", lambda n, *r: self.get_adapter(n))
        self.hook("i2c_put_adapter", lambda *r: self.ref("adapter", -1))
        self.hook("platform_get_resource", lambda *r: self.resource)
        self.hook("ioremap", lambda at, *r: self.ref("map", 1) or at - 0x22000000)
        self.hook("iounmap", lambda *r: self.ref("map", -1))
        self.hook("kmemdup", lambda src, n, *r: self.kmemdup(src, n))
        self.hook("kfree", lambda *r: self.ref("mem", -1))
        ops = self.sym["arm_dma_ops"]
        self.hooks[self.r32(ops) & ~1] = self.dma_alloc
        self.hooks[self.r32(ops + 4) & ~1] = self.dma_free
        self.hook("rt_mutex_lock", lambda at, *r: self.lock(at, 1))
        self.hook("rt_mutex_trylock", lambda at, *r: self.lock(at, 1) or 1)
        self.hook("rt_mutex_unlock", lambda at, *r: self.lock(at, -1))
        udelay = HOOKS + 0x100
        self.hooks[udelay] = lambda n, *r: self.advance(max(1, n * 100 >> 30))
        for i in range(3):
            w32(self.sym["arm_delay_ops"] + 4 * i, udelay | 1)
        # chip_funcs->phys_to_MIU, set by the machine's init code
        w32(self.sym["chip_funcs"] + 0x24, self.sym["mstar_phys_to_MIU"] | 1)
        self.uc.mem_write(self.sym["hrtimer_resolution"], struct.pack("<I", 1))
        # struct i2c_adapter of bus 2, as mstar_i2c_probe and i2c_register_adapter fill it
        self.resource = self.alloc(32)
        w32(self.resource, 0x1F223400)
        self.pdev, self.adap = self.alloc(0x200), self.alloc(0x280)
        w32(self.adap + 0x8, self.sym["sg_ms_i2c_algorithm"])
        w32(self.adap + 0x10, self.sym["i2c_adapter_lock_ops"])
        w32(self.adap + 0x74, 100)
        w32(self.adap + 0x80, self.pdev + 0x10)
        w32(self.adap + 0x190, 2)
        self.adap1 = self.alloc(0x280)
        self.uc.mem_write(self.adap1, bytes(self.uc.mem_read(self.adap, 0x280)))
        w32(self.adap1 + 0x190, 1)
        self.sg = self.alloc(64)
        self.bufs = [self.alloc(256), self.alloc(256), self.alloc(256)]
        # The stock driver's own setup of buses 1 and 2 with the device tree's values: group,
        # padmux, speed (5 when not there), DMA on.
        for group, padmux, speed in (1, 1, 5), (2, 4, 2):
            r = self.call(self.sym["MDrv_HW_IIC_Init"], REG - 0x400 + 0x200 * group, 0xFD207800, group, 0xFD207000,
                          stack=(padmux, speed, 1))
            assert r & 0xFF == 1, f"the stock driver did not set up bus {group}"
        self.refs["dma"] = 0
        self.load(ko)

    # memory and calls
    def w32(self, at, v):
        self.uc.mem_write(at, struct.pack("<I", v & 0xFFFFFFFF))

    def r32(self, at):
        return struct.unpack("<I", self.uc.mem_read(at, 4))[0]

    def cstr(self, at):
        return bytes(self.uc.mem_read(at, 200)).split(b"\0")[0].decode("latin1")

    def alloc(self, n):
        at, self.heap = self.heap, self.heap + (n + 63 & ~63)
        return at

    def ref(self, what, d):
        self.refs[what] += d
        return 0

    def lock(self, at, d):
        assert at in (self.adap + 0x14, self.adap1 + 0x14), hex(at)
        assert self.refs["lock"] in ((0,) if d > 0 else (1,)), "bus lock taken twice"
        return self.ref("lock", d)

    def advance(self, us):
        self.now += us
        return 0

    def usleep(self, lo, hi, *r):
        assert self.refs["lock"] == 1 and self.r32(self.ti + 4) == 0, "slept where it must not"
        assert lo <= hi
        self.slept.append((lo, hi))
        return self.advance(lo + 5)

    def ktime_get(self, to, *r):
        """ktime_t is a union in 4.9: the caller passes the address for it."""
        self.uc.mem_write(to, struct.pack("<Q", self.now * 1000))
        return to

    def get_adapter(self, n):
        self.ref("adapter", 1)
        return self.adap if n == 2 else 0

    def kmemdup(self, src, n):
        at = self.alloc(n)
        self.uc.mem_write(at, bytes(self.uc.mem_read(src, n)))
        self.ref("mem", 1)
        return at

    def dma_alloc(self, dev, size, handle, gfp):
        self.ref("dma", 1)
        self.dma = getattr(self, "dma", -0x1000) + 0x1000
        assert dev == 0 and size <= 0x1000 and self.dma < 0x10000
        self.w32(handle, DMA_PHYS + self.dma)
        return DMA_VIRT + self.dma

    def dma_free(self, dev, size, virt, phys):
        assert dev == 0 and size == 0x1000 and virt == DMA_VIRT + self.dma and phys == DMA_PHYS + self.dma
        return self.ref("dma", -1)

    def printk(self, r):
        text = self.cstr(r[0])
        if text[:1] == "\x01":
            text = text[2:]
        args = list(r[1:4]) + [self.r32(self.reg("SP"))]
        out = []
        for part in text.split("%")[1:]:
            conv = part.lstrip("0123456789")[:1]
            v = args[len(out)]
            out.append(self.cstr(v) if conv == "s" else v - (1 << 32) if conv == "d" and v >> 31 else v)
        return (text % tuple(out)).strip()

    def preempt(self, n):
        self.w32(self.ti + 4, n)

    def irqs_off(self, off):
        self.uc.reg_write(self.a.UC_ARM_REG_CPSR, 0x33 | 0x80 * off)  # supervisor, Thumb

    def reg(self, name):
        return self.uc.reg_read(getattr(self.a, f"UC_ARM_REG_{name}"))

    def hook(self, name, f):
        self.hooks[self.sym[name] & ~1] = f

    def code(self, uc, at, size, _):
        f = self.hooks.get(at)
        if f:
            r = f(*(self.reg(f"R{i}") for i in range(4)))
            uc.reg_write(self.a.UC_ARM_REG_R0, r & 0xFFFFFFFF)
            uc.reg_write(self.a.UC_ARM_REG_R1, r >> 32 & 0xFFFFFFFF)
            uc.reg_write(self.a.UC_ARM_REG_PC, self.reg("LR") | 1)

    def invalid(self, uc, access, at, size, v, _):
        print(f"bad access at {at:#x}, pc {self.reg('PC'):#x}, lr {self.reg('LR'):#x}")
        return False

    def call(self, f, *args, stack=()):
        uc, a = self.uc, self.a
        sp = self.ti + 0x1F00
        for i, v in enumerate(stack):
            self.w32(sp + 4 * i, v)
        uc.reg_write(a.UC_ARM_REG_SP, sp)
        uc.reg_write(a.UC_ARM_REG_LR, STOP | 1)
        for i in range(4):
            uc.reg_write(getattr(a, f"UC_ARM_REG_R{i}"), args[i] if i < len(args) else 0xDEAD0000 + i)
        saved = [0x44440000 + i for i in range(4, 12)]
        for i, v in zip(range(4, 12), saved):
            uc.reg_write(getattr(a, f"UC_ARM_REG_R{i}"), v)
        uc.emu_start(f | 1, STOP, count=50_000_000)
        assert self.reg("PC") == STOP, hex(self.reg("PC"))
        assert self.reg("SP") == sp and [self.reg(f"R{i}") for i in range(4, 12)] == saved, "registers not kept"
        r = self.reg("R0")
        return r - (1 << 32) if r >> 31 else r

    # the module loader
    def load(self, ko):
        self.ko, at, self.base = ko, MOD, {}
        for i, s in enumerate(ko.sec):
            if s[2] & 2 and s[5]:
                align = max(s[8], 4)
                at = at + align - 1 & ~(align - 1)
                self.base[i] = at
                at += s[5]
        self.fresh()

    def fresh(self):
        """The module's sections as after insmod, before its init runs."""
        ko, uc = self.ko, self.uc
        for i, base in self.base.items():
            s = ko.sec[i]
            uc.mem_write(base, ko.b[s[4]:s[4] + s[5]] if s[1] != 8 else bytes(s[5]))
        for i, base in self.base.items():
            for off, kind, (name, value, info, shndx) in ko.relocs(i):
                p = base + off
                if shndx == 0:
                    s = self.exports[name]
                else:
                    s = self.base.get(shndx, 0) + value
                if kind == 2:  # ABS32
                    self.w32(p, self.r32(p) + s)
                elif kind in (10, 30):  # THM_CALL, THM_JUMP24
                    hi, lo = struct.unpack("<2H", uc.mem_read(p, 4))
                    sign, j1, j2 = hi >> 10 & 1, lo >> 13 & 1, lo >> 11 & 1
                    add = sign << 24 | (j1 ^ sign ^ 1) << 23 | (j2 ^ sign ^ 1) << 22 | (hi & 0x3FF) << 12 | (lo & 0x7FF) << 1
                    v = (add - (sign << 25)) + (s & ~1) - p
                    assert -(1 << 24) <= v < 1 << 24 and (s & 1 or shndx), name
                    sign = v >> 24 & 1
                    j1, j2 = v >> 23 & 1 ^ sign ^ 1, v >> 22 & 1 ^ sign ^ 1
                    hi = hi & 0xF800 | sign << 10 | v >> 12 & 0x3FF
                    lo = lo & 0xD000 | j1 << 13 | j2 << 11 | v >> 1 & 0x7FF
                    uc.mem_write(p, struct.pack("<2H", hi, lo))
                elif kind not in (0, 42):  # NONE, PREL31 (unwind tables)
                    sys.exit(f"relocation type {kind} not handled")

    def at(self, name):
        _, value, _, shndx = next(s for s in self.ko.syms if s[0] == name)
        return self.base[shndx] + value

    def insmod(self):
        self.fresh()
        return self.call(self.at("init_module"))

    def rmmod(self):
        return self.call(self.at("cleanup_module"))

    def counters(self):
        return {n: self.r32(self.at(n)) for n in ("transfers", "passed", "fallbacks", "polls")}

    def algo(self):
        return self.r32(self.adap + 8)

    def transfer(self, msgs, mode=None, adap=None):
        """msgs: (addr, flags, len, bytes). Returns the result, the read data and the trace."""
        c = self.ctl1 if adap == self.adap1 else self.ctl
        c.mode, c.trace, c.starts, c.done_at, self.log, self.slept = mode, [], [], NEVER, [], []
        for i, (addr, flags, n, data) in enumerate(msgs):
            self.uc.mem_write(self.bufs[i], (data or b"").ljust(256, b"\xEE"))
            self.uc.mem_write(self.sg + 12 * i, struct.pack("<3HxxI", addr, flags, n, self.bufs[i] if data != b"" else 0))
        r = self.call(self.sym["i2c_transfer"], adap or self.adap, self.sg, len(msgs))
        c.mode = None
        assert self.refs["lock"] == 0
        out = [bytes(self.uc.mem_read(self.bufs[i], 40)) for i in range(len(msgs))]
        return r, out, list(c.trace), list(c.starts)


def without_polls(trace):
    """The trace with repeated reads of the done bit as one, and the buffer's address blanked."""
    out = []
    for t in trace:
        if t[0] == "w" and t[1] in (0x42, 0x44):
            t = (*t[:3], "buffer")
        if out and t[0] == "r" and t[1] == 0x48 and out[-1] == t:
            continue
        out.append(t)
    return out


def show(trace):
    return "\n     " + "\n     ".join(f"{k} {r:#04x}/{n} {'' if v is None else v}" for k, r, n, v in trace)


def read_msgs(reg, n):
    return [(0x4C, 0, 1, bytes([reg])), (0x4C, 1, n, None)]


def check_emulated(ko, image, symbols):
    m = Machine(image, symbols, ko)
    stock_algo = m.algo()
    missing = sorted(ko.undefined() - set(m.exports))
    check("every import is exported by the stock kernel", not missing, missing)
    check("ms_i2c_xfer's export is the stock algorithm's first word",
          m.r32(stock_algo) == m.exports["ms_i2c_xfer"] and m.exports["ms_i2c_xfer"] & 1)
    good = [read_msgs(r, n) for r, n in ((0x0D, 6), (0x3B, 1), (0x07, 2), (0x00, 31), (0x10, 32))]
    other = {
        "0x30, write 1 read 1": [(0x30, 0, 1, b"\x1a"), (0x30, 1, 1, None)],
        "0x30, write 2": [(0x30, 0, 2, b"\x1a\x03")],
        "0x27, write 1 read 6": [(0x27, 0, 1, b"\x02"), (0x27, 1, 6, None)],
        "0x4c, read 33": read_msgs(0x0D, 33),
        "0x4c, write 2 read 6": [(0x4C, 0, 2, b"\x0d\x00"), (0x4C, 1, 6, None)],
        "0x4c, write 2": [(0x4C, 0, 2, b"\x07\x01")],
        "0x4c, write 1": [(0x4C, 0, 1, b"\x0d")],
        "0x4c, read 6": [(0x4C, 1, 6, None)],
        "0x4c, two writes": [(0x4C, 0, 1, b"\x0d"), (0x4C, 0, 1, b"\x0e")],
        "0x4c then 0x30": [(0x4C, 0, 1, b"\x0d"), (0x30, 1, 6, None)],
        "0x4c, three messages": [*read_msgs(0x0D, 6), (0x4C, 1, 1, None)],
        "0x4c, a flag the stock driver knows": [(0x4C, 2, 1, b"\x0d"), (0x4C, 1, 6, None)],
        "0x4c, 10-bit flag": [(0x4C, 0x10, 1, b"\x0d"), (0x4C, 0x11, 6, None)],
        "0x4c, read 0": read_msgs(0x0D, 0),
        "0x4c, no write buffer": [(0x4C, 0, 1, b""), (0x4C, 1, 6, None)],
    }
    m.transfer(good[0])  # the first one finds the registers as the setup left them
    before = [m.transfer(x) for x in good]
    before_other = {k: m.transfer(x) for k, x in other.items()}
    m.transfer(good[0], adap=m.adap1)
    before_bus1 = m.transfer(good[0], adap=m.adap1)
    failing = ("nack-write", "nack-read", "hang-write", "hang-read")
    # Twice: the second one finds the registers as a failure leaves them, as after the module's.
    before_bad = {k: [m.transfer(good[0], k), m.transfer(good[0], k)][1] for k in failing}
    check("the model answers the stock driver", before[0][0] == 2 and before[0][1][1][:6] == m.ctl.memory[13:19], before[0][:2])
    check("the stock driver fails on a model that fails", all(v[0] < 0 for v in before_bad.values()))

    r = m.insmod()
    new = m.algo()
    check("insmod", r == 0 and new != stock_algo, (r, m.log))
    check("the copy has the stock functionality and no smbus_xfer",
          (m.r32(new + 4), m.r32(new + 8)) == (m.r32(stock_algo + 4), m.r32(stock_algo + 8)))
    for x, b in zip(good, before):
        a = m.transfer(x)
        what = f"0x{x[0][3][0]:02x}, read {x[1][2]}"
        check(f"{what}: result and data", a[:2] == b[:2], (a[:2], b[:2]))
        same = without_polls(a[2]) == without_polls(b[2])
        check(f"{what}: the same register accesses in the same order", same,
              show(without_polls(a[2])) + "\n     stock:" + show(without_polls(b[2])))
        polls = sum(1 for t in a[2] if t[:2] == ("r", 0x48))
        check(f"{what}: two sleeps and no poll loop", len(m.slept) == 2 and polls <= 12, (m.slept, polls))
    check("counters", m.counters() == {"transfers": 5, "passed": 0, "fallbacks": 0, "polls": 0}, m.counters())
    for k, x in other.items():
        a = m.transfer(x)
        b = before_other[k]
        check(f"{k}: the stock function, untouched", a == b and not m.slept, (a[0], b[0], m.slept))
    m.preempt(1)
    a = m.transfer(good[0])
    m.preempt(0)
    check("in atomic context: the stock function, no sleep", a[:2] == before[0][:2] and not m.slept)
    m.irqs_off(True)
    a = m.transfer(good[0])
    m.irqs_off(False)
    check("with interrupts off: the stock function, no sleep", a[:2] == before[0][:2] and not m.slept)
    a = m.transfer(good[0], adap=m.adap1)
    check("bus 1 does not come here", a == before_bus1 and not m.slept)
    check("counters", m.counters() == {"transfers": 5, "passed": len(other) + 2, "fallbacks": 0, "polls": 0}, m.counters())
    a = m.transfer(good[0], "slow")
    check("a slower bus: more waits, no fallback", a[:2] == before[0][:2] and m.counters()["polls"] > 0 and m.counters()["fallbacks"] == 0, m.counters())

    # One failure of each kind, then a fifth.
    for i, mode in enumerate(failing + ("busy",), 1):
        t0 = m.now
        a = m.transfer(good[0], mode)
        if mode == "busy":
            check("busy after the stop: done again by the stock function", a[0] == 2 or a[0] < 0, a[0])
        else:
            check(f"{mode}: the stock function's result", a[0] == before_bad[mode][0], (a[0], before_bad[mode][0]))
            tail = before_bad[mode][2]
            mine, theirs = a[2][:-len(tail)], a[2][-len(tail):]
            reset = [(r, v) for k, r, _, v in mine if k == "w"][-7:]
            check(f"{mode}: controller and DMA reset, then the whole stock transfer", theirs == tail and
                  reset == [(0, 0x6B), (0, 0x6A), (0x40, 2), (0x40, 0), (0x40, 8), (0x40, 0), (0x48, 1)],
                  (reset, show(theirs[:30]), show(tail[:30])))
        said = [s for s in m.log if "transfer failed" in s]
        check(f"{mode}: counted and said once", m.counters()["fallbacks"] == i and len(said) == 1, (m.counters(), m.log))
        if mode.startswith("hang"):
            check(f"{mode}: gave up after 20 ms", 20000 <= sum(a for a, _ in m.slept) + 5 * len(m.slept) <= 21500, m.now - t0)
        check(f"{mode}: the bus {'is the stock driver’s again' if i == 5 else 'stays ours'}", m.algo() == (stock_algo if i == 5 else new))
    a = m.transfer(good[0])
    check("after five failures: the stock function", a == before[0] and not m.slept)
    m.rmmod()
    check("rmmod after that", m.algo() == stock_algo and m.refs == {**dict.fromkeys(m.refs, 0), "mem": 1}, m.refs)

    check("insmod again", m.insmod() == 0 and m.algo() not in (stock_algo, new))
    new = m.algo()
    m.transfer(good[0])
    m.rmmod()
    check("rmmod: the stock algorithm is back, everything given back but the copy",
          m.algo() == stock_algo and m.refs == {**dict.fromkeys(m.refs, 0), "mem": 2}, m.refs)
    check("rmmod: the copy left behind has only stock functions",
          [m.r32(new + i) for i in (0, 4, 8)] == [m.r32(stock_algo + i) for i in (0, 4, 8)])
    check("after rmmod: the stock function", m.transfer(good[0]) == before[0])

    # What must keep it from loading.
    def refuses(what, set_up, undo):
        keep, m.log = dict(m.refs), []
        set_up()
        algo = m.algo()
        r = m.insmod()
        check(f"refuses: {what}", r < 0 and m.algo() == algo and m.refs == keep and "not loaded" in "".join(m.log),
              (r, m.refs, keep, m.log))
        undo()

    foreign = m.alloc(16)
    m.uc.mem_write(foreign, struct.pack("<3I", m.sym["i2c_smbus_xfer"] | 1, 0, 0))
    refuses("another driver's bus", lambda: m.w32(m.adap + 8, foreign), lambda: m.w32(m.adap + 8, stock_algo))
    refuses("another address", lambda: m.w32(m.resource, 0x1F223200), lambda: m.w32(m.resource, 0x1F223400))
    refuses("no high-resolution timers", lambda: m.w32(m.sym["hrtimer_resolution"], 10000000),
            lambda: m.w32(m.sym["hrtimer_resolution"], 1))
    w = m.ctl.word
    refuses("DMA switched off", lambda: w.__setitem__(0x20, w[0x20] & ~1), lambda: w.__setitem__(0x20, w[0x20] | 1))
    refuses("controller interrupts on", lambda: w.__setitem__(0x46, w[0x46] | 0x80), lambda: w.__setitem__(0x46, w[0x46] & ~0x80))
    check("loads again after all that", m.insmod() == 0 and m.transfer(good[0])[:2] == before[0][:2])


def main():
    p = argparse.ArgumentParser()
    p.add_argument("ko")
    p.add_argument("--stock-module")
    p.add_argument("--kernel")
    p.add_argument("--symbols")
    args = p.parse_args()
    ko = Elf(args.ko)
    check_static(ko, args.stock_module)
    if args.kernel:
        check_emulated(ko, args.kernel, args.symbols)
    print(f"{results['ok']} ok, {results['FAIL']} failed")
    sys.exit(results["FAIL"] != 0)


if __name__ == "__main__":
    main()
