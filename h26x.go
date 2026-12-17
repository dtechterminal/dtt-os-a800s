package main

import (
	"errors"
	"fmt"
	"strings"
)

// Codec identifiers used across the RTSP client, muxer and API.
const (
	codecH264 = "h264"
	codecH265 = "h265"
)

// splitAnnexB splits an Annex-B byte stream into NAL units (start codes removed).
func splitAnnexB(b []byte) [][]byte {
	var out [][]byte
	start := -1
	i := 0
	for i+2 < len(b) {
		if b[i] == 0 && b[i+1] == 0 && b[i+2] == 1 {
			if start >= 0 {
				end := i
				if end > start && b[end-1] == 0 {
					end--
				}
				if end > start {
					out = append(out, b[start:end])
				}
			}
			i += 3
			start = i
			continue
		}
		i++
	}
	if start >= 0 && start < len(b) {
		out = append(out, b[start:])
	}
	return out
}

// removeEPB strips emulation-prevention bytes (00 00 03 -> 00 00).
func removeEPB(b []byte) []byte {
	out := make([]byte, 0, len(b))
	zeros := 0
	for _, c := range b {
		if zeros >= 2 && c == 3 {
			zeros = 0
			continue
		}
		out = append(out, c)
		if c == 0 {
			zeros++
		} else {
			zeros = 0
		}
	}
	return out
}

var errBits = errors.New("bitstream truncated")

type bitReader struct {
	b   []byte
	pos int // bit position
	err error
}

func (r *bitReader) u(n int) uint32 {
	var v uint32
	for i := 0; i < n; i++ {
		if r.pos>>3 >= len(r.b) {
			r.err = errBits
			return 0
		}
		bit := (r.b[r.pos>>3] >> (7 - uint(r.pos&7))) & 1
		v = v<<1 | uint32(bit)
		r.pos++
	}
	return v
}

func (r *bitReader) skip(n int) { r.pos += n }

func (r *bitReader) ue() uint32 {
	zeros := 0
	for r.u(1) == 0 {
		if r.err != nil || zeros > 31 {
			r.err = errBits
			return 0
		}
		zeros++
	}
	if zeros == 0 {
		return 0
	}
	return (1<<uint(zeros) - 1) + r.u(zeros)
}

func (r *bitReader) se() int32 {
	v := r.ue()
	if v&1 == 1 {
		return int32((v + 1) / 2)
	}
	return -int32(v / 2)
}

// h264NalType / h265NalType return the NAL unit type.
func h264NalType(n []byte) int {
	if len(n) == 0 {
		return -1
	}
	return int(n[0] & 0x1f)
}

func h265NalType(n []byte) int {
	if len(n) < 2 {
		return -1
	}
	return int(n[0]>>1) & 0x3f
}

func nalType(codec string, n []byte) int {
	if codec == codecH265 {
		return h265NalType(n)
	}
	return h264NalType(n)
}

// isParamSet reports whether the NAL is a VPS/SPS/PPS.
func isParamSet(codec string, n []byte) bool {
	t := nalType(codec, n)
	if codec == codecH265 {
		return t == 32 || t == 33 || t == 34
	}
	return t == 7 || t == 8
}

// isKeyNAL reports whether the NAL starts a random access point.
func isKeyNAL(codec string, n []byte) bool {
	t := nalType(codec, n)
	if codec == codecH265 {
		return t >= 16 && t <= 21
	}
	return t == 5
}

// isDroppedFromSample reports NALs that should not be carried in MP4 samples
// (parameter sets live in avcC/hvcC; AUDs are redundant).
func isDroppedFromSample(codec string, n []byte) bool {
	t := nalType(codec, n)
	if codec == codecH265 {
		return t == 32 || t == 33 || t == 34 || t == 35
	}
	return t == 7 || t == 8 || t == 9
}

// videoInfo is what the muxer needs from the SPS.
type videoInfo struct {
	Codec  string // "avc1.xxxxxx" / "hvc1...."
	Width  int
	Height int

	// H.265 only
	ptl          []byte // 12 bytes general profile_tier_level
	chromaFormat int
	bitDepthY    int
	bitDepthC    int
}

