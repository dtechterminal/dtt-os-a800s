"""check.py dtt_vstage.ko: what the stock kernel's loader compares,"""
import os, struct, sys
HERE = os.path.dirname(os.path.abspath(__file__))
VERMAGIC = "4.9.84 SMP preempt mod_unload ARMv7 thumb2 p2v8 "
THIS = (0x200, 0xE8, 0x1CC)
class Elf:
    def __init__(self, path):
        b = self.b = open(path, "rb").read()
        assert b[:6] == b"\x7fELF\x01\x01"
        off, = struct.unpack_from("<I", b, 32); size, n, sx = struct.unpack_from("<3H", b, 46)
        self.sec = [struct.unpack_from("<10I", b, off + i * size) for i in range(n)]
        self.names = [self.s(self.sec[sx][4] + s[0]) for s in self.sec]
        t = next(s for s in self.sec if s[1] == 2); st = self.sec[t[6]][4]
        self.sym = []
        for i in range(t[5] // 16):
            a, v, z, inf, _, sh = struct.unpack_from("<3I2BH", b, t[4] + i * 16)
            self.sym.append((self.s(st + a), sh))
    def s(self, o): return self.b[o:self.b.index(b"\0", o)].decode()
    def info(self):
        s = self.sec[self.names.index(".modinfo")]
        return dict(e.split("=", 1) for e in self.b[s[4]:s[4] + s[5]].decode().split("\0") if "=" in e)
    def this(self):
        i = self.names.index(".gnu.linkonce.this_module"); at = {}
        for s in self.sec:
            if s[1] == 9 and s[7] == i:
                for k in range(s[5] // 8):
                    o, inf = struct.unpack_from("<2I", self.b, s[4] + k * 8); at[self.sym[inf >> 8][0]] = o
        return self.sec[i][5], at.get("init_module"), at.get("cleanup_module")
ko = Elf(sys.argv[1])
exports = {l.split("\t")[1] for l in open(HERE + "/stock.symvers")}
missing = {n for n, sh in ko.sym if sh == 0 and n} - exports
bad = 0
for what, ok, d in (("vermagic as in the camera's fat.ko", ko.info()["vermagic"] == VERMAGIC, ko.info()["vermagic"]),
                    ("struct module as in the camera's fat.ko", ko.this() == THIS, ko.this()),
                    ("licence GPL", ko.info()["license"] == "GPL", ""),
                    ("every import exported by the stock kernel", not missing, missing),
                    ("no symbol versions", "__versions" not in ko.names, "")):
    print("ok  " if ok else "FAIL", what, "" if ok else d); bad |= not ok
print("imports:", " ".join(sorted(n for n, sh in ko.sym if sh == 0 and n)))
sys.exit(bad)
