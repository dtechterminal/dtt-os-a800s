import sys,bisect
from elftools.elf.elffile import ELFFile
from capstone import *
def load(p):
    data=open(p,'rb').read(); elf=ELFFile(open(p,'rb'))
    plt=elf.get_section_by_name('.plt'); r=elf.get_section_by_name('.rel.plt'); ds=elf.get_section(r['sh_link'])
    got={x['r_offset']:ds.get_symbol(x['r_info_sym']).name for x in r.iter_relocations()}
    md=Cs(CS_ARCH_ARM,CS_MODE_ARM); pltmap={}
    def rimm(s):
        parts=[int(x.strip().lstrip('#'),0) for x in s.split(',')[2:]]
        v=parts[0]; rot=parts[1] if len(parts)>1 else 0
        return ((v>>rot)|(v<<(32-rot)))&0xffffffff if rot else v
    so=plt['sh_offset']; sa=plt['sh_addr']
    for off in range(0,plt['sh_size']-8,4):
        ins=list(md.disasm(data[so+off:so+off+12],sa+off))
        if len(ins)==3 and ins[0].op_str.startswith('ip, pc') and ins[2].mnemonic=='ldr':
            try: g=ins[0].address+8+rimm(ins[0].op_str)+rimm(ins[1].op_str)+int(ins[2].op_str.split('#')[1].rstrip(']!'),16)
            except Exception: continue
            if g in got: pltmap[sa+off]=got[g]
    syms={}
    for sec in elf.iter_sections():
        if sec.header.sh_type in('SHT_SYMTAB','SHT_DYNSYM'):
            for s in sec.iter_symbols():
                if s['st_value'] and s['st_info']['type']=='STT_FUNC': syms[s['st_value']&~1]=s.name
    return data,elf,pltmap,syms
if __name__=='__main__':
    p=sys.argv[1]; want=set(sys.argv[2:]); data,elf,pltmap,syms=load(p)
    T={k:v for k,v in pltmap.items() if v in want}|{k:v for k,v in syms.items() if v in want}
    print(len(pltmap),{hex(k):v for k,v in T.items()})
    fl=sorted(syms); text=elf.get_section_by_name('.text')
    mt=Cs(CS_ARCH_ARM,CS_MODE_THUMB); mt.skipdata=True
    for (a,s,mn,ops) in mt.disasm_lite(data[text['sh_offset']:text['sh_offset']+text['sh_size']],text['sh_addr']):
        if mn in('bl','blx') and ops.startswith('#') and int(ops[1:],16) in T:
            f=fl[bisect.bisect_right(fl,a)-1]; print(f'{a:#x} in {syms[f]}@{f:#x} -> {T[int(ops[1:],16)]}')
