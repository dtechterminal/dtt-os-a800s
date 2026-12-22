#!/usr/bin/env python3
"""check.py dtt_flash_cpu.ko: what the stock kernel's module loader compares, and that the
module's imports are ones the stock kernel exports (README.md "Checks")."""
import os
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
VERMAGIC = "4.9.84 SMP preempt mod_unload ARMv7 thumb2 p2v8 "
SIZE_AND_INIT = (0x200, 0xE8)  # struct module, as in the camera's own modules


class Elf:
    def __init__(self, path):
        b = self.b = open(path, "rb").read()
        assert b[:6] == b"\x7fELF\x01\x01", f"{path}: not a 32-bit little-endian ELF file"
        shoff, = struct.unpack_from("<I", b, 32)
        size, n, strndx = struct.unpack_from("<3H", b, 46)
        self.sec = [struct.unpack_from("<10I", b, shoff + i * size) for i in range(n)]
        self.names = [self.cstr(self.sec[strndx][4] + s[0]) for s in self.sec]
        symtab = next(s for s in self.sec if s[1] == 2)
        strs = self.sec[symtab[6]][4]
        self.sym = []
        for i in range(symtab[5] // 16):
            name, _, _, _, _, sh = struct.unpack_from("<3I2BH", b, symtab[4] + i * 16)
            self.sym.append((self.cstr(strs + name), sh))

    def cstr(self, o):
        return self.b[o:self.b.index(b"\0", o)].decode()

    def modinfo(self):
        s = self.sec[self.names.index(".modinfo")]
        fields = self.b[s[4]:s[4] + s[5]].decode().split("\0")
        return dict(f.split("=", 1) for f in fields if "=" in f)

    def this_module(self):
        i = self.names.index(".gnu.linkonce.this_module")
        at = {}
        for s in self.sec:
            if s[1] == 9 and s[7] == i:
                for k in range(s[5] // 8):
                    off, info = struct.unpack_from("<2I", self.b, s[4] + k * 8)
                    at[self.sym[info >> 8][0]] = off
        return self.sec[i][5], at


ko = Elf(sys.argv[1])
exports = {line.split("\t")[1] for line in open(os.path.join(HERE, "stock.symvers"))}
imports = {n for n, sh in ko.sym if sh == 0 and n}
size, at = ko.this_module()
info = ko.modinfo()
bad = False
for what, ok, detail in (
    ("vermagic as in the camera's modules", info["vermagic"] == VERMAGIC, info["vermagic"]),
    ("struct module as in the camera's modules", (size, at.get("init_module")) == SIZE_AND_INIT, (size, at)),
    ("cannot be unloaded", "cleanup_module" not in at, at),
    ("licence GPL", info["license"] == "GPL", info["license"]),
    ("every import exported by the stock kernel", imports <= exports, imports - exports),
    ("no symbol versions", "__versions" not in ko.names, ""),
):
    print("ok  " if ok else "FAIL", what, "" if ok else detail)
    bad |= not ok
sys.exit(bad)
