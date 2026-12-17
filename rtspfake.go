package main

import (
	"bufio"
	"encoding/base64"
	"encoding/binary"
	"fmt"
	"io"
	"log"
	"net"
	"net/textproto"
	"strings"
	"time"
)

// fakeRTSPServer is a tiny RTSP server that loops a list of access units over
// TCP-interleaved RTP. It is used by tests and by -mock mode so the full live
// pipeline (RTSP -> depacketizer -> fMP4 -> browser) can be exercised without
// a camera.
type fakeRTSPServer struct {
	ln     net.Listener
	codec  string
	aus    [][][]byte // access units -> NAL units
	ps     paramSets
	fps    int
	mtu    int
	useAgg bool // send leading parameter sets as STAP-A / AP
	inSDP  bool // advertise parameter sets in SDP
}

func newFakeRTSPServer(addr, codec string, aus [][][]byte, fps int) (*fakeRTSPServer, error) {
	ln, err := net.Listen("tcp", addr)
	if err != nil {
		return nil, err
	}
	s := &fakeRTSPServer{ln: ln, codec: codec, aus: aus, fps: fps, mtu: 1200, useAgg: true, inSDP: true}
	for _, au := range aus {
		for _, n := range au {
			switch nalType(codec, n) {
			case 7, 33:
				if s.ps.sps == nil {
					s.ps.sps = n
				}
			case 8, 34:
				if s.ps.pps == nil {
					s.ps.pps = n
				}
			case 32:
				if codec == codecH265 && s.ps.vps == nil {
					s.ps.vps = n
				}
			}
		}
	}
	go s.serve()
	return s, nil
}

func (s *fakeRTSPServer) Addr() string { return s.ln.Addr().String() }
func (s *fakeRTSPServer) Close() error { return s.ln.Close() }

func (s *fakeRTSPServer) serve() {
	for {
		c, err := s.ln.Accept()
		if err != nil {
			return
		}
		go s.handle(c)
	}
}

func (s *fakeRTSPServer) sdp() string {
	enc := base64.StdEncoding.EncodeToString
	var fmtp string
	if s.codec == codecH265 {
		fmtp = "a=rtpmap:96 H265/90000\r\n"
		if s.inSDP {
			fmtp += fmt.Sprintf("a=fmtp:96 sprop-vps=%s;sprop-sps=%s;sprop-pps=%s\r\n", enc(s.ps.vps), enc(s.ps.sps), enc(s.ps.pps))
		}
	} else {
		fmtp = "a=rtpmap:96 H264/90000\r\n"
		if s.inSDP {
			fmtp += fmt.Sprintf("a=fmtp:96 packetization-mode=1;sprop-parameter-sets=%s,%s\r\n", enc(s.ps.sps), enc(s.ps.pps))
		}
	}
	return "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=fake\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\n" + fmtp + "a=control:track1\r\n"
}

func (s *fakeRTSPServer) handle(c net.Conn) {
	defer c.Close()
	br := bufio.NewReader(c)
	tp := textproto.NewReader(br)
	stop := make(chan struct{})
	defer close(stop)
	writes := make(chan []byte, 256)
	go func() {
		for {
			select {
			case b := <-writes:
				if _, err := c.Write(b); err != nil {
					return
				}
			case <-stop:
				return
			}
		}
	}()
	playing := false
	for {
		line, err := tp.ReadLine()
		if err != nil {
			return
		}
		hdr, err := tp.ReadMIMEHeader()
		if err != nil && err != io.EOF {
			return
		}
		f := strings.Fields(line)
		if len(f) < 2 {
			return
		}
		method, url := f[0], f[1]
		resp := fmt.Sprintf("RTSP/1.0 200 OK\r\nCSeq: %s\r\n", hdr.Get("CSeq"))
		switch method {
		case "OPTIONS", "GET_PARAMETER":
			resp += "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN, GET_PARAMETER\r\n\r\n"
		case "DESCRIBE":
			body := s.sdp()
			base := url
			if !strings.HasSuffix(base, "/") {
				base += "/"
			}
			resp += fmt.Sprintf("Content-Base: %s\r\nContent-Type: application/sdp\r\nContent-Length: %d\r\n\r\n%s", base, len(body), body)
		case "SETUP":
			resp += "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\nSession: 1A2B3C4D;timeout=60\r\n\r\n"
		case "PLAY":
			resp += "Session: 1A2B3C4D\r\n\r\n"
			if hdr.Get("Session") != "1A2B3C4D" {
				resp = fmt.Sprintf("RTSP/1.0 454 Session Not Found\r\nCSeq: %s\r\n\r\n", hdr.Get("CSeq"))
			} else if !playing {
				playing = true
				go s.stream(writes, stop)
			}
		case "TEARDOWN":
			resp += "\r\n"
			writes <- []byte(resp)
			time.Sleep(50 * time.Millisecond)
			return
		default:
			resp = fmt.Sprintf("RTSP/1.0 405 Method Not Allowed\r\nCSeq: %s\r\n\r\n", hdr.Get("CSeq"))
		}
		select {
		case writes <- []byte(resp):
		case <-stop:
			return
		}
	}
}

