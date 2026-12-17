package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func needFFmpeg(t *testing.T) {
	t.Helper()
	if _, err := exec.LookPath("ffmpeg"); err != nil {
		t.Skip("ffmpeg not installed")
	}
}

// testStream returns access units of a small ffmpeg-encoded clip.
func testStream(t *testing.T, codec string) [][][]byte {
	t.Helper()
	needFFmpeg(t)
	file := filepath.Join(t.TempDir(), "s."+codec)
	args := []string{"-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-t", "2"}
	if codec == codecH265 {
		args = append(args, "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
			"-x265-params", "aud=1:repeat-headers=1:bframes=0:keyint=25:log-level=error", "-f", "hevc", file)
	} else {
		args = append(args, "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
			"-bf", "0", "-g", "25", "-x264-params", "aud=1:repeat-headers=1", "-f", "h264", file)
	}
	if err := ffmpeg(args...); err != nil {
		t.Fatal(err)
	}
	b, err := os.ReadFile(file)
	if err != nil {
		t.Fatal(err)
	}
	aus := splitAccessUnits(codec, b)
	if len(aus) < 25 {
		t.Fatalf("only %d access units", len(aus))
	}
	return aus
}

func psFrom(codec string, aus [][][]byte) paramSets {
	var ps paramSets
	for _, n := range aus[0] {
		switch nalType(codec, n) {
		case 7, 33:
			ps.sps = n
		case 8, 34:
			ps.pps = n
		case 32:
			ps.vps = n
		}
	}
	return ps
}

func TestSPSParsing(t *testing.T) {
	for _, codec := range []string{codecH264, codecH265} {
		aus := testStream(t, codec)
		vi, err := videoInfoFor(codec, psFrom(codec, aus))
		if err != nil {
			t.Fatalf("%s: %v", codec, err)
		}
		if vi.Width != 640 || vi.Height != 360 {
			t.Errorf("%s: got %dx%d, want 640x360", codec, vi.Width, vi.Height)
		}
		prefix := map[string]string{codecH264: "avc1.", codecH265: "hvc1.1.6.L"}[codec]
		if !strings.HasPrefix(vi.Codec, prefix) {
			t.Errorf("%s: codec string %q", codec, vi.Codec)
		}
		t.Logf("%s codec=%s", codec, vi.Codec)
	}
}

func TestDepacketizerRoundTrip(t *testing.T) {
	for _, codec := range []string{codecH264, codecH265} {
		aus := testStream(t, codec)
		dp := newDepacketizer(codec, paramSets{})
		var seq uint16
		var got []*accessUnit
		for i, au := range aus {
			for _, pl := range packetize(codec, au, 300, true) { // small MTU forces FU-A / FU
				got = append(got, dp.push(rtpPacket{marker: pl.marker, seq: seq, ts: uint32(i * 3600), payload: pl.payload})...)
				seq++
			}
		}
		if len(got) != len(aus) {
			t.Fatalf("%s: got %d AUs, want %d", codec, len(got), len(aus))
		}
		for i := range aus {
			if len(got[i].nals) != len(aus[i]) {
				t.Fatalf("%s AU %d: %d NALs, want %d", codec, i, len(got[i].nals), len(aus[i]))
			}
			for j := range aus[i] {
				if !bytes.Equal(got[i].nals[j], aus[i][j]) {
					t.Fatalf("%s AU %d NAL %d differs", codec, i, j)
				}
			}
		}
		if !got[0].key {
			t.Errorf("%s: first AU not marked key", codec)
		}
	}
}

func TestDepacketizerDropsUntilKeyAfterLoss(t *testing.T) {
	aus := testStream(t, codecH264)
	dp := newDepacketizer(codecH264, paramSets{})
	var seq uint16
	var got []*accessUnit
	for i, au := range aus[:30] {
		pls := packetize(codecH264, au, 100, true)
		for k, pl := range pls {
			if i == 3 && k == 1 { // lose a packet inside frame 3
				seq++
				continue
			}
			got = append(got, dp.push(rtpPacket{marker: pl.marker, seq: seq, ts: uint32(i * 3600), payload: pl.payload})...)
			seq++
		}
	}
	// Frames 0-2 delivered, 3..24 dropped (no keyframe), 25+ delivered.
	if len(got) != 3+5 {
		t.Fatalf("got %d AUs, want 8", len(got))
	}
	if !got[3].key || got[3].ts != 25*3600 {
		t.Fatalf("expected resync at keyframe 25, got ts=%d key=%v", got[3].ts, got[3].key)
	}
}