// parseH264SPS extracts dimensions and the RFC 6381 codec string.
func parseH264SPS(sps []byte) (videoInfo, error) {
	if len(sps) < 4 {
		return videoInfo{}, errBits
	}
	rb := removeEPB(sps[1:])
	r := &bitReader{b: rb}
	profile := r.u(8)
	constraint := r.u(8)
	level := r.u(8)
	r.ue() // sps id
	chroma := uint32(1)
	switch profile {
	case 100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135:
		chroma = r.ue()
		if chroma == 3 {
			r.u(1)
		}
		r.ue() // bit depth luma
		r.ue() // bit depth chroma
		r.u(1)
		if r.u(1) == 1 { // seq_scaling_matrix_present
			n := 8
			if chroma == 3 {
				n = 12
			}
			for i := 0; i < n; i++ {
				if r.u(1) == 1 {
					size := 16
					if i >= 6 {
						size = 64
					}
					last, next := int32(8), int32(8)
					for j := 0; j < size; j++ {
						if next != 0 {
							delta := r.se()
							next = (last + delta + 256) % 256
						}
						if next != 0 {
							last = next
						}
					}
				}
			}
		}
	}
	r.ue() // log2_max_frame_num
	poc := r.ue()
	switch poc {
	case 0:
		r.ue()
	case 1:
		r.u(1)
		r.se()
		r.se()
		n := r.ue()
		for i := uint32(0); i < n && r.err == nil; i++ {
			r.se()
		}
	}
	r.ue() // max_num_ref_frames
	r.u(1)
	wMbs := r.ue() + 1
	hMap := r.ue() + 1
	frameMbsOnly := r.u(1)
	if frameMbsOnly == 0 {
		r.u(1)
	}
	r.u(1)
	var cl, cr, ct, cb uint32
	if r.u(1) == 1 {
		cl, cr, ct, cb = r.ue(), r.ue(), r.ue(), r.ue()
	}
	if r.err != nil {
		return videoInfo{}, r.err
	}
	cropX, cropY := uint32(1), uint32(2-frameMbsOnly)
	if chroma == 1 || chroma == 2 {
		cropX = 2
	}
	if chroma == 1 {
		cropY *= 2
	}
	if chroma == 0 {
		cropX, cropY = 1, 2-frameMbsOnly
	}
	w := int(wMbs*16 - (cl+cr)*cropX)
	h := int((2-frameMbsOnly)*hMap*16 - (ct+cb)*cropY)
	return videoInfo{
		Codec:  fmt.Sprintf("avc1.%02x%02x%02x", profile, constraint, level),
		Width:  w,
		Height: h,
	}, nil
}

// parseH265SPS extracts dimensions, profile/tier/level and the codec string.
func parseH265SPS(sps []byte) (videoInfo, error) {
	if len(sps) < 16 {
		return videoInfo{}, errBits
	}
	rb := removeEPB(sps[2:])
	if len(rb) < 13 {
		return videoInfo{}, errBits
	}
	r := &bitReader{b: rb}
	r.u(4) // vps id
	maxSub := int(r.u(3))
	r.u(1)
	ptlStart := r.pos / 8 // byte aligned: 8 bits consumed
	space := r.u(2)
	tier := r.u(1)
	profile := r.u(5)
	compat := r.u(32)
	var cons [6]byte
	for i := range cons {
		cons[i] = byte(r.u(8))
	}
	level := r.u(8)
	ptl := append([]byte(nil), rb[ptlStart:ptlStart+12]...)
	subProfile := make([]bool, maxSub)
	subLevel := make([]bool, maxSub)
	for i := 0; i < maxSub; i++ {
		subProfile[i] = r.u(1) == 1
		subLevel[i] = r.u(1) == 1
	}
	if maxSub > 0 {
		for i := maxSub; i < 8; i++ {
			r.u(2)
		}
	}
	for i := 0; i < maxSub; i++ {
		if subProfile[i] {
			r.skip(88)
		}
		if subLevel[i] {
			r.skip(8)
		}
	}
	r.ue() // sps id
	chroma := r.ue()
	if chroma == 3 {
		r.u(1)
	}
	w := r.ue()
	h := r.ue()
	if r.u(1) == 1 { // conformance window
		subW, subH := uint32(1), uint32(1)
		if chroma == 1 || chroma == 2 {
			subW = 2
		}
		if chroma == 1 {
			subH = 2
		}
		l, rr, t, b := r.ue(), r.ue(), r.ue(), r.ue()
		w -= subW * (l + rr)
		h -= subH * (t + b)
	}
	bdY := r.ue() + 8
	bdC := r.ue() + 8
	if r.err != nil {
		return videoInfo{}, r.err
	}

	var sb strings.Builder
	sb.WriteString("hvc1.")
	if space > 0 {
		sb.WriteByte("ABC"[space-1])
	}
	fmt.Fprintf(&sb, "%d.", profile)
	var rev uint32
	for i := 0; i < 32; i++ {
		if compat&(1<<uint(i)) != 0 {
			rev |= 1 << uint(31-i)
		}
	}
	fmt.Fprintf(&sb, "%X.", rev)
	if tier == 1 {
		sb.WriteByte('H')
	} else {
		sb.WriteByte('L')
	}
	fmt.Fprintf(&sb, "%d", level)
	last := -1
	for i := range cons {
		if cons[i] != 0 {
			last = i
		}
	}
	for i := 0; i <= last; i++ {
		fmt.Fprintf(&sb, ".%X", cons[i])
	}
	return videoInfo{
		Codec:        sb.String(),
		Width:        int(w),
		Height:       int(h),
		ptl:          ptl,
		chromaFormat: int(chroma),
		bitDepthY:    int(bdY),
		bitDepthC:    int(bdC),
	}, nil
}
