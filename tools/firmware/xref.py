import sys
from elftools.elf.elffile import ELFFile
from capstone import *
p=sys.argv[1]; needles=sys.argv[2:]
data=open(p,'rb').read(); elf=ELFFile(open(p,'rb'))
text=elf.get_section_by_name('.text')
def off2va(o):
    for seg in elf.iter_segments():
        if seg['p_type']=='PT_LOAD' and seg['p_offset']<=o<seg['p_offset']+seg['p_filesz']: return seg['p_vaddr']+o-seg['p_offset']
def va2off(v):
    for seg in elf.iter_segments():
        if seg['p_type']=='PT_LOAD' and seg['p_vaddr']<=v<seg['p_vaddr']+seg['p_filesz']: return seg['p_offset']+v-seg['p_vaddr']
targets={}
for n in needles:
    i=data.find(n.encode()+b'\0')
    while i>=0:
        # back to string start
        s=i
        while s>0 and data[s-1]!=0: s-=1
        targets[off2va(s)]=data[s:i+len(n)].decode(errors='replace'); i=data.find(n.encode()+b'\0',i+1)
print({hex(k):v for k,v in targets.items()})
md=Cs(CS_ARCH_ARM,CS_MODE_THUMB)
base=text['sh_addr']; code=data[text['sh_offset']:text['sh_offset']+text['sh_size']]
# linear sweep in 2-byte steps tolerant: use disasm_lite with skipdata
md.skipdata=True
ldr={}
for (addr,size,mn,ops) in md.disasm_lite(code,base):
    if mn.startswith('ldr') and '[pc' in ops and '#' in ops:
        imm=int(ops.split('#')[1].rstrip(']!'),16)
        if imm<0: continue
        la=((addr+4)&~3)+imm; lo=va2off(la)
        if lo is None: continue
        ldr[ops.split(',')[0]]=(addr,int.from_bytes(data[lo:lo+4],'little'))
    elif mn=='add' and ops.endswith(', pc'):
        r=ops.split(',')[0]
        if r in ldr and addr-ldr[r][0]<40:
            t=(ldr[r][1]+addr+4)&0xffffffff
            if t in targets: print(f'xref {addr:#x} -> {targets[t]}')
