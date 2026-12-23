//! The NAL units of one access unit: found without reading the whole of it, turned into MP4
//! form in the buffer the encoder read made, and shared by the clip and live view.
//!
//! # Where the NAL units lie
//!
//! Until S21 every recorded byte was searched for start codes on the engine thread, and
//! again on the feed thread for live view. Nearly all of it is one slice, in which there is
//! nothing to find. [`prove`] reads only what it needs:
//!
//! - The NAL units in front of the first slice (VPS, SPS, PPS, SEI: tens of bytes each) are
//!   walked with the ordinary search, which ends at the slice's header.
//! - Behind it a NAL unit can only begin where the encoder says so: at a pack's first bytes,
//!   or at an offset in a pack's `info`. Each such place is looked at. A pack that does not
//!   begin with a start code goes on with the NAL unit before it (a frame that wraps round
//!   the ring).
//!
//! The layout is used only if it holds on this access unit: it begins with `00 00 00 01`, so
//! does every NAL unit in it, every header is valid, no zero byte is left in front of a start
//! code (the scan would strip it), slices come last, and the packs add up to the bytes.
//! Otherwise the access unit is scanned as before ([`crate::h265::nal_ranges`]) and counted
//! (`fallbacks`).
//!
//! What this cannot see is a second slice inside a pack that nothing mentions. The camera's
//! library fills `info` itself, from the first 1500 bytes of a frame's first pack, and stops
//! at the first slice (`_MI_VENC_ParseNalu` in libmi_venc.so of 2.2.31ww, by disassembly), so
//! its silence proves nothing. The encoder is not asked for more than one slice a frame, and
//! [`Layout`] checks that: the first [`CHECK_FIRST`] access units after every (re)open and
//! one in [`CHECK_EVERY`] after them, key frames counted apart, are scanned as well. One
//! difference and the stream is scanned for the rest of the boot.
//!
//! [`LayoutMode::Verify`] scans every access unit, compares and counts (S20), and records
//! what the scan found.
//!
//! # The buffer
//!
//! A start code of four bytes is as long as the length an MP4 sample has in its place, so
//! [`NalUnits`] writes the lengths over the start codes. An `hvc1` sample is that buffer from
//! behind the parameter sets on, a `hev1` sample all of it ([`SampleBytes`]: a reference, no
//! copy). Only where that is not possible (start codes of three bytes, stray zeros) are the
//! NAL units copied into a new buffer (`rebuilt`). Whatever the way, a sample is byte for
//! byte what [`hevc_sample`] makes of [`crate::h265::split_annex_b`].

use std::ops::{Deref, DerefMut, Range};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::h265::{self, find_start_code, is_key_type, is_vcl, nal, nal_ranges, nal_type};
use crate::mp4::write::{HevcEntry, hevc_sample};
use crate::stage::Frame;

/// How far the search for the end of a NAL unit in front of the slice goes. Parameter sets
/// are under 100 bytes; one longer than this is left to the scan.
pub const WALK_BYTES: usize = 4096;
/// Access units checked with a full scan after every (re)open of the channel.
pub const CHECK_FIRST: u32 = 64;
/// After those one in this many is, of the key frames and of the others.
pub const CHECK_EVERY: u32 = 256;
/// NAL units a pack's `info` has room for.
pub const PACK_INFO: usize = 8;
/// Access units [`LayoutMode::Verify`] describes in the log whatever it finds.
const SHOW_FIRST: u32 = 3;
/// Lines about differences and fallbacks a stream logs at most.
const SHOW_BAD: u32 = 5;

/// NAL type of an SEI in front of the slice.
const PREFIX_SEI: u8 = 39;

/// The start code every NAL unit of the encoder has in front.
const START: [u8; 4] = [0, 0, 0, 1];

/// The bytes of an access unit as the encoder read made them: in memory of their own, or in
/// a block of the stage, where the chip's copy engine put them.
pub enum Bytes {
    /// Memory of their own.
    Heap(Vec<u8>),
    /// In a block ([`crate::stage`]).
    Stage(Frame),
}

impl Bytes {
    /// In memory of their own (a copy if they are in a block).
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Heap(v) => v,
            Self::Stage(f) => f.to_vec(),
        }
    }
}

impl Default for Bytes {
    fn default() -> Self {
        Self::Heap(Vec::new())
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Self {
        Self::Heap(v)
    }
}

impl Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Heap(v) => v,
            Self::Stage(f) => f,
        }
    }
}

impl DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Heap(v) => v,
            Self::Stage(f) => f,
        }
    }
}

/// Bytes of an MP4 sample (or of an audio frame): a buffer from some offset to its end,
/// shared and never written to.
#[derive(Clone, Default)]
pub struct SampleBytes {
    buf: Arc<Bytes>,
    from: usize,
}

impl SampleBytes {
    /// Bytes of memory the sample keeps alive: its own and those in front of it (a key
    /// frame's parameter sets).
    pub fn held(&self) -> usize {
        self.buf.len()
    }
}

impl From<Vec<u8>> for SampleBytes {
    fn from(v: Vec<u8>) -> Self {
        Self {
            buf: Arc::new(v.into()),
            from: 0,
        }
    }
}

impl Deref for SampleBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf[self.from..]
    }
}

impl std::fmt::Debug for SampleBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes from {}", self.len(), self.from)
    }
}

/// One access unit: its NAL units, each behind its length in four bytes, in one buffer.
/// A clone shares the buffer.
#[derive(Clone)]
pub struct NalUnits {
    buf: Arc<Bytes>,
    /// Each NAL unit without its length; the next one's length follows it at once, and the
    /// last ends where the buffer does. Empty if there was none: the buffer is then as it
    /// came.
    nals: Vec<Range<usize>>,
}

impl NalUnits {
    /// From Annex-B bytes, by a scan of all of them (the simulation, tests, a layout that is
    /// not trusted).
    pub fn from_annexb(data: Vec<u8>) -> Self {
        let nals = nal_ranges(&data);
        Self::convert(data.into(), nals).0
    }

