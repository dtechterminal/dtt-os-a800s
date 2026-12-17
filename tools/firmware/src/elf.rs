//! The ELF facts the tools need, read once into plain structs (32- and 64-bit, either endian).

use object::read::elf::{FileHeader, ProgramHeader, Rel, SectionHeader, Sym, SymbolTable};
use object::{Endianness, FileKind, SectionIndex, elf};

pub struct Section {
    pub name: String,
    pub offset: u64,
    pub addr: u64,
    pub size: u64,
    pub link: u32,
}

pub struct Segment {
    pub p_type: u32,
    pub vaddr: u64,
    pub offset: u64,
    pub filesz: u64,
}

pub struct Symbol {
    pub name: String,
    pub value: u64,
    pub size: u64,
    pub kind: u8,
}

pub struct Elf {
    pub data: Vec<u8>,
    pub sections: Vec<Section>,
    pub segments: Vec<Segment>,
    /// Per section index: the symbols of a SHT_SYMTAB or SHT_DYNSYM section, null symbol included.
    pub symtabs: Vec<Option<Vec<Symbol>>>,
    /// Per section index: (r_offset, symbol index) of a SHT_REL section.
    pub rels: Vec<Option<Vec<(u64, u32)>>>,
}

/// pyelftools decodes names as latin-1.
fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

type Parsed = (
    Vec<Section>,
    Vec<Segment>,
    Vec<Option<Vec<Symbol>>>,
    Vec<Option<Vec<(u64, u32)>>>,
);

fn parse<H: FileHeader<Endian = Endianness>>(data: &[u8]) -> object::Result<Parsed> {
    let h = H::parse(data)?;
    let e = h.endian()?;
    let table = h.sections(e, data)?;
    let mut sections = Vec::new();
    let mut symtabs = Vec::new();
    let mut rels = Vec::new();
    for (i, s) in table.iter().enumerate() {
        let sh_type = s.sh_type(e).0;
        sections.push(Section {
            name: latin1(table.section_name(e, s).unwrap_or_default()),
            offset: s.sh_offset(e).into(),
            addr: s.sh_addr(e).into(),
            size: s.sh_size(e).into(),
            link: s.sh_link(e),
        });
        symtabs.push(
            if sh_type == elf::SHT_SYMTAB.0 || sh_type == elf::SHT_DYNSYM.0 {
                let st = SymbolTable::parse(e, data, &table, SectionIndex(i), s)?;
                let syms = st
                    .symbols()
                    .iter()
                    .map(|sym| Symbol {
                        name: latin1(sym.name(e, st.strings()).unwrap_or_default()),
                        value: sym.st_value(e).into(),
                        size: sym.st_size(e).into(),
                        kind: sym.st_type().0,
                    })
                    .collect();
                Some(syms)
            } else {
                None
            },
        );
        rels.push(s.rel(e, data)?.map(|(r, _)| {
            r.iter()
                .map(|r| (r.r_offset(e).into(), r.r_sym(e)))
                .collect()
        }));
    }
    let segments = h
        .program_headers(e, data)?
        .iter()
        .map(|p| Segment {
            p_type: p.p_type(e).0,
            vaddr: p.p_vaddr(e).into(),
            offset: p.p_offset(e).into(),
            filesz: p.p_filesz(e).into(),
        })
        .collect();
    Ok((sections, segments, symtabs, rels))
}

impl Elf {
    pub fn load(path: &str) -> Result<Elf, String> {
        let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let parsed = match FileKind::parse(&data[..]) {
            Ok(FileKind::Elf32) => parse::<elf::FileHeader32<Endianness>>(&data),
            Ok(FileKind::Elf64) => parse::<elf::FileHeader64<Endianness>>(&data),
            _ => return Err(format!("{path}: not an ELF file")),
        };
        let (sections, segments, symtabs, rels) = parsed.map_err(|e| format!("{path}: {e}"))?;
        Ok(Elf {
            data,
            sections,
            segments,
            symtabs,
            rels,
        })
    }

    pub fn section(&self, name: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// Bytes of a section, clipped to the file.
    pub fn bytes(&self, s: &Section) -> &[u8] {
        let start = (s.offset as usize).min(self.data.len());
        let end = (s.offset.saturating_add(s.size) as usize).min(self.data.len());
        &self.data[start..end]
    }

    /// Every symbol of every SHT_SYMTAB and SHT_DYNSYM section, in file order.
    pub fn all_symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.symtabs.iter().flatten().flatten()
    }

    fn loads(&self) -> impl Iterator<Item = &Segment> {
        self.segments.iter().filter(|s| s.p_type == elf::PT_LOAD.0)
    }

    pub fn va2off(&self, v: i128) -> Option<usize> {
        let s = self
            .loads()
            .find(|s| (s.vaddr as i128) <= v && v < s.vaddr as i128 + s.filesz as i128)?;
        Some((s.offset as i128 + v - s.vaddr as i128) as usize)
    }

    pub fn off2va(&self, o: usize) -> Option<u64> {
        let o = o as u64;
        let s = self
            .loads()
            .find(|s| s.offset <= o && o < s.offset + s.filesz)?;
        Some(s.vaddr + o - s.offset)
    }

    /// Little-endian word at a file offset; short reads at the end of the file are zero-extended.
    pub fn le32(&self, off: usize) -> u64 {
        let end = off.saturating_add(4).min(self.data.len());
        let b = self.data.get(off..end).unwrap_or_default();
        b.iter().rev().fold(0u64, |v, &x| (v << 8) | u64::from(x))
    }
}

pub const STT_FUNC: u8 = elf::STT_FUNC.0;