func TestRTSPClientAgainstFakeServer(t *testing.T) {
	for _, codec := range []string{codecH264, codecH265} {
		aus := testStream(t, codec)
		srv, err := newFakeRTSPServer("127.0.0.1:0", codec, aus, 100)
		if err != nil {
			t.Fatal(err)
		}
		defer srv.Close()
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		var st rtspStream
		var got []*accessUnit
		err = runRTSP(ctx, "rtsp://"+srv.Addr()+"/liveRTSP/av4",
			func(s rtspStream) { st = s },
			func(au *accessUnit, ps paramSets) error {
				got = append(got, au)
				if len(got) == 30 {
					cancel()
				}
				return nil
			})
		cancel()
		if err != nil {
			t.Fatalf("%s: %v", codec, err)
		}
		if st.codec != codec || st.ps.sps == nil {
			t.Fatalf("%s: stream info %+v", codec, st)
		}
		if len(got) < 30 {
			t.Fatalf("%s: got %d AUs", codec, len(got))
		}
		for i := 0; i < 30; i++ {
			want := aus[i%len(aus)]
			if len(got[i].nals) != len(want) || !bytes.Equal(got[i].nals[len(want)-1], want[len(want)-1]) {
				t.Fatalf("%s: AU %d mismatch", codec, i)
			}
		}
	}
}

// TestFMP4Decodes muxes access units into fMP4 and checks ffprobe decodes
// every frame at the right size.
func TestFMP4Decodes(t *testing.T) {
	if _, err := exec.LookPath("ffprobe"); err != nil {
		t.Skip("ffprobe not installed")
	}
	for _, codec := range []string{codecH264, codecH265} {
		aus := testStream(t, codec)
		var out bytes.Buffer
		mux := &liveMuxer{codec: codec}
		ps := psFrom(codec, aus)
		frames := 0
		for i, au := range aus {
			a := &accessUnit{ts: uint32(1000 + i*3600), nals: au}
			for _, n := range au {
				if isKeyNAL(codec, n) {
					a.key = true
				}
			}
			err := mux.handle(a, ps, func(kind byte, p []byte) error {
				if kind == liveInit || kind == liveFrag || kind == liveKeyFrag {
					out.Write(p)
				}
				if kind == liveFrag || kind == liveKeyFrag {
					frames++
				}
				return nil
			})
			if err != nil {
				t.Fatal(err)
			}
		}
		file := filepath.Join(t.TempDir(), "live.mp4")
		os.WriteFile(file, out.Bytes(), 0644)
		res, err := exec.Command("ffprobe", "-v", "error", "-count_frames", "-select_streams", "v:0",
			"-show_entries", "stream=codec_name,width,height,nb_read_frames", "-of", "json", file).CombinedOutput()
		if err != nil {
			t.Fatalf("%s: ffprobe: %v %s", codec, err, res)
		}
		var pr struct {
			Streams []struct {
				CodecName    string `json:"codec_name"`
				Width        int    `json:"width"`
				Height       int    `json:"height"`
				NbReadFrames string `json:"nb_read_frames"`
			}
		}
		json.Unmarshal(res, &pr)
		if len(pr.Streams) != 1 {
			t.Fatalf("%s: ffprobe output %s", codec, res)
		}
		s := pr.Streams[0]
		wantName := map[string]string{codecH264: "h264", codecH265: "hevc"}[codec]
		if s.CodecName != wantName || s.Width != 640 || s.Height != 360 || s.NbReadFrames != itoa(frames) {
			t.Fatalf("%s: ffprobe %+v, muxed %d frames", codec, s, frames)
		}
	}
}

func itoa(i int) string { b, _ := json.Marshal(i); return string(b) }

func TestConfigTxtUpdate(t *testing.T) {
	in := "wifi_mode=STA # STA/AP/OFF\n# comment line\nwifi_ap_pass=12345678\ntelnet=1\nunknown_key=keep\n"
	out, err := updateConfigTxt(in, map[string]string{"wifi_mode": "AP", "telnet": "", "ftpd": "0"})
	if err != nil {
		t.Fatal(err)
	}
	want := "wifi_mode=AP # STA/AP/OFF\n# comment line\nwifi_ap_pass=12345678\nunknown_key=keep\nftpd=0\n"
	if out != want {
		t.Fatalf("got\n%s\nwant\n%s", out, want)
	}
	if _, err := updateConfigTxt(in, map[string]string{"wifi_mode": "AP\nreboot=1"}); err == nil {
		t.Fatal("newline in value accepted")
	}
	if _, err := updateConfigTxt(in, map[string]string{"Bad Key": "x"}); err == nil {
		t.Fatal("invalid key accepted")
	}
}