    /// `nals`: where the NAL units lie in `data`, as [`nal_ranges`] would say. True if they
    /// had to be copied.
    fn convert(mut data: Bytes, mut nals: Vec<Range<usize>>) -> (Self, bool) {
        let ends = nals.iter().skip(1).map(|n| n.start.checked_sub(4));
        let in_place = nals.iter().all(|n| n.len() >= 2)
            && nals
                .first()
                .is_none_or(|n| n.start >= 4 && data[n.start - 4] == 0)
            && nals
                .iter()
                .zip(ends.chain([Some(data.len())]))
                .all(|(n, end)| Some(n.end) == end);
        if in_place {
            for n in &nals {
                let len = (n.len() as u32).to_be_bytes();
                data[n.start - 4..n.start].copy_from_slice(&len);
            }
        } else {
            // A NAL unit too short for its header is in no sample.
            nals.retain(|n| n.len() >= 2);
            let mut out = Vec::with_capacity(nals.iter().map(|n| n.len() + 4).sum());
            for n in &mut nals {
                out.extend_from_slice(&(n.len() as u32).to_be_bytes());
                let at = out.len();
                out.extend_from_slice(&data[n.clone()]);
                *n = at..out.len();
            }
            data = out.into();
        }
        let buf = Arc::new(data);
        (Self { buf, nals }, !in_place)
    }

    /// Bytes in the buffer: what the access unit takes of a queue's budget.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// True if there is no byte.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The buffer as it is now.
    pub fn bytes(&self) -> &[u8] {
        &self.buf
    }

    /// The NAL units, without lengths.
    pub fn nals(&self) -> impl Iterator<Item = &[u8]> {
        self.nals.iter().map(|n| &self.buf[n.clone()])
    }

    /// The MP4 sample: [`hevc_sample`] of the NAL units. No copy where what it leaves out
    /// (parameter sets for `hvc1`, access unit delimiters) lies in front of the rest, as the
    /// encoder has it.
    pub fn sample(&self, entry: HevcEntry) -> SampleBytes {
        let left_out = |n: &Range<usize>| match nal_type(&self.buf[n.clone()]) {
            Some(nal::AUD) | None => true,
            Some(nal::VPS..=nal::PPS) => entry == HevcEntry::Hvc1,
            Some(_) => false,
        };
        let front = self.nals.iter().take_while(|n| left_out(n)).count();
        match self.nals.get(front) {
            None => SampleBytes::default(),
            Some(first) if !self.nals[front..].iter().any(left_out) => SampleBytes {
                buf: self.buf.clone(),
                from: first.start - 4,
            },
            Some(_) => {
                let nals: Vec<&[u8]> = self.nals().collect();
                hevc_sample(&nals, entry).into()
            }
        }
    }
}

impl From<Vec<u8>> for NalUnits {
    fn from(data: Vec<u8>) -> Self {
        Self::from_annexb(data)
    }
}

impl std::fmt::Debug for NalUnits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} NAL units in {} bytes", self.nals.len(), self.len())
    }
}

/// What the encoder said of one NAL unit in a pack.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NalNote {
    /// NAL type (the camera's library says 1 for 0, 1 and 2).
    pub nal_type: u32,
    /// Its start code's offset in the pack.
    pub offset: u32,
    /// Its length with the start code. Of the last one named it may be an earlier frame's
    /// (`PackNote::ended`).
    pub len: u32,
}

/// What the encoder said of one pack, and where its bytes lie in the access unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackNote {
    /// Offset in the access unit.
    pub from: usize,
    /// Length.
    pub len: usize,
    /// The pack's own `offset` field (0 on this library; not applied, only counted).
    pub offset: u32,
    /// The pack's NAL type; it may be an earlier frame's (`PackNote::ended`).
    pub nal_type: u32,
    /// NAL units in `info` (0: nothing is said of this pack).
    pub nal_count: u32,
    /// The NAL units.
    pub info: [NalNote; PACK_INFO],
}

impl PackNote {
    fn claims(&self) -> &[NalNote] {
        &self.info[..(self.nal_count as usize).min(PACK_INFO)]
    }

    /// Whether the library's search ended at a NAL unit, the last it names: any but a
    /// parameter set or a prefix SEI ends it. Only then does it write [`Self::nal_type`] and
    /// that NAL unit's [`NalNote::len`]. A pack that ends before (a frame that wraps round
    /// the ring inside its parameter sets) keeps what an earlier frame left there.
    fn ended(&self) -> bool {
        self.claims().last().is_some_and(|c| {
            ![nal::VPS, nal::SPS, nal::PPS, PREFIX_SEI]
                .map(u32::from)
                .contains(&c.nal_type)
        })
    }
}

/// The NAL units of `data` from the packs it came in, without reading the slices (module
/// text). An error says what did not hold. What it returns is what [`nal_ranges`] would,
/// unless a slice hides a start code no pack mentions.
pub fn prove(data: &[u8], packs: &[PackNote]) -> Result<Vec<Range<usize>>, &'static str> {
    let mut sum = 0;
    for p in packs {
        if p.from != sum {
            return Err("the packs leave a gap");
        }
        sum += p.len;
    }
    if sum != data.len() {
        return Err("the packs do not add up");
    }
    let starts_at = |at: usize| data.get(at..).is_some_and(|b| b.starts_with(&START));
    if !starts_at(0) {
        return Err("no start code at the front");
    }
    // Where the start codes are, up to the first slice's.
    let mut starts = vec![0];
    let mut at = 0;
    let slice = loop {
        let body = &data[at + 4..];
        if !h265::valid_header(body) {
            return Err("a NAL header that is not valid");
        }
        if is_vcl(body) {
            break Some(at);
        }
        let end = data.len().min(at + WALK_BYTES);
        match find_start_code(&data[..end], at + 6) {
            Some(i) if data[i - 1] != 0 => return Err("a start code of three bytes"),
            Some(i) => {
                at = i - 1;
                starts.push(at);
            }
            None if end == data.len() => break None,
            None => return Err("a long NAL unit before the slice"),
        }
    };
    // Behind it: where the packs meet, and what they claim.
    if let Some(slice) = slice {
        for p in packs {
            // A start code may lie across the seam.
            let (lo, hi) = (p.from.saturating_sub(2).max(slice + 6), p.from + 4);
            if lo < hi
                && let Some(i) = find_start_code(&data[..data.len().min(hi)], lo)
            {
                if data[i - 1] != 0 {
                    return Err("a start code of three bytes");
                }
                starts.push(i - 1);
            }
        }
    }
    for p in packs {
        if p.nal_count as usize > PACK_INFO {
            return Err("more NAL units in a pack than it can name");
        }
        for c in p.claims() {
            let at = p.from.saturating_add(c.offset as usize);
            if !starts_at(at) {
                return Err("no start code where a pack names a NAL unit");
            }
            starts.push(at);
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let mut out = Vec::with_capacity(starts.len());
    for (i, &s) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(data.len());
        // Two claims cannot overlap: a start code has only one `01`, its last byte.
        let n = &data[s + 4..end.max(s + 4)];
        if !h265::valid_header(n) {
            return Err("a NAL header that is not valid");
        }
        if end < data.len() && data[end - 1] == 0 {
            return Err("a zero byte before a start code");
        }
        if slice.is_some_and(|first| s > first) && !is_vcl(n) {
            return Err("a NAL unit that is no slice behind the slice");
        }
        out.push(s + 4..end);
    }
    Ok(out)
}

