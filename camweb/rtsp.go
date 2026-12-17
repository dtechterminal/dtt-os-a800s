package main

import (
	"bufio"
	"context"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"net/textproto"
	"strconv"
	"strings"
	"sync"
	"time"
)

// rtspStream describes the video track found via DESCRIBE.
type rtspStream struct {
	codec   string
	pt      uint8
	control string
	ps      paramSets
}

type rtspClient struct {
	conn    net.Conn
	br      *bufio.Reader
	wmu     sync.Mutex
	cseq    int
	session string
	url     string
}

type rtspResponse struct {
	status int
	header textproto.MIMEHeader
	body   []byte
}

func dialRTSP(ctx context.Context, url string) (*rtspClient, error) {
	host := strings.TrimPrefix(url, "rtsp://")
	if i := strings.IndexByte(host, '/'); i >= 0 {
		host = host[:i]
	}
	if !strings.Contains(host, ":") {
		host += ":554"
	}
	var d net.Dialer
	dctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	conn, err := d.DialContext(dctx, "tcp", host)
	if err != nil {
		return nil, err
	}
	return &rtspClient{conn: conn, br: bufio.NewReaderSize(conn, 64<<10), url: url}, nil
}

func (c *rtspClient) Close() error { return c.conn.Close() }

func (c *rtspClient) send(method, url string, extra map[string]string) error {
	c.wmu.Lock()
	defer c.wmu.Unlock()
	c.cseq++
	var b strings.Builder
	fmt.Fprintf(&b, "%s %s RTSP/1.0\r\nCSeq: %d\r\nUser-Agent: camweb\r\n", method, url, c.cseq)
	if c.session != "" {
		fmt.Fprintf(&b, "Session: %s\r\n", c.session)
	}
	for k, v := range extra {
		fmt.Fprintf(&b, "%s: %s\r\n", k, v)
	}
	b.WriteString("\r\n")
	c.conn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	_, err := io.WriteString(c.conn, b.String())
	return err
}

// readResponse reads one RTSP response, discarding any interleaved packets
// that arrive before it.
func (c *rtspClient) readResponse() (*rtspResponse, error) {
	for {
		b, err := c.br.Peek(1)
		if err != nil {
			return nil, err
		}
		if b[0] == '$' {
			if _, _, err := c.readInterleaved(); err != nil {
				return nil, err
			}
			continue
		}
		return c.readResponseText()
	}
}

func (c *rtspClient) readResponseText() (*rtspResponse, error) {
	tp := textproto.NewReader(c.br)
	line, err := tp.ReadLine()
	if err != nil {
		return nil, err
	}
	parts := strings.SplitN(line, " ", 3)
	if len(parts) < 2 || !strings.HasPrefix(parts[0], "RTSP/") {
		return nil, fmt.Errorf("bad RTSP status line %q", line)
	}
	status, _ := strconv.Atoi(parts[1])
	hdr, err := tp.ReadMIMEHeader()
	if err != nil && !errors.Is(err, io.EOF) {
		return nil, err
	}
	resp := &rtspResponse{status: status, header: hdr}
	if n, _ := strconv.Atoi(hdr.Get("Content-Length")); n > 0 {
		if n > 1<<20 {
			return nil, errors.New("RTSP body too large")
		}
		resp.body = make([]byte, n)
		if _, err := io.ReadFull(c.br, resp.body); err != nil {
			return nil, err
		}
	}
	return resp, nil
}

func (c *rtspClient) readInterleaved() (byte, []byte, error) {
	var h [4]byte
	if _, err := io.ReadFull(c.br, h[:]); err != nil {
		return 0, nil, err
	}
	n := int(binary.BigEndian.Uint16(h[2:]))
	buf := make([]byte, n)
	if _, err := io.ReadFull(c.br, buf); err != nil {
		return 0, nil, err
	}
	return h[1], buf, nil
}

func (c *rtspClient) do(method, url string, extra map[string]string) (*rtspResponse, error) {
	if err := c.send(method, url, extra); err != nil {
		return nil, err
	}
	c.conn.SetReadDeadline(time.Now().Add(8 * time.Second))
	resp, err := c.readResponse()
	if err != nil {
		return nil, fmt.Errorf("%s: %w", method, err)
	}
	if resp.status != 200 {
		return resp, fmt.Errorf("%s: RTSP status %d", method, resp.status)
	}
	return resp, nil
}

