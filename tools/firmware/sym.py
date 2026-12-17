import sys
from elftools.elf.elffile import ELFFile
elf=ELFFile(open(sys.argv[1],'rb'))
syms=[]
for sec in elf.iter_sections():
    if sec.header.sh_type in ('SHT_SYMTAB','SHT_DYNSYM'):
        for s in sec.iter_symbols():
            if s['st_info']['type']=='STT_FUNC' and s['st_value']: syms.append((s['st_value']&~1, s['st_size'], s.name))
syms.sort()
for a in sys.argv[2:]:
    a=int(a,16); best=[s for s in syms if s[0]<=a<s[0]+max(s[1],1)]
    print(hex(a), best[-1][2] if best else '?')