/// Whether the access unit is a key picture: a VPS, or the first slice's type (every slice of
/// a picture has the same).
fn is_key(data: &[u8], nals: &[Range<usize>]) -> bool {
    for n in nals {
        let t = (data[n.start] >> 1) & 0x3f;
        if is_key_type(t) {
            return true;
        }
        if t < 32 {
            return false;
        }
    }
    false
}

/// Where the feeds take an access unit's NAL units from (`recorderd run --venc-layout`,
/// `venc_layout=` in `/data/recorder`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayoutMode {
    /// From the packs where that holds, checked by sampled scans (module text).
    #[default]
    Trust,
    /// From a scan of every byte.
    Scan,
    /// From a scan of every byte, compared with what the packs say. For a check on the
    /// camera: nothing in the clips depends on the packs.
    Verify,
}

impl LayoutMode {
    /// `trust`, `scan` or `verify`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "trust" => Some(Self::Trust),
            "scan" => Some(Self::Scan),
            "verify" => Some(Self::Verify),
            _ => None,
        }
    }

    /// The name status and the command line use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Trust => "trust",
            Self::Scan => "scan",
            Self::Verify => "verify",
        }
    }
}

/// A struct of `u64` counters that also goes through the ledger's atomics as an array.
macro_rules! counters {
    ($(#[$m:meta])* $name:ident { $($(#[$d:meta])* $f:ident,)* }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub struct $name { $($(#[$d])* pub $f: u64,)* }

        impl $name {
            /// How many there are.
            pub const WORDS: usize = [$(stringify!($f)),*].len();

            /// All of them, in order.
            pub fn words(&self) -> [u64; Self::WORDS] {
                [$(self.$f),*]
            }

            /// From [`Self::words`].
            pub fn from_words(w: [u64; Self::WORDS]) -> Self {
                let [$($f),*] = w;
                Self { $($f),* }
            }
        }
    };
}

counters! {
    /// What a stream's [`Layout`] counted (status `pipeline.feeds.<stream>.layout`).
    LayoutStat {
        /// [`LayoutMode`]: 0 trust, 1 scan, 2 verify.
        mode,
        /// Access units whose layout came from the packs alone.
        trusted,
        /// Access units whose layout from the packs was checked with a scan.
        checked,
        /// Access units whose packs did not give a layout that holds: scanned.
        fallbacks,
        /// Checks that found another layout. One ends the trust in the stream's packs.
        mismatches,
        /// 1 once that happened: every access unit is scanned.
        scanning,
        /// Access units read in full for start codes, whatever the reason.
        scanned,
        /// Access units whose NAL units were copied into a new buffer.
        rebuilt,
        /// [`LayoutMode::Verify`], from here on: access units compared.
        units,
        /// Their packs.
        packs,
        /// Most packs in one.
        max_packs,
        /// Their NAL units.
        nals,
        /// Most NAL units in one.
        max_nals,
        /// Start codes of three bytes.
        short_codes,
        /// One bit per NAL type seen.
        types,
        /// Packs that do not begin with a NAL unit (a frame that wraps round the ring).
        continued,
        /// Packs whose `offset` is not 0.
        offsets,
        /// Packs without `info` (every pack of a frame but the first, by the library's code).
        no_info,
        /// Packs whose `nal_count` is not the number of NAL units with their type in them.
        count_bad,
        /// NAL units whose type, offset or length in `info`, where the library sets them, is
        /// not what the scan found.
        info_bad,
        /// Packs whose `nal_type` is not their last NAL unit's, where the library sets it.
        type_bad,
        /// Access units [`prove`] would have left to the scan.
        unproven,
        /// Access units where [`prove`] gave a layout and it is not the scan's.
        wrong,
    }
}

impl LayoutStat {
    /// For status.
    pub fn json(&self) -> Value {
        let mode = match self.mode {
            1 => LayoutMode::Scan,
            2 => LayoutMode::Verify,
            _ => LayoutMode::Trust,
        };
        let mut v = json!({
            "mode": mode.name(),
            "trusted": self.trusted,
            "checked": self.checked,
            "fallbacks": self.fallbacks,
            "mismatches": self.mismatches,
            "scanning": self.scanning != 0,
            "scanned": self.scanned,
            "rebuilt": self.rebuilt,
        });
        if mode == LayoutMode::Verify {
            let types: Vec<u32> = (0..64).filter(|t| self.types >> t & 1 != 0).collect();
            v["verify"] = json!({
                "units": self.units,
                "wrong": self.wrong,
                "unproven": self.unproven,
                "packs": self.packs,
                "max_packs": self.max_packs,
                "nals": self.nals,
                "max_nals": self.max_nals,
                "short_codes": self.short_codes,
                "nal_types": types,
                "continued": self.continued,
                "offsets": self.offsets,
                "no_info": self.no_info,
                "count_bad": self.count_bad,
                "info_bad": self.info_bad,
                "type_bad": self.type_bad,
            });
        }
        v
    }
}

/// One stream's way from packs to [`NalUnits`]: what it trusts, the sampled checks and the
/// counts. It lives as long as the stream's source, so what a check found holds for the boot.
pub struct Layout {
    /// For the log.
    chn: u32,
    mode: LayoutMode,
    stat: LayoutStat,
    /// Checks still due after the last (re)open.
    first: u32,
    /// Access units since the last check: others, key frames.
    since: [u32; 2],
    /// Lines logged about differences and fallbacks.
    bad: u32,
}

impl Layout {
    /// For channel `chn`.
    pub fn new(chn: u32, mode: LayoutMode) -> Self {
        Self {
            chn,
            mode,
            stat: LayoutStat {
                mode: mode as u64,
                ..LayoutStat::default()
            },
            first: CHECK_FIRST,
            since: [0; 2],
            bad: 0,
        }
    }

    /// The channel was opened (again): the encoder may have been created anew.
    pub fn reopened(&mut self) {
        self.first = CHECK_FIRST;
    }

    /// The mode.
    pub fn mode(&self) -> LayoutMode {
        self.mode
    }

    /// The counts.
    pub fn stat(&self) -> LayoutStat {
        self.stat
    }

    /// Whether this access unit is one the scan checks.
    fn check_due(&mut self, key: bool) -> bool {
        if self.first > 0 {
            self.first -= 1;
            return true;
        }
        let since = &mut self.since[usize::from(key)];
        *since += 1;
        if *since < CHECK_EVERY {
            return false;
        }
        *since = 0;
        true
    }

    fn scan(&mut self, data: &[u8]) -> Vec<Range<usize>> {
        self.stat.scanned += 1;
        nal_ranges(data)
    }

    fn say(&mut self, what: &str, data: &[u8], packs: &[PackNote]) {
        if self.bad < SHOW_BAD {
            self.bad += 1;
            self.describe(what, data, packs);
        }
    }

    fn describe(&self, what: &str, data: &[u8], packs: &[PackNote]) {
        let packs: Vec<String> = packs
            .iter()
            .take(4)
            .map(|p| {
                let info: Vec<String> = p
                    .claims()
                    .iter()
                    .map(|c| format!("{}@{}+{}", c.nal_type, c.offset, c.len))
                    .collect();
                let head = &data[p.from.min(data.len())..data.len().min(p.from + 6)];
                format!(
                    "{} B type {} count {} [{}] begins {head:02x?}",
                    p.len,
                    p.nal_type,
                    p.nal_count,
                    info.join(" ")
                )
            })
            .collect();
        eprintln!(
            "recorderd: VENC channel {}: NAL layout: {what}: {} B; {}",
            self.chn,
            data.len(),
            packs.join("; ")
        );
    }

    /// The access unit `data`, Annex-B as it was copied out of `packs`: its NAL units behind
    /// their lengths, and whether it is a key picture.
    pub fn convert(&mut self, data: impl Into<Bytes>, packs: &[PackNote]) -> (NalUnits, bool) {
        let data = data.into();
        let nals = match self.mode {
            LayoutMode::Verify => self.compare(&data, packs),
            LayoutMode::Scan => self.scan(&data),
            LayoutMode::Trust if self.stat.scanning != 0 => self.scan(&data),
            LayoutMode::Trust => match prove(&data, packs) {
                Err(why) => {
                    self.stat.fallbacks += 1;
                    self.say(why, &data, packs);
                    self.scan(&data)
                }
                Ok(nals) if self.check_due(is_key(&data, &nals)) => {
                    self.stat.checked += 1;
                    let scan = self.scan(&data);
                    if scan != nals {
                        self.stat.mismatches += 1;
                        self.stat.scanning = 1;
                        let what = format!(
                            "MISMATCH, {} NAL units where the packs say {}; every byte is \
                             searched from here on",
                            scan.len(),
                            nals.len()
                        );
                        self.describe(&what, &data, packs);
                    }
                    scan
                }
                Ok(nals) => {
                    self.stat.trusted += 1;
                    nals
                }
            },
        };
        let key = is_key(&data, &nals);
        let (units, rebuilt) = NalUnits::convert(data, nals);
        self.stat.rebuilt += u64::from(rebuilt);
        (units, key)
    }

    /// Compares what the packs say of `data` with a scan of it, counts, and returns what the
    /// scan found. Changes nothing (S20).
    pub fn compare(&mut self, data: &[u8], packs: &[PackNote]) -> Vec<Range<usize>> {
        let nals = self.scan(data);
        let s = &mut self.stat;
        s.units += 1;
        s.packs += packs.len() as u64;
        s.max_packs = s.max_packs.max(packs.len() as u64);
        s.nals += nals.len() as u64;
        s.max_nals = s.max_nals.max(nals.len() as u64);
        // The library's name for a slice of a picture that is not a key one.
        let named = |t: u32| if t < 3 { 1 } else { t };
        // Per NAL unit: where its start code is, and its type.
        let found: Vec<(usize, u32)> = nals
            .iter()
            .map(|n| {
                let long = n.start >= 4 && data[n.start - 4] == 0;
                s.short_codes += u64::from(!long);
                let t = u32::from((data[n.start] >> 1) & 0x3f);
                s.types |= 1 << t;
                (n.start - if long { 4 } else { 3 }, named(t))
            })
            .collect();
        let before = (s.count_bad, s.info_bad, s.type_bad);
        for p in packs {
            let end = p.from + p.len;
            // Those with their type in the pack too: without it the library names none.
            let inside: Vec<(usize, u32)> = found
                .iter()
                .zip(&nals)
                .filter(|(f, n)| f.0 >= p.from && n.start < end)
                .map(|(f, _)| *f)
                .collect();
            s.continued += u64::from(!found.iter().any(|f| f.0 == p.from));
            s.offsets += u64::from(p.offset != 0);
            if p.nal_count == 0 {
                s.no_info += 1;
                continue;
            }
            s.count_bad += u64::from(inside.len() != p.nal_count as usize);
            let ended = p.ended();
            s.type_bad +=
                u64::from(ended && inside.last().is_none_or(|f| f.1 != named(p.nal_type)));
            for (i, c) in p.claims().iter().enumerate() {
                let good = inside.get(i).is_some_and(|&(at, t)| {
                    let next = inside.get(i + 1).map_or(end, |f| f.0);
                    let len_set = ended || i + 1 < p.claims().len();
                    (at - p.from, t) == (c.offset as usize, named(c.nal_type))
                        && (!len_set || next - at == c.len as usize)
                });
                s.info_bad += u64::from(!good);
            }
        }
        let said = before != (s.count_bad, s.info_bad, s.type_bad);
        let what = match prove(data, packs) {
            Err(why) => {
                s.unproven += 1;
                Some(why)
            }
            Ok(p) if p != nals => {
                s.wrong += 1;
                Some("WRONG, not what the scan finds")
            }
            Ok(_) if said => Some("a pack's info is not what the scan finds"),
            Ok(_) => None,
        };
        match what {
            Some(what) => self.say(what, data, packs),
            None if self.stat.units <= u64::from(SHOW_FIRST) => {
                self.describe("as the scan finds it", data, packs);
            }
            None => {}
        }
        nals
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::h265::{ParamSets, split_annex_b};

    /// Repeatable random numbers (xorshift).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 >> 8
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn one_in(&mut self, n: usize) -> bool {
            self.below(n) == 0
        }
    }

    /// The bytes behind a NAL header: no start code in them and no zero at the end, but the
    /// sequences an encoder protects with `03`, and near misses.
    fn payload(r: &mut Rng, len: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(len + 4);
        while v.len() < len {
            match r.below(12) {
                0 => v.extend([0, 0, 3, r.below(4) as u8]),
                1 => v.extend([0, 1]),
                2 => v.extend([0, 0, 2]),
                _ => v.push(r.next() as u8 | 1),
            }
        }
        // An escape's last byte or a zero before the next piece must not add up to a code.
        let mut zeros = 0;
        for b in &mut v {
            if zeros >= 2 && *b < 2 {
                *b = 3;
            }
            zeros = if *b == 0 { zeros + 1 } else { 0 };
        }
        v.push(0x80);
        v
    }

    fn unit(r: &mut Rng, t: u8, len: usize) -> Vec<u8> {
        let mut n = vec![t << 1, 1];
        n.extend(payload(r, len));
        n
    }

    /// An access unit as an encoder may make it, and where its NAL units' start codes are.
    fn access_unit(r: &mut Rng, slices: usize, len: usize) -> (Vec<u8>, Vec<usize>) {
        let key = r.one_in(3);
        let mut types = Vec::new();
        if r.one_in(6) {
            types.push(nal::AUD);
        }
        if key {
            types.extend([nal::VPS, nal::SPS, nal::PPS]);
        }
        if r.one_in(4) {
            types.push(39);
        }
        types.extend(vec![if key { 19 } else { 1 }; slices]);
        let (mut b, mut at) = (Vec::new(), Vec::new());
        for t in types {
            at.push(b.len());
            b.extend(START);
            let n = if t < 32 { len } else { 60 };
            let n = r.below(n);
            b.extend(unit(r, t, n));
        }
        (b, at)
    }

    /// What an earlier frame left in a pack where the library writes nothing.
    const STALE: NalNote = NalNote {
        nal_type: 50,
        offset: 70_001,
        len: 70_003,
    };

    /// The packs of `b` cut at `cuts` (offsets, ascending), saying what the camera's library
    /// says: of the first pack its NAL units up to the first slice, of the others nothing.
    /// The pack's type and the last NAL unit's length are written at the slice only.
    fn packs(b: &[u8], cuts: &[usize]) -> Vec<PackNote> {
        let mut ends: Vec<usize> = cuts.to_vec();
        ends.push(b.len());
        let mut from = 0;
        let mut out = Vec::new();
        for end in ends {
            if end > from {
                out.push(PackNote {
                    from,
                    len: end - from,
                    nal_type: STALE.nal_type,
                    info: [STALE; PACK_INFO],
                    ..PackNote::default()
                });
                from = end;
            }
        }
        let first = &mut out[0];
        let found = nal_ranges(&b[..first.len]);
        for (i, n) in found.iter().enumerate().take(PACK_INFO) {
            let t = (b[n.start] >> 1) & 0x3f;
            let offset = n.start.saturating_sub(4) as u32;
            if i > 0 {
                first.info[i - 1].len = offset - first.info[i - 1].offset;
            }
            first.info[i].nal_type = u32::from(t);
            first.info[i].offset = offset;
            first.nal_count = i as u32 + 1;
            if !matches!(t, nal::VPS..=nal::PPS | PREFIX_SEI) {
                first.info[i].len = first.len as u32 - offset;
                first.nal_type = u32::from(t);
                break;
            }
        }
        out
    }

    fn whole(b: &[u8]) -> Vec<PackNote> {
        packs(b, &[])
    }

    /// `units` is what the recorder made of `b` before S21.
    fn same_as_before(units: &NalUnits, b: &[u8]) {
        let nals = split_annex_b(b);
        for entry in [HevcEntry::Hvc1, HevcEntry::Hev1] {
            let want = hevc_sample(&nals, entry);
            assert!(*units.sample(entry) == want[..], "{entry:?}: {b:02x?}");
        }
        let long: Vec<&[u8]> = nals.iter().copied().filter(|n| n.len() >= 2).collect();
        assert_eq!(units.nals().collect::<Vec<_>>(), long);
        assert_eq!(
            ParamSets::from_nals(units.nals()),
            ParamSets::from_nals(nals)
        );
    }

    /// Any bytes at all, start codes of both lengths, stray zeros and cut-off headers among
    /// them: the samples are what the old conversion makes, for both sample entries.
    #[test]
    fn a_scanned_access_unit_is_the_old_conversion_byte_for_byte() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let mut rebuilt = 0;
        for round in 0..20_000 {
            let mut b = Vec::new();
            for _ in 0..r.below(12) {
                match r.below(6) {
                    0 => b.extend([0, 0, 1]),
                    1 | 2 => b.extend(START),
                    3 => b.extend(vec![0; r.below(5)]),
                    4 => b.extend([[32, 33, 34, 35, 39, 1, 19][r.below(7)] << 1, 1]),
                    _ => b.extend((0..r.below(9)).map(|_| (r.next() % 4) as u8)),
                }
            }
            if round % 2 == 0 {
                let slices = 1 + r.below(3);
                b.extend(access_unit(&mut r, slices, 50).0);
            }
            let (units, copied) = NalUnits::convert(b.clone().into(), nal_ranges(&b));
            rebuilt += u32::from(copied);
            same_as_before(&units, &b);
        }
        assert!(rebuilt > 1000, "both ways were taken: {rebuilt}");
    }

    /// What an encoder makes, in one pack, in two at any place (also inside a start code) and
    /// with every slice in its own: nothing is scanned after the first checks, no NAL unit is
    /// copied, and the samples and the key flag are the old ones.
    #[test]
    fn a_layout_from_the_packs_is_the_old_conversion_without_a_scan() {
        let mut r = Rng(0x0123_4567_89ab_cdef);
        let mut l = Layout::new(0, LayoutMode::Trust);
        l.first = 0;
        let mut keys = 0;
        for round in 0..4000usize {
            let slices = if round % 3 == 2 { 1 + r.below(4) } else { 1 };
            let (b, at) = access_unit(&mut r, slices, 9000);
            let mut cuts = match round % 3 {
                0 => vec![],
                1 => vec![r.below(b.len())],
                _ => at[at.len() - slices..].to_vec(),
            };
            if round % 3 == 2 && r.one_in(2) {
                // A seam inside the last slice's start code.
                *cuts.last_mut().unwrap() += r.below(4);
            }
            let (units, key) = l.convert(b.clone(), &packs(&b, &cuts));
            same_as_before(&units, &b);
            assert_eq!(units.len(), b.len(), "in place");
            let irap = split_annex_b(&b).iter().any(|n| h265::is_irap(n));
            assert_eq!(key, irap);
            keys += usize::from(key);
        }
        let s = l.stat();
        assert_eq!((s.fallbacks, s.mismatches, s.rebuilt), (0, 0, 0));
        assert_eq!(s.trusted + s.checked, 4000);
        assert_eq!(s.scanned, s.checked);
        let every = CHECK_EVERY as usize;
        assert_eq!(s.checked as usize, keys / every + (4000 - keys) / every);
    }

    /// Whatever the bytes and the packs say: a layout that is proven is the scan's, or hides
    /// start codes behind the first slice's, and never invents one. Everything else falls
    /// back, and the result is the old one.
    #[test]
    fn a_layout_that_holds_is_the_scan_s_whatever_the_packs_say() {
        let mut r = Rng(0xdead_beef_cafe_f00d);
        let (mut held, mut hidden, mut refused) = (0, 0, 0);
        for _ in 0..40_000 {
            let slices = 1 + r.below(2);
            let (mut b, _) = access_unit(&mut r, slices, 60);
            for _ in 0..r.below(3) {
                if b.is_empty() {
                    break;
                }
                let i = r.below(b.len());
                match r.below(4) {
                    0 => b[i] = (r.next() % 4) as u8,
                    1 => {
                        b.remove(i);
                    }
                    2 => b.insert(i, 0),
                    _ => b.truncate(i),
                }
            }
            if b.is_empty() {
                continue;
            }
            let cut = r.below(b.len());
            let mut p = packs(&b, &[cut]);
            if r.one_in(3) {
                let q = r.below(p.len());
                match r.below(5) {
                    0 => p[q].nal_count = r.below(12) as u32,
                    1 => p[q].info[0].offset = r.next() as u32,
                    2 => p[q].info[0].offset = r.below(b.len()) as u32,
                    3 => p[q].len += 1,
                    _ => p[q].from += 1,
                }
            }
            let scan = nal_ranges(&b);
            match prove(&b, &p) {
                Err(_) => refused += 1,
                Ok(l) if l == scan => held += 1,
                Ok(l) => {
                    hidden += 1;
                    let first = scan.iter().position(|n| is_vcl(&b[n.clone()])).unwrap();
                    // (A start code at the very end begins no NAL unit, but ends one.)
                    assert!(l.len() < scan.len() || b.ends_with(&[0, 0, 1]), "{b:02x?}");
                    assert_eq!(l[..first], scan[..first]);
                    let starts: Vec<usize> = scan.iter().map(|n| n.start).collect();
                    assert!(l.iter().all(|n| starts.contains(&n.start)), "{b:02x?}");
                }
            }
            // The first access units are all checked: the result is right in any case.
            let mut l = Layout::new(0, LayoutMode::Trust);
            l.bad = SHOW_BAD;
            let (units, key) = l.convert(b.clone(), &p);
            same_as_before(&units, &b);
            assert_eq!(key, is_key(&b, &scan));
        }
        assert!(held > 5000 && hidden > 500 && refused > 5000);
    }

    /// Each thing the trust asks for: without it the access unit is scanned and counted, and
    /// its samples are right.
    #[test]
    fn what_does_not_hold_falls_back_and_is_counted() {
        let slice = |t: u8| [&START[..], &[t << 1, 1, 0xaf, 0x11]].concat();
        let vps = [&START[..], &[nal::VPS << 1, 1, 0x0c]].concat();
        let good = slice(1);
        let mut l = Layout::new(0, LayoutMode::Trust);
        let mut n = 0;
        let mut falls = |b: Vec<u8>, p: Vec<PackNote>, why: &str| {
            assert_eq!(prove(&b, &p).unwrap_err(), why);
            let (units, _) = l.convert(b.clone(), &p);
            same_as_before(&units, &b);
            n += 1;
            assert_eq!((l.stat().fallbacks, l.stat().scanned), (n, n), "{why}");
            assert_eq!((l.stat().trusted, l.stat().checked), (0, 0));
        };
        let short = good[1..].to_vec();
        falls(
            short.clone(),
            vec![PackNote {
                len: short.len(),
                ..PackNote::default()
            }],
            "no start code at the front",
        );
        let b = [&vps[..], &good[1..]].concat();
        falls(b.clone(), whole(&b), "a start code of three bytes");
        let b = [&vps[..], &[0], &good].concat();
        let p = |b: &[u8]| {
            vec![PackNote {
                len: b.len(),
                ..PackNote::default()
            }]
        };
        falls(b.clone(), p(&b), "a zero byte before a start code");
        let b = [&START[..], &[0x80, 1, 5]].concat();
        falls(b.clone(), p(&b), "a NAL header that is not valid");
        let b = [&START[..], &[1 << 1, 0, 5]].concat();
        falls(b.clone(), p(&b), "a NAL header that is not valid");
        let mut b = vps.clone();
        b.extend(vec![0x55; WALK_BYTES]);
        b.extend(&good);
        falls(b.clone(), p(&b), "a long NAL unit before the slice");
        // A parameter set behind the slice, in a pack of its own.
        let b = [&good[..], &vps].concat();
        falls(
            b.clone(),
            packs(&b, &[good.len()]),
            "a NAL unit that is no slice behind the slice",
        );
        // What the encoder says is not there.
        let mut p = whole(&good);
        p[0].info[0].offset = 1;
        falls(
            good.clone(),
            p,
            "no start code where a pack names a NAL unit",
        );
        let mut p = whole(&good);
        p[0].nal_count = 9;
        falls(good.clone(), p, "more NAL units in a pack than it can name");
        let mut p = whole(&good);
        p[0].len -= 1;
        falls(good.clone(), p, "the packs do not add up");
        let mut p = whole(&good);
        p[0].from = 1;
        falls(good.clone(), p, "the packs leave a gap");
        falls(vec![], vec![], "no start code at the front");
    }

    /// The first 64 access units after an open and after every reopen are checked, then one
    /// in 256 of the key frames and one in 256 of the others. A second slice no pack
    /// mentions is found by a check, and the stream is scanned from there on, also after a
    /// reopen.
    #[test]
    fn the_checks_find_a_slice_no_pack_mentions_and_end_the_trust() {
        let slice = |t: u8| [&START[..], &[t << 1, 1, 0xaf, 0x11]].concat();
        let (p1, key) = (slice(1), slice(19));
        let two = [&p1[..], &p1].concat();
        let mut l = Layout::new(0, LayoutMode::Trust);
        let run = |l: &mut Layout, b: &Vec<u8>, n: u32| -> Vec<u32> {
            (0..n)
                .filter(|_| {
                    let before = l.stat().scanned;
                    l.convert(b.clone(), &whole(b));
                    l.stat().scanned != before
                })
                .collect()
        };
        assert_eq!(run(&mut l, &p1, 300).len(), CHECK_FIRST as usize);
        l.reopened();
        assert_eq!(run(&mut l, &p1, 80).len(), CHECK_FIRST as usize);
        // The count goes on over a reopen, and key frames have one of their own.
        let next = CHECK_EVERY - (300 + 80 - 2 * CHECK_FIRST) - 1;
        assert_eq!(run(&mut l, &key, CHECK_EVERY), [CHECK_EVERY - 1]);
        assert_eq!(run(&mut l, &p1, CHECK_EVERY), [next]);
        let s = l.stat();
        assert_eq!((s.mismatches, s.fallbacks, s.scanning), (0, 0, 0));
        // Two slices in one pack: right at the check that finds it, and for good after it.
        let mut wrong = 0;
        while l.stat().scanning == 0 {
            let (units, _) = l.convert(two.clone(), &whole(&two));
            wrong += u32::from(units.nals().count() != 2);
            assert!(wrong < CHECK_EVERY);
        }
        assert_eq!(l.stat().mismatches, 1);
        l.reopened();
        for _ in 0..500 {
            let (units, _) = l.convert(two.clone(), &whole(&two));
            same_as_before(&units, &two);
        }
        let s = l.stat();
        assert_eq!((s.mismatches, s.scanning), (1, 1));
        // Named by the pack, or in packs of their own, they need no scan.
        let mut l = Layout::new(0, LayoutMode::Trust);
        l.first = 0;
        let mut p = whole(&two);
        p[0].nal_count = 2;
        p[0].info[1].offset = p1.len() as u32;
        for p in [p, packs(&two, &[p1.len()])] {
            let (units, _) = l.convert(two.clone(), &p);
            same_as_before(&units, &two);
        }
        assert_eq!((l.stat().trusted, l.stat().scanned), (2, 0));
    }

    /// The samples of an encoder's access unit lie in the access unit's own buffer, which is
    /// the one the read made; a queue's budget counts all of it once.
    #[test]
    fn a_sample_shares_the_buffer_the_read_made() {
        let mut r = Rng(77);
        let mut b = Vec::new();
        for t in [nal::VPS, nal::SPS, nal::PPS, 19] {
            b.extend(START);
            b.extend(unit(&mut r, t, 40));
        }
        let first = b.as_ptr();
        let len = b.len();
        let units = NalUnits::from_annexb(b);
        let (hvc1, hev1) = (units.sample(HevcEntry::Hvc1), units.sample(HevcEntry::Hev1));
        assert_eq!(units.bytes().as_ptr(), first, "in place");
        assert_eq!(hev1.as_ptr(), first);
        assert_eq!(hev1.len(), len);
        assert_eq!(hvc1.as_ptr_range().end, hev1.as_ptr_range().end);
        assert!(hvc1.len() < len);
        assert_eq!((units.len(), hvc1.held(), hev1.held()), (len, len, len));
        let parts = crate::mp4::write::Parts::new(vec![9; 10], vec![hvc1.clone()]);
        assert_eq!((parts.len(), parts.held()), (10 + hvc1.len(), 10 + len));
        // A parameter set between slices is cut out by a copy; the shared bytes stay.
        let mut b = Vec::new();
        for t in [1, nal::PPS, 1] {
            b.extend(START);
            b.extend(unit(&mut r, t, 40));
        }
        let units = NalUnits::from_annexb(b.clone());
        same_as_before(&units, &b);
        assert_ne!(units.sample(HevcEntry::Hvc1).held(), b.len());
    }

    /// `verify` (S20): the counts of an encoder that says what the camera's library says are
    /// clean, each kind of difference has its count, and what is delivered is the scan's.
    #[test]
    fn verify_counts_every_difference_and_delivers_the_scan() {
        let mut r = Rng(4242);
        let ps = |r: &mut Rng| -> Vec<u8> {
            [nal::VPS, nal::SPS, nal::PPS]
                .iter()
                .flat_map(|&t| [START.to_vec(), unit(r, t, 20)].concat())
                .collect()
        };
        let slice = |r: &mut Rng, t| [START.to_vec(), unit(r, t, 500)].concat();
        let key = [ps(&mut r), slice(&mut r, 19)].concat();
        let p = slice(&mut r, 1);
        let mut l = Layout::new(0, LayoutMode::Verify);
        l.convert(key.clone(), &whole(&key));
        l.convert(p.clone(), &whole(&p));
        // A wrap inside the slice: the second pack goes on and says nothing.
        l.convert(p.clone(), &packs(&p, &[p.len() / 2]));
        let s = l.stat();
        assert_eq!(
            (s.units, s.packs, s.max_packs, s.nals, s.max_nals),
            (3, 4, 2, 6, 4)
        );
        assert_eq!((s.continued, s.no_info), (1, 1));
        let bad = |s: LayoutStat| {
            [
                s.wrong,
                s.unproven,
                s.count_bad,
                s.info_bad,
                s.type_bad,
                s.short_codes,
                s.offsets,
            ]
        };
        assert_eq!(bad(s), [0; 7]);
        let j = l.stat().json();
        assert_eq!(j["mode"], "verify");
        assert_eq!(j["verify"]["nal_types"], json!([1, 19, 32, 33, 34]));

        let check = |b: &Vec<u8>, p: &[PackNote], want: [u64; 7]| {
            let mut l = Layout::new(0, LayoutMode::Verify);
            let (units, _) = l.convert(b.clone(), p);
            same_as_before(&units, b);
            assert_eq!(bad(l.stat()), want);
            assert_eq!((l.stat().trusted, l.stat().scanning), (0, 0));
        };
        // A second slice nothing mentions: the layout from the packs would be wrong.
        let two = [&p[..], &slice(&mut r, 1)].concat();
        check(&two, &whole(&two), [1, 0, 1, 1, 0, 0, 0]);
        // A wrong offset, a wrong length, a wrong type, a pack offset.
        let mut q = whole(&key);
        q[0].info[3].offset += 1;
        check(&key, &q, [0, 1, 0, 1, 0, 0, 0]);
        let mut q = whole(&key);
        q[0].info[1].len -= 4;
        check(&key, &q, [0, 0, 0, 1, 0, 0, 0]);
        let mut q = whole(&key);
        q[0].nal_type = 1;
        check(&key, &q, [0, 0, 0, 0, 1, 0, 0]);
        let mut q = whole(&key);
        q[0].offset = 64;
        check(&key, &q, [0, 0, 0, 0, 0, 0, 1]);
        // A start code of three bytes at the front.
        let short = p[1..].to_vec();
        let q = [PackNote {
            len: short.len(),
            ..PackNote::default()
        }];
        check(&short, &q, [0, 1, 0, 0, 0, 1, 0]);
    }

    /// A frame that wraps round the ring at any of its bytes, also inside the parameter sets
    /// or a start code, where the library leaves the first pack's type and the last length
    /// as an earlier frame had them: nothing is wrong, so nothing is counted. What the
    /// library does write is still compared.
    #[test]
    fn verify_finds_nothing_wrong_with_a_wrap_at_any_byte() {
        let mut r = Rng(90);
        let mut frame = |types: &[u8]| -> Vec<u8> {
            types
                .iter()
                .flat_map(|&t| [START.to_vec(), unit(&mut r, t, 24)].concat())
                .collect()
        };
        let key = frame(&[nal::VPS, nal::SPS, nal::PPS, 39, 19]);
        let differences = |b: &[u8], p: &[PackNote]| {
            let mut l = Layout::new(0, LayoutMode::Verify);
            l.bad = SHOW_BAD;
            l.compare(b, p);
            let s = l.stat();
            [s.wrong, s.unproven, s.count_bad, s.info_bad, s.type_bad]
        };
        for b in [&key, &frame(&[1])] {
            for cut in 1..=b.len() {
                assert_eq!(differences(b, &packs(b, &[cut])), [0; 5], "cut at {cut}");
            }
        }
        // Cut inside the PPS: three are named, the last without a length.
        let starts: Vec<usize> = nal_ranges(&key).iter().map(|n| n.start - 4).collect();
        let wrapped = packs(&key, &[starts[2] + 10]);
        assert_eq!(
            (wrapped[0].nal_count, wrapped[0].info[2].len),
            (3, STALE.len)
        );
        let mut q = wrapped.clone();
        q[0].info[1].len += 1;
        assert_eq!(differences(&key, &q), [0, 0, 0, 1, 0]);
        let mut q = wrapped.clone();
        q[0].info[2].nal_type = u32::from(nal::SPS);
        assert_eq!(differences(&key, &q), [0, 0, 0, 1, 0]);
        let mut q = wrapped;
        q[0].nal_count = 2;
        assert_eq!(differences(&key, &q), [0, 0, 1, 0, 0]);
        // With the slice in the pack both are written, and compared.
        let mut q = packs(&key, &[starts[4] + 10]);
        q[0].info[4].len += 1;
        q[0].nal_type = STALE.nal_type;
        assert_eq!(differences(&key, &q), [0, 0, 0, 1, 1]);
    }

    #[test]
    fn the_counters_go_through_the_ledger_s_array() {
        let words = std::array::from_fn(|i| i as u64 * 3 + 1);
        let s = LayoutStat::from_words(words);
        assert_eq!(s.words(), words);
        assert_eq!((s.mode, s.trusted), (1, 4));
        assert_eq!(s.json()["mode"], "scan");
        assert!(LayoutStat::default().json().get("verify").is_none());
    }
}