func TestResolveMediaPath(t *testing.T) {
	sd := "/mnt/mmc"
	ok := []string{"Normal/Front/NO20261217-101500-000101F.mp4", "Event/.s_Front/EV1.mp4", "Photo/Back/PH1.jpg", "GPSData000001.txt"}
	for _, p := range ok {
		if _, err := resolveMediaPath(sd, p); err != nil {
			t.Errorf("%s rejected: %v", p, err)
		}
	}
	bad := []string{"../etc/passwd", "Normal/Front/../../config.txt", "config.txt", "FW_DR2800.bin",
		"autorun_camweb.sh", "Normal/Other/x.mp4", "Normal/Front/x.sh", "Normal/Front/.hidden.mp4", "camweb/camweb"}
	for _, p := range bad {
		if _, err := resolveMediaPath(sd, p); err == nil {
			t.Errorf("%s accepted", p)
		}
	}
}

func TestNvParsing(t *testing.T) {
	raw := append([]byte{0x78, 0x56, 0x34, 0x12, 0x40, 0, 0, 0, 0xf4, 8, 0, 0}, []byte("HDR\nCamera.Menu.GSensor=LEVEL4;;\nCamera.Menu.SpeedUnit=km/h;;\nbroken line\n")...)
	m := parseNvDump(raw)
	if m["Camera.Menu.GSensor"] != "LEVEL4" || m["Camera.Menu.SpeedUnit"] != "km/h" || len(m) != 2 {
		t.Fatalf("parseNvDump: %v", m)
	}
	if v := parseNvGet("Camera.Menu.GSensor", "Camera.Menu.GSensor=LEVEL2;;\n"); v != "LEVEL2" {
		t.Fatalf("parseNvGet key=value: %q", v)
	}
	if v := parseNvGet("Camera.Menu.GSensor", "LEVEL0\n"); v != "LEVEL0" {
		t.Fatalf("parseNvGet bare: %q", v)
	}
}

func TestStageFirmware(t *testing.T) {
	sd := t.TempDir()
	img := []byte("#PackTime 20260204112820,spinand\n\n# File Partition: cis.es\n")
	img = append(img, bytes.Repeat([]byte{0xff}, fwMinSize)...)
	hdr, err := stageFirmware(sd, bytes.NewReader(img), int64(len(img)))
	if err != nil {
		t.Fatal(err)
	}
	if hdr != "#PackTime 20260204112820,spinand" {
		t.Fatalf("header %q", hdr)
	}
	if fi, err := os.Stat(filepath.Join(sd, fwName)); err != nil || fi.Size() != int64(len(img)) {
		t.Fatalf("staged file: %v", err)
	}
	if _, err := os.Stat(filepath.Join(sd, "."+fwName)); err == nil {
		t.Fatal("temp file left behind")
	}
	junk := bytes.Repeat([]byte("x"), fwMinSize+10)
	if _, err := stageFirmware(sd, bytes.NewReader(junk), int64(len(junk))); err == nil {
		t.Fatal("non-firmware accepted")
	}
	short := img[:fwMinSize/2]
	if _, err := stageFirmware(t.TempDir(), bytes.NewReader(short), int64(len(img))); err == nil {
		t.Fatal("truncated upload accepted")
	}
}

func TestDeleteMediaRules(t *testing.T) {
	sd := t.TempDir()
	os.MkdirAll(filepath.Join(sd, "Normal", "Front"), 0755)
	os.MkdirAll(filepath.Join(sd, "Normal", ".s_Front"), 0755)
	old := filepath.Join(sd, "Normal", "Front", "NO20261217-101500-000101F.mp4")
	sub := filepath.Join(sd, "Normal", ".s_Front", "NO20261217-101500-000101F.mp4")
	fresh := filepath.Join(sd, "Normal", "Front", "NO20261217-101600-000102F.mp4")
	for _, f := range []string{old, sub, fresh} {
		os.WriteFile(f, []byte("x"), 0644)
	}
	past := time.Now().Add(-10 * time.Minute)
	os.Chtimes(old, past, past)
	if err := deleteMedia(sd, "Normal/Front/NO20261217-101600-000102F.mp4", true, time.Now()); err == nil {
		t.Fatal("deleted a file that is still recording")
	}
	if err := deleteMedia(sd, "Normal/.s_Front/NO20261217-101500-000101F.mp4", false, time.Now()); err == nil {
		t.Fatal("deleted a preview file directly")
	}
	if err := deleteMedia(sd, "Normal/Front/NO20261217-101500-000101F.mp4", true, time.Now()); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(sub); err == nil {
		t.Fatal("preview companion not removed")
	}
}

