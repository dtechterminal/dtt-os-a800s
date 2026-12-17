package main

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"log"
	"net/http"
	"sync"
	"time"
)

// Live view: RTSP from the camera is remuxed into fragmented MP4 and streamed
// to the browser as a sequence of messages: [kind u8][len u32][payload].
//
//	kind 1: JSON metadata {"codec":"avc1.640033","width":..,"height":..}
//	kind 2: MP4 init segment (ftyp+moov)
//	kind 3: MP4 media fragment (moof+mdat), one non-key access unit
//	kind 4: JSON error {"error":"..."}
//	kind 5: MP4 media fragment for a keyframe (lets clients resync)
const (
	liveMeta    = 1
	liveInit    = 2
	liveFrag    = 3
	liveError   = 4
	liveKeyFrag = 5
)

type liveManager struct {
	dev        Device
	control    bool // send "rtsp 1"/"rtsp 0" to cardv
	maxViewers int

	mu      sync.Mutex
	viewers int
	off     *time.Timer
}

var errTooManyViewers = errors.New("too many live viewers")

func (m *liveManager) acquire() (func(), error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.viewers >= m.maxViewers {
		return nil, errTooManyViewers
	}
	if m.off != nil {
		m.off.Stop()
		m.off = nil
	}
	if m.viewers == 0 && m.control {
		if err := m.dev.Fifo("rtsp 1"); err != nil {
			log.Printf("live: enabling rtsp: %v", err)
		}
	}
	m.viewers++
	var once sync.Once
	return func() {
		once.Do(func() {
			m.mu.Lock()
			defer m.mu.Unlock()
			m.viewers--
			if m.viewers == 0 && m.control {
				m.off = time.AfterFunc(20*time.Second, func() {
					m.mu.Lock()
					defer m.mu.Unlock()
					if m.viewers == 0 {
						m.dev.Fifo("rtsp 0")
					}
				})
			}
		})
	}, nil
}

type liveWriter struct {
	w     http.ResponseWriter
	f     http.Flusher
	wrote bool
}

func (lw *liveWriter) send(kind byte, payload []byte) error {
	if !lw.wrote {
		h := lw.w.Header()
		h.Set("Content-Type", "application/octet-stream")
		h.Set("Cache-Control", "no-store")
		h.Set("X-Accel-Buffering", "no")
		lw.wrote = true
	}
	var hdr [5]byte
	hdr[0] = kind
	binary.BigEndian.PutUint32(hdr[1:], uint32(len(payload)))
	if _, err := lw.w.Write(hdr[:]); err != nil {
		return err
	}
	if _, err := lw.w.Write(payload); err != nil {
		return err
	}
	lw.f.Flush()
	return nil
}

// liveMuxer converts access units into fMP4 messages.
type liveMuxer struct {
	codec   string
	ps      paramSets
	started bool
	seq     uint32
	dts     uint64
	lastTS  uint32
	lastDur uint32
}

func (m *liveMuxer) handle(au *accessUnit, ps paramSets, send func(byte, []byte) error) error {
	if au.key && (!m.started || !ps.equal(m.ps)) {
		vi, err := videoInfoFor(m.codec, ps)
		if err != nil {
			return nil // wait for usable parameter sets
		}
		meta, _ := json.Marshal(map[string]any{"codec": vi.Codec, "width": vi.Width, "height": vi.Height, "format": m.codec})
		if err := send(liveMeta, meta); err != nil {
			return err
		}
		if err := send(liveInit, initSegment(m.codec, ps, vi)); err != nil {
			return err
		}
		m.ps = ps
		m.started = true
		m.dts = 0
		m.lastTS = au.ts
		m.seq = 1
		if m.lastDur == 0 {
			m.lastDur = 3000
		}
	}
	if !m.started {
		return nil
	}
	delta := au.ts - m.lastTS
	if int32(delta) < 0 || delta > 2*fmp4Timescale {
		delta = m.lastDur // discontinuity: keep the timeline monotonic
	}
	if delta > 0 {
		m.lastDur = delta
	}
	m.dts += uint64(delta)
	m.lastTS = au.ts
	frag := fragment(m.seq, m.dts, m.lastDur, au.key, m.codec, au.nals)
	m.seq++
	if au.key {
		return send(liveKeyFrag, frag)
	}
	return send(liveFrag, frag)
}

func (s *server) handleLive(w http.ResponseWriter, r *http.Request) {
	cam := r.URL.Query().Get("cam")
	if cam != "rear" {
		cam = "front"
	}
	f, ok := w.(http.Flusher)
	if !ok {
		http.Error(w, "streaming unsupported", http.StatusInternalServerError)
		return
	}
	release, err := s.live.acquire()
	if err != nil {
		http.Error(w, err.Error(), http.StatusServiceUnavailable)
		return
	}
	defer release()

	lw := &liveWriter{w: w, f: f}
	url := s.dev.RTSPURL(cam)
	ctx := r.Context()
	var lastErr error
	for attempt := 0; attempt < 4 && ctx.Err() == nil; attempt++ {
		if attempt > 0 {
			select {
			case <-time.After(time.Second):
			case <-ctx.Done():
				return
			}
		}
		mux := &liveMuxer{}
		lastErr = runRTSP(ctx, url,
			func(st rtspStream) { mux.codec = st.codec },
			func(au *accessUnit, ps paramSets) error { return mux.handle(au, ps, lw.send) })
		if lastErr == nil || lw.wrote {
			break // stream ended after delivering data; let the client reconnect
		}
	}
	if lastErr != nil && ctx.Err() == nil {
		log.Printf("live %s: %v", cam, lastErr)
		if lw.wrote {
			msg, _ := json.Marshal(map[string]string{"error": lastErr.Error()})
			lw.send(liveError, msg)
			return
		}
		http.Error(w, "live stream unavailable: "+lastErr.Error(), http.StatusBadGateway)
	}
}
