package main

import (
	"encoding/binary"
	"errors"
)

// Minimal fragmented-MP4 writer for a single live video track, used to feed
// Media Source Extensions in the browser (works on plain-HTTP origins, unlike
// WebCodecs).

const fmp4Timescale = 90000

func box(typ string, payload ...[]byte) []byte {
	n := 8
	for _, p := range payload {
		n += len(p)
	}
	out := make([]byte, 8, n)
	binary.BigEndian.PutUint32(out, uint32(n))
	copy(out[4:], typ)
	for _, p := range payload {
		out = append(out, p...)
	}
	return out
}

func fullbox(typ string, version byte, flags uint32, payload ...[]byte) []byte {
	h := []byte{version, byte(flags >> 16), byte(flags >> 8), byte(flags)}
	return box(typ, append([][]byte{h}, payload...)...)
}

func u16(v uint16) []byte { b := make([]byte, 2); binary.BigEndian.PutUint16(b, v); return b }
func u32(v uint32) []byte { b := make([]byte, 4); binary.BigEndian.PutUint32(b, v); return b }
func u64(v uint64) []byte { b := make([]byte, 8); binary.BigEndian.PutUint64(b, v); return b }

var unityMatrix = func() []byte {
	m := []uint32{0x00010000, 0, 0, 0, 0x00010000, 0, 0, 0, 0x40000000}
	var b []byte
	for _, v := range m {
		b = append(b, u32(v)...)
	}
	return b
}()

// paramSets holds the codec configuration NAL units.
type paramSets struct {
	vps, sps, pps []byte
}

func (p paramSets) complete(codec string) bool {
	if codec == codecH265 {
		return p.vps != nil && p.sps != nil && p.pps != nil
	}
	return p.sps != nil && p.pps != nil
}

func (p paramSets) equal(o paramSets) bool {
	return string(p.vps) == string(o.vps) && string(p.sps) == string(o.sps) && string(p.pps) == string(o.pps)
}

func avcC(ps paramSets) []byte {
	s := ps.sps
	b := []byte{1, s[1], s[2], s[3], 0xff, 0xe1}
	b = append(b, u16(uint16(len(s)))...)
	b = append(b, s...)
	b = append(b, 1)
	b = append(b, u16(uint16(len(ps.pps)))...)
	b = append(b, ps.pps...)
	return box("avcC", b)
}

func hvcC(ps paramSets, vi videoInfo) []byte {
	b := []byte{1}
	b = append(b, vi.ptl...)  // 12 bytes: space/tier/profile, compat, constraints, level
	b = append(b, 0xf0, 0x00) // min_spatial_segmentation_idc
	b = append(b, 0xfc)       // parallelismType
	b = append(b, 0xfc|byte(vi.chromaFormat&3))
	b = append(b, 0xf8|byte((vi.bitDepthY-8)&7))
	b = append(b, 0xf8|byte((vi.bitDepthC-8)&7))
	b = append(b, 0, 0)             // avgFrameRate
	b = append(b, 0<<6|1<<3|1<<2|3) // constFrameRate, numTemporalLayers=1, nested, lengthSize=4
	b = append(b, 3)                // arrays
	for _, a := range []struct {
		t   byte
		nal []byte
	}{{32, ps.vps}, {33, ps.sps}, {34, ps.pps}} {
		b = append(b, 0x80|a.t)
		b = append(b, u16(1)...)
		b = append(b, u16(uint16(len(a.nal)))...)
		b = append(b, a.nal...)
	}
	return box("hvcC", b)
}

// videoInfoFor parses the SPS of a parameter set.
func videoInfoFor(codec string, ps paramSets) (videoInfo, error) {
	if !ps.complete(codec) {
		return videoInfo{}, errors.New("incomplete parameter sets")
	}
	if codec == codecH265 {
		return parseH265SPS(ps.sps)
	}
	return parseH264SPS(ps.sps)
}

// initSegment builds ftyp+moov for one video track.
func initSegment(codec string, ps paramSets, vi videoInfo) []byte {
	ftyp := box("ftyp", []byte("iso5"), u32(512), []byte("iso5iso6mp41"))

	mvhd := fullbox("mvhd", 0, 0,
		u32(0), u32(0), u32(1000), u32(0),
		u32(0x00010000), u16(0x0100), make([]byte, 10),
		unityMatrix, make([]byte, 24), u32(2))

	tkhd := fullbox("tkhd", 0, 3,
		u32(0), u32(0), u32(1), u32(0), u32(0),
		make([]byte, 8), u16(0), u16(0), u16(0), u16(0),
		unityMatrix, u32(uint32(vi.Width)<<16), u32(uint32(vi.Height)<<16))

	mdhd := fullbox("mdhd", 0, 0, u32(0), u32(0), u32(fmp4Timescale), u32(0), u16(0x55c4), u16(0))
	hdlr := fullbox("hdlr", 0, 0, u32(0), []byte("vide"), make([]byte, 12), []byte("VideoHandler\x00"))

	var cfg []byte
	entry := "avc1"
	if codec == codecH265 {
		entry = "hvc1"
		cfg = hvcC(ps, vi)
	} else {
		cfg = avcC(ps)
	}
	sampleEntry := box(entry,
		make([]byte, 6), u16(1), // reserved, data_reference_index
		u16(0), u16(0), make([]byte, 12),
		u16(uint16(vi.Width)), u16(uint16(vi.Height)),
		u32(0x00480000), u32(0x00480000), u32(0), u16(1),
		make([]byte, 32), u16(0x0018), u16(0xffff),
		cfg)

	stbl := box("stbl",
		fullbox("stsd", 0, 0, u32(1), sampleEntry),
		fullbox("stts", 0, 0, u32(0)),
		fullbox("stsc", 0, 0, u32(0)),
		fullbox("stsz", 0, 0, u32(0), u32(0)),
		fullbox("stco", 0, 0, u32(0)))
	minf := box("minf",
		fullbox("vmhd", 0, 1, make([]byte, 8)),
		box("dinf", fullbox("dref", 0, 0, u32(1), fullbox("url ", 0, 1))),
		stbl)
	trak := box("trak", tkhd, box("mdia", mdhd, hdlr, minf))
	mvex := box("mvex", fullbox("trex", 0, 0, u32(1), u32(1), u32(0), u32(0), u32(0)))
	return append(ftyp, box("moov", mvhd, trak, mvex)...)
}

// fragment builds moof+mdat for one access unit.
// nals must not contain start codes.
func fragment(seq uint32, decodeTime uint64, duration uint32, key bool, codec string, nals [][]byte) []byte {
	var mdatPayload []byte
	for _, n := range nals {
		if isDroppedFromSample(codec, n) {
			continue
		}
		mdatPayload = append(mdatPayload, u32(uint32(len(n)))...)
		mdatPayload = append(mdatPayload, n...)
	}
	flags := uint32(0x01010000) // non-sync, depends on others
	if key {
		flags = 0x02000000
	}
	build := func(dataOffset uint32) []byte {
		trun := fullbox("trun", 0, 0x000701, u32(1), u32(dataOffset), u32(duration), u32(uint32(len(mdatPayload))), u32(flags))
		traf := box("traf",
			fullbox("tfhd", 0, 0x020000, u32(1)),
			fullbox("tfdt", 1, 0, u64(decodeTime)),
			trun)
		return box("moof", fullbox("mfhd", 0, 0, u32(seq)), traf)
	}
	moof := build(0)
	moof = build(uint32(len(moof) + 8))
	return append(moof, box("mdat", mdatPayload)...)
}