func TestGPSParse(t *testing.T) {
	f := filepath.Join(t.TempDir(), "GPSData000001.txt")
	os.WriteFile(f, []byte("$V02\n1766000000,A,52.520000,13.405000,40,45,0.00,0.00,0.00,x.mp4,0,0,0\n1766000001,V,0,0,0,0,0,0,0,x,0,0,0\n1766000002,A,5231.2000,01324.3000,41,46,0,0,0,x,0,0,0\n"), 0644)
	pts, err := parseGPSFile(f, 0)
	if err != nil {
		t.Fatal(err)
	}
	if len(pts) != 2 {
		t.Fatalf("got %d points", len(pts))
	}
	if pts[1].Lat < 52.51 || pts[1].Lat > 52.53 || pts[1].Lon < 13.40 || pts[1].Lon > 13.41 {
		t.Fatalf("NMEA conversion: %+v", pts[1])
	}
}

// --- API tests against the mock camera ------------------------------------

func newTestServer(t *testing.T, password string) (*httptest.Server, *mockDevice) {
	t.Helper()
	needFFmpeg(t)
	md, err := newMockDevice(filepath.Join(t.TempDir(), "sd"))
	if err != nil {
		t.Fatal(err)
	}
	s := &server{dev: md, mock: md, password: password, started: time.Now(),
		live: &liveManager{dev: md, maxViewers: 2}}
	s.static = os.DirFS("web")
	ts := httptest.NewServer(s.routes())
	t.Cleanup(ts.Close)
	return ts, md
}

func apiDo(t *testing.T, method, url string, body any, csrf bool) (*http.Response, map[string]any) {
	t.Helper()
	var rd io.Reader
	if body != nil {
		b, _ := json.Marshal(body)
		rd = bytes.NewReader(b)
	}
	req, _ := http.NewRequest(method, url, rd)
	if csrf {
		req.Header.Set("X-Camweb", "1")
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	var m map[string]any
	json.NewDecoder(resp.Body).Decode(&m)
	return resp, m
}

func TestAPISettingsAndActions(t *testing.T) {
	ts, md := newTestServer(t, "")
	resp, _ := apiDo(t, "POST", ts.URL+"/api/settings", map[string]string{"prop": "GSensor", "value": "LEVEL2"}, false)
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("missing CSRF header: status %d", resp.StatusCode)
	}
	resp, m := apiDo(t, "POST", ts.URL+"/api/settings", map[string]string{"prop": "GSensor", "value": "LEVEL2"}, true)
	if resp.StatusCode != 200 || m["ok"] != true {
		t.Fatalf("set setting: %d %v", resp.StatusCode, m)
	}
	if v, _ := md.NvGet(0, "Camera.Menu.GSensor"); v != "LEVEL2" {
		t.Fatalf("nvconf not updated: %q", v)
	}
	resp, _ = apiDo(t, "POST", ts.URL+"/api/settings", map[string]string{"prop": "GSensor", "value": "LEVEL9; reboot"}, true)
	if resp.StatusCode != 400 {
		t.Fatalf("invalid value accepted: %d", resp.StatusCode)
	}
	// Store key differs from the property for the microphone setting.
	apiDo(t, "POST", ts.URL+"/api/settings", map[string]string{"prop": "ApkSetMic", "value": "ON"}, true)
	if v, _ := md.NvGet(0, "Camera.Menu.ApkGetMic"); v != "ON" {
		t.Fatalf("mic store key not updated: %q", v)
	}
	apiDo(t, "POST", ts.URL+"/api/action", map[string]string{"action": "record_stop"}, true)
	log := strings.Join(md.fifoLog(), "\n")
	for _, want := range []string{"fifo: MenuSet GSensor=LEVEL2", "fifo: MenuSet ApkSetMic=ON", "fifo: rec 0"} {
		if !strings.Contains(log, want) {
			t.Errorf("fifo log missing %q:\n%s", want, log)
		}
	}
	resp, m = apiDo(t, "GET", ts.URL+"/api/settings", nil, false)
	vals := m["values"].(map[string]any)
	if vals["GSensor"] != "LEVEL2" || vals["ApkSetMic"] != "ON" {
		t.Fatalf("settings values: %v", vals)
	}
}

