package main

import (
	"encoding/binary"
	"errors"
)

type rtpPacket struct {
	marker  bool
	pt      uint8
	seq     uint16
	ts      uint32
	payload []byte
}

func parseRTP(b []byte) (rtpPacket, error) {
	if len(b) < 12 || b[0]>>6 != 2 {
		return rtpPacket{}, errors.New("not an RTP v2 packet")
	}
	cc := int(b[0] & 0x0f)
	off := 12 + 4*cc
	if b[0]&0x10 != 0 { // extension
		if len(b) < off+4 {
			return rtpPacket{}, errors.New("short RTP extension")
		}
		off += 4 + 4*int(binary.BigEndian.Uint16(b[off+2:]))
	}
	end := len(b)
	if b[0]&0x20 != 0 && end > 0 { // padding
		end -= int(b[end-1])
	}
	if off > end {
		return rtpPacket{}, errors.New("short RTP packet")
	}
	return rtpPacket{
		marker:  b[1]&0x80 != 0,
		pt:      b[1] & 0x7f,
		seq:     binary.BigEndian.Uint16(b[2:]),
		ts:      binary.BigEndian.Uint32(b[4:]),
		payload: b[off:end],
	}, nil
}

// accessUnit is one decoded-order video frame.
type accessUnit struct {
	ts   uint32
	key  bool
	nals [][]byte
}

// depacketizer turns RTP packets (RFC 6184 / RFC 7798) into access units and
// tracks the current parameter sets.
type depacketizer struct {
	codec   string
	ps      paramSets
	fu      []byte
	cur     [][]byte
	curTS   uint32
	haveCur bool
	lastSeq uint16
	haveSeq bool
	corrupt bool
	needKey bool
}

func newDepacketizer(codec string, ps paramSets) *depacketizer {
	return &depacketizer{codec: codec, ps: ps, needKey: true}
}

// push consumes one RTP packet and returns any completed access units.
func (d *depacketizer) push(p rtpPacket) []*accessUnit {
	if d.haveSeq && p.seq != d.lastSeq+1 {
		d.fu = nil
		d.corrupt = true
	}
	d.lastSeq, d.haveSeq = p.seq, true

	var out []*accessUnit
	if d.haveCur && p.ts != d.curTS {
		if au := d.flush(); au != nil {
			out = append(out, au)
		}
	}
	d.curTS, d.haveCur = p.ts, true
	if d.codec == codecH265 {
		d.pushH265(p.payload)
	} else {
		d.pushH264(p.payload)
	}
	if p.marker {
		if au := d.flush(); au != nil {
			out = append(out, au)
		}
	}
	return out
}

func (d *depacketizer) addNAL(n []byte) {
	if len(n) == 0 {
		return
	}
	c := append([]byte(nil), n...)
	d.cur = append(d.cur, c)
}

func (d *depacketizer) pushH264(p []byte) {
	if len(p) < 1 {
		return
	}
	switch t := p[0] & 0x1f; {
	case t >= 1 && t <= 23:
		d.addNAL(p)
	case t == 24: // STAP-A
		p = p[1:]
		for len(p) >= 2 {
			n := int(binary.BigEndian.Uint16(p))
			if len(p) < 2+n {
				d.corrupt = true
				return
			}
			d.addNAL(p[2 : 2+n])
			p = p[2+n:]
		}
	case t == 28: // FU-A
		if len(p) < 2 {
			return
		}
		hdr := p[1]
		if hdr&0x80 != 0 {
			d.fu = append([]byte{p[0]&0xe0 | hdr&0x1f}, p[2:]...)
		} else if d.fu != nil {
			d.fu = append(d.fu, p[2:]...)
		} else {
			d.corrupt = true
			return
		}
		if hdr&0x40 != 0 && d.fu != nil {
			d.addNAL(d.fu)
			d.fu = nil
		}
	}
}

func (d *depacketizer) pushH265(p []byte) {
	if len(p) < 2 {
		return
	}
	switch t := (p[0] >> 1) & 0x3f; {
	case t < 48:
		d.addNAL(p)
	case t == 48: // aggregation packet
		p = p[2:]
		for len(p) >= 2 {
			n := int(binary.BigEndian.Uint16(p))
			if len(p) < 2+n {
				d.corrupt = true
				return
			}
			d.addNAL(p[2 : 2+n])
			p = p[2+n:]
		}
	case t == 49: // fragmentation unit
		if len(p) < 3 {
			return
		}
		hdr := p[2]
		if hdr&0x80 != 0 {
			d.fu = append([]byte{p[0]&0x81 | (hdr&0x3f)<<1, p[1]}, p[3:]...)
		} else if d.fu != nil {
			d.fu = append(d.fu, p[3:]...)
		} else {
			d.corrupt = true
			return
		}
		if hdr&0x40 != 0 && d.fu != nil {
			d.addNAL(d.fu)
			d.fu = nil
		}
	}
}

func (d *depacketizer) flush() *accessUnit {
	nals := d.cur
	ts := d.curTS
	corrupt := d.corrupt
	d.cur, d.haveCur, d.corrupt = nil, false, false
	if corrupt {
		d.needKey = true
	}
	if len(nals) == 0 {
		return nil
	}
	key := false
	for _, n := range nals {
		switch {
		case isParamSet(d.codec, n):
			d.storeParam(n)
		case isKeyNAL(d.codec, n):
			key = true
		}
	}
	if corrupt {
		d.needKey = true
		return nil
	}
	if d.needKey {
		if !key || !d.ps.complete(d.codec) {
			return nil
		}
		d.needKey = false
	}
	return &accessUnit{ts: ts, key: key, nals: nals}
}

func (d *depacketizer) storeParam(n []byte) {
	t := nalType(d.codec, n)
	c := append([]byte(nil), n...)
	if d.codec == codecH265 {
		switch t {
		case 32:
			d.ps.vps = c
		case 33:
			d.ps.sps = c
		case 34:
			d.ps.pps = c
		}
		return
	}
	switch t {
	case 7:
		d.ps.sps = c
	case 8:
		d.ps.pps = c
	}
}
