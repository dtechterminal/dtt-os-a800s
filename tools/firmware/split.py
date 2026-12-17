import sys, re, os, hashlib
src, outdir = sys.argv[1], sys.argv[2]
data = open(src, 'rb').read()
hdr = data[:0x4000].split(b'%')[0].decode('latin1')
os.makedirs(outdir, exist_ok=True)
part = None; idx = {}
print(hdr.splitlines()[0])
for line in hdr.splitlines():
    m = re.match(r'# File Partition: (\S+)', line)
    if m: part = m.group(1); continue
    m = re.match(r'fatload mmc 0 (0x[0-9a-f]+) \$\(SdUpgradeImage\) (0x[0-9a-f]+) (0x[0-9a-f]+)', line, re.I)
    if m and part:
        size, off = int(m.group(2),16), int(m.group(3),16)
        n = idx.get(part, 0); idx[part] = n+1
        name = part + ('' if n == 0 else f'.{n}')
        blob = data[off:off+size]
        open(os.path.join(outdir, name), 'wb').write(blob)
        print(f'{name:22s} off=0x{off:08x} size=0x{size:08x} md5={hashlib.md5(blob).hexdigest()}')