func TestAPIFilesAndMedia(t *testing.T) {
	ts, _ := newTestServer(t, "")
	resp, m := apiDo(t, "GET", ts.URL+"/api/files?category=Normal&camera=front", nil, false)
	if resp.StatusCode != 200 || m["total"].(float64) != 3 {
		t.Fatalf("files: %d %v", resp.StatusCode, m)
	}
	items := m["items"].([]any)
	first := items[0].(map[string]any)
	if first["name"] != "NO20261217-101700-000103F.mp4" || first["sub"] == "" || first["duration"].(float64) < 5 {
		t.Fatalf("newest item: %v", first)
	}
	req, _ := http.NewRequest("GET", ts.URL+"/media/"+first["path"].(string), nil)
	req.Header.Set("Range", "bytes=0-99")
	r2, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	r2.Body.Close()
	if r2.StatusCode != http.StatusPartialContent || r2.Header.Get("Content-Type") != "video/mp4" {
		t.Fatalf("range request: %d %s", r2.StatusCode, r2.Header.Get("Content-Type"))
	}
	r3, _ := http.Get(ts.URL + "/media/config.txt")
	r3.Body.Close()
	if r3.StatusCode != http.StatusForbidden {
		t.Fatalf("config.txt served: %d", r3.StatusCode)
	}
	resp, m = apiDo(t, "POST", ts.URL+"/api/files/delete", map[string]any{"paths": []any{first["path"]}}, true)
	if m["deleted"].(float64) != 0 { // mock is recording and the file is fresh
		t.Fatalf("fresh file deleted while recording: %v", m)
	}
	apiDo(t, "POST", ts.URL+"/api/action", map[string]string{"action": "record_stop"}, true)
	resp, m = apiDo(t, "POST", ts.URL+"/api/files/delete", map[string]any{"paths": []any{first["path"]}}, true)
	if m["deleted"].(float64) != 1 {
		t.Fatalf("delete: %v", m)
	}
}

func TestAPIAuth(t *testing.T) {
	ts, _ := newTestServer(t, "s3cret")
	r, _ := http.Get(ts.URL + "/api/status")
	r.Body.Close()
	if r.StatusCode != http.StatusUnauthorized {
		t.Fatalf("no auth: %d", r.StatusCode)
	}
	req, _ := http.NewRequest("GET", ts.URL+"/api/status", nil)
	req.SetBasicAuth("", "s3cret")
	r, _ = http.DefaultClient.Do(req)
	r.Body.Close()
	if r.StatusCode != 200 {
		t.Fatalf("with auth: %d", r.StatusCode)
	}
}

func TestAPILiveStream(t *testing.T) {
	ts, _ := newTestServer(t, "")
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	for _, cam := range []string{"front", "rear"} {
		req, _ := http.NewRequestWithContext(ctx, "GET", ts.URL+"/api/live?cam="+cam, nil)
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		kinds := map[byte]int{}
		var meta map[string]any
		for kinds[liveFrag]+kinds[liveKeyFrag] < 10 {
			var h [5]byte
			if _, err := io.ReadFull(resp.Body, h[:]); err != nil {
				t.Fatalf("%s: %v (kinds %v)", cam, err, kinds)
			}
			p := make([]byte, binary.BigEndian.Uint32(h[1:]))
			io.ReadFull(resp.Body, p)
			kinds[h[0]]++
			if h[0] == liveMeta {
				json.Unmarshal(p, &meta)
			}
			if h[0] == liveError {
				t.Fatalf("%s: live error %s", cam, p)
			}
		}
		resp.Body.Close()
		if kinds[liveMeta] != 1 || kinds[liveInit] != 1 || kinds[liveKeyFrag] < 1 {
			t.Fatalf("%s: message kinds %v", cam, kinds)
		}
		want := map[string]string{"front": "avc1.", "rear": "hvc1."}[cam]
		if !strings.HasPrefix(meta["codec"].(string), want) || meta["width"].(float64) != 1280 {
			t.Fatalf("%s: meta %v", cam, meta)
		}
	}
}