// parseSDP finds the first H.264/H.265 video track.
func parseSDP(sdp string) (rtspStream, error) {
	var st rtspStream
	inVideo := false
	found := false
	for _, raw := range strings.Split(sdp, "\n") {
		line := strings.TrimSpace(raw)
		switch {
		case strings.HasPrefix(line, "m="):
			if found {
				return st, nil
			}
			inVideo = strings.HasPrefix(line, "m=video")
			if inVideo {
				f := strings.Fields(line)
				if len(f) >= 4 {
					pt, _ := strconv.Atoi(f[3])
					st.pt = uint8(pt)
				}
			}
		case !inVideo:
			continue
		case strings.HasPrefix(line, "a=rtpmap:"):
			v := strings.ToUpper(line)
			if strings.Contains(v, "H265") || strings.Contains(v, "HEVC") {
				st.codec, found = codecH265, true
			} else if strings.Contains(v, "H264") {
				st.codec, found = codecH264, true
			}
		case strings.HasPrefix(line, "a=control:"):
			st.control = strings.TrimPrefix(line, "a=control:")
		case strings.HasPrefix(line, "a=fmtp:"):
			parseFmtp(line, &st)
		}
	}
	if !found {
		return st, errors.New("no H.264/H.265 video track in SDP")
	}
	return st, nil
}

func parseFmtp(line string, st *rtspStream) {
	if i := strings.IndexByte(line, ' '); i >= 0 {
		line = line[i+1:]
	}
	dec := func(s string) []byte {
		b, err := base64.StdEncoding.DecodeString(strings.TrimSpace(s))
		if err != nil {
			b, _ = base64.RawStdEncoding.DecodeString(strings.TrimRight(strings.TrimSpace(s), "="))
		}
		return b
	}
	for _, kv := range strings.Split(line, ";") {
		k, v, ok := strings.Cut(strings.TrimSpace(kv), "=")
		if !ok {
			continue
		}
		switch strings.ToLower(k) {
		case "sprop-parameter-sets":
			for _, p := range strings.Split(v, ",") {
				n := dec(p)
				switch h264NalType(n) {
				case 7:
					st.ps.sps = n
				case 8:
					st.ps.pps = n
				}
			}
		case "sprop-vps":
			st.ps.vps = dec(v)
		case "sprop-sps":
			st.ps.sps = dec(v)
		case "sprop-pps":
			st.ps.pps = dec(v)
		}
	}
}

func resolveControl(base, control string) string {
	switch {
	case control == "" || control == "*":
		return base
	case strings.HasPrefix(control, "rtsp://"):
		return control
	case strings.HasSuffix(base, "/"):
		return base + control
	default:
		return base + "/" + control
	}
}

// runRTSP connects to url and delivers access units until ctx is cancelled or
// the stream fails. onStream is called once the track is known.
func runRTSP(ctx context.Context, url string, onStream func(rtspStream), onAU func(*accessUnit, paramSets) error) error {
	c, err := dialRTSP(ctx, url)
	if err != nil {
		return err
	}
	defer c.Close()
	stop := context.AfterFunc(ctx, func() { c.conn.Close() })
	defer stop()

	if _, err := c.do("OPTIONS", url, nil); err != nil {
		return err
	}
	resp, err := c.do("DESCRIBE", url, map[string]string{"Accept": "application/sdp"})
	if err != nil {
		return err
	}
	st, err := parseSDP(string(resp.body))
	if err != nil {
		return err
	}
	base := resp.header.Get("Content-Base")
	if base == "" {
		base = resp.header.Get("Content-Location")
	}
	if base == "" {
		base = url
	}
	setupURL := resolveControl(base, st.control)
	resp, err = c.do("SETUP", setupURL, map[string]string{"Transport": "RTP/AVP/TCP;unicast;interleaved=0-1"})
	if err != nil {
		return err
	}
	sess := resp.header.Get("Session")
	if i := strings.IndexByte(sess, ';'); i >= 0 {
		sess = sess[:i]
	}
	c.session = strings.TrimSpace(sess)
	if _, err := c.do("PLAY", base, map[string]string{"Range": "npt=0.000-"}); err != nil {
		return err
	}
	onStream(st)

	// Keepalive: live555 drops sessions without client activity (~65 s).
	go func() {
		t := time.NewTicker(20 * time.Second)
		defer t.Stop()
		for {
			select {
			case <-ctx.Done():
				c.send("TEARDOWN", base, nil)
				return
			case <-t.C:
				if err := c.send("GET_PARAMETER", base, nil); err != nil {
					return
				}
			}
		}
	}()

	dp := newDepacketizer(st.codec, st.ps)
	for {
		c.conn.SetReadDeadline(time.Now().Add(10 * time.Second))
		b, err := c.br.Peek(1)
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		if b[0] != '$' {
			if _, err := c.readResponseText(); err != nil {
				return err
			}
			continue
		}
		ch, pkt, err := c.readInterleaved()
		if err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return err
		}
		if ch != 0 {
			continue // RTCP
		}
		p, err := parseRTP(pkt)
		if err != nil || (st.pt != 0 && p.pt != st.pt) {
			continue
		}
		for _, au := range dp.push(p) {
			if err := onAU(au, dp.ps); err != nil {
				return err
			}
		}
	}
}