func (s *fakeRTSPServer) stream(writes chan<- []byte, stop <-chan struct{}) {
	var seq uint16 = 1000
	ts := uint32(12345)
	step := uint32(90000 / s.fps)
	tick := time.NewTicker(time.Second / time.Duration(s.fps))
	defer tick.Stop()
	for i := 0; ; i++ {
		au := s.aus[i%len(s.aus)]
		for _, pl := range packetize(s.codec, au, s.mtu, s.useAgg) {
			pkt := make([]byte, 12, 12+len(pl.payload))
			pkt[0] = 0x80
			pkt[1] = 96
			if pl.marker {
				pkt[1] |= 0x80
			}
			binary.BigEndian.PutUint16(pkt[2:], seq)
			binary.BigEndian.PutUint32(pkt[4:], ts)
			binary.BigEndian.PutUint32(pkt[8:], 0xC0FFEE)
			pkt = append(pkt, pl.payload...)
			frame := make([]byte, 4, 4+len(pkt))
			frame[0] = '$'
			frame[1] = 0
			binary.BigEndian.PutUint16(frame[2:], uint16(len(pkt)))
			frame = append(frame, pkt...)
			seq++
			select {
			case writes <- frame:
			case <-stop:
				return
			}
		}
		ts += step
		select {
		case <-tick.C:
		case <-stop:
			return
		}
	}
}

type rtpPayload struct {
	payload []byte
	marker  bool
}

// packetize splits one access unit into RTP payloads (RFC 6184 / RFC 7798).
func packetize(codec string, au [][]byte, mtu int, useAgg bool) []rtpPayload {
	var out []rtpPayload
	i := 0
	if useAgg {
		// Aggregate leading parameter sets.
		var agg [][]byte
		for i < len(au) && isParamSet(codec, au[i]) {
			agg = append(agg, au[i])
			i++
		}
		if len(agg) >= 2 {
			var p []byte
			if codec == codecH265 {
				p = []byte{48 << 1, 1}
			} else {
				p = []byte{24 | (agg[0][0] & 0x60)}
			}
			for _, n := range agg {
				p = append(p, byte(len(n)>>8), byte(len(n)))
				p = append(p, n...)
			}
			out = append(out, rtpPayload{payload: p})
		} else {
			i = 0
		}
	}
	for ; i < len(au); i++ {
		n := au[i]
		if len(n) <= mtu {
			out = append(out, rtpPayload{payload: n})
			continue
		}
		if codec == codecH265 {
			typ := (n[0] >> 1) & 0x3f
			h0 := n[0]&0x81 | 49<<1
			h1 := n[1]
			data := n[2:]
			first := true
			for len(data) > 0 {
				k := min(len(data), mtu)
				fu := typ
				if first {
					fu |= 0x80
				}
				if k == len(data) {
					fu |= 0x40
				}
				p := append([]byte{h0, h1, fu}, data[:k]...)
				out = append(out, rtpPayload{payload: p})
				data = data[k:]
				first = false
			}
		} else {
			ind := n[0]&0xe0 | 28
			typ := n[0] & 0x1f
			data := n[1:]
			first := true
			for len(data) > 0 {
				k := min(len(data), mtu)
				fu := typ
				if first {
					fu |= 0x80
				}
				if k == len(data) {
					fu |= 0x40
				}
				p := append([]byte{ind, fu}, data[:k]...)
				out = append(out, rtpPayload{payload: p})
				data = data[k:]
				first = false
			}
		}
	}
	if len(out) > 0 {
		out[len(out)-1].marker = true
	}
	return out
}

// splitAccessUnits groups an Annex-B elementary stream into access units,
// starting a new unit at each AUD (H.264 type 9 / H.265 type 35).
func splitAccessUnits(codec string, stream []byte) [][][]byte {
	var aus [][][]byte
	var cur [][]byte
	for _, n := range splitAnnexB(stream) {
		t := nalType(codec, n)
		if (codec == codecH264 && t == 9) || (codec == codecH265 && t == 35) {
			if len(cur) > 0 {
				aus = append(aus, cur)
			}
			cur = nil
			continue
		}
		cur = append(cur, n)
	}
	if len(cur) > 0 {
		aus = append(aus, cur)
	}
	if len(aus) == 0 {
		log.Printf("fake rtsp: no access units found")
	}
	return aus
}
