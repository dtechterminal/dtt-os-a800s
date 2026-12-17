import sys
from elftools.elf.elffile import ELFFile
from capstone import *
p=sys.argv[1]; a=int(sys.argv[2],16); n=int(sys.argv[3]); back=int(sys.argv[4]) if len(sys.argv)>4 else 0
data=open(p,'rb').read(); elf=ELFFile(open(p,'rb'))
def va2off(v):
    for seg in elf.iter_segments():
        if seg['p_type']=='PT_LOAD' and seg['p_vaddr']<=v<seg['p_vaddr']+seg['p_filesz']: return seg['p_offset']+v-seg['p_vaddr']
def cstr(v):
    o=va2off(v)
    if o is None: return None
    e=data.find(b'\0',o); t=data[o:e]
    return t.decode() if 2<len(t)<90 and all(32<=c<127 or c in(9,10) for c in t) else None
syms={}
for sec in elf.iter_sections():
    if sec.header.sh_type in('SHT_SYMTAB','SHT_DYNSYM'):
        for s in sec.iter_symbols():
            if s['st_value']: syms[s['st_value']&~1]=s.name
rel={}
for sec in elf.iter_sections():
    if sec.header.sh_type=='SHT_REL':
        st=elf.get_section(sec['sh_link'])
        for r in sec.iter_relocations():
            if r['r_info_sym']: rel[r['r_offset']]=st.get_symbol(r['r_info_sym']).name
md=Cs(CS_ARCH_ARM,CS_MODE_THUMB); start=a-back; o=va2off(start)
lit={}
for i in md.disasm(data[o:o+n*4], start):
    if i.address in syms: print(f'<{syms[i.address]}>')
    c=''
    if i.mnemonic.startswith('ldr') and '[pc' in i.op_str and '#' in i.op_str:
        imm=int(i.op_str.split('#')[1].rstrip(']!'),16); la=((i.address+4)&~3)+imm; lo=va2off(la)
        if lo is not None:
            v=int.from_bytes(data[lo:lo+4],'little'); lit[i.op_str.split(',')[0]]=v; c=f' ; ={v:#x}'
    if i.mnemonic=='add' and i.op_str.endswith(', pc'):
        r=i.op_str.split(',')[0]
        if r in lit:
            t=(lit[r]+i.address+4)&0xffffffff; s=cstr(t); c=f' ; -> {t:#x} {s!r}' if s else f' ; -> {t:#x}'
    if i.mnemonic in('bl','blx','b.w') and '#' in i.op_str:
        t=int(i.op_str.split('#')[1],16); c=' ; '+syms.get(t,'')
    print(f'{i.address:08x} {i.mnemonic:8s} {i.op_str}{c}')
