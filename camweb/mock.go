package main

import (
	"errors"
	"fmt"
	"log"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

// mockDevice simulates the camera for development and tests: an SD card
// directory populated with ffmpeg-generated clips, an in-memory nvconf and a
// fake RTSP server (H.264 front, H.265 rear).
type mockDevice struct {
	sd string

	mu     sync.Mutex
	nv     [2]map[string]string
	fifo   []string
	rec    bool
	clock  time.Duration
	rtsp   map[string]string // cam -> rtsp url
	photos int
}

var mockDefaults = map[string]string{
	"Camera.Menu.VideoRes": "3840x2160P30", "Camera.Menu.EnCodingFormat": "H265", "Camera.Menu.Flicker": "50HZ",
	"Camera.Menu.VideoClipTime": "1MIN", "Camera.Menu.ApkGetMic": "OFF", "Camera.Menu.Timelapse": "OFF",
	"Camera.Menu.ParkMonitoring": "OFF", "Camera.Menu.PowerOffDelay": "OFF", "Camera.Menu.GSensor": "LEVEL4",
	"Camera.Menu.ADAS": "OFF", "Camera.Menu.LDWS": "ON", "Camera.Menu.FCWS": "ON", "Camera.Menu.SAG": "ON",
	"Camera.Menu.AdasMark": "OFF", "Camera.Menu.SpeedCamAlert": "OFF", "Camera.Menu.SpeedStamp": "ON",
	"Camera.Menu.GpsStamp": "ON", "Camera.Menu.SpeedUnit": "km/h", "Camera.Menu.DateTimeFormat": "0",
	"Camera.Menu.LCDPower": "OFF", "Camera.Menu.ApkGetVol": "VOL10", "Camera.Menu.VoiceSwitch": "ON",
	"Camera.Menu.ApkGetSpeechSens": "OFF", "Camera.Menu.BootMusic": "ON", "Camera.Menu.ApkLanguage": "English",
	"Camera.Menu.TimeZone": "GMT", "Camera.Menu.ApkPwrOnWifi": "ON", "Camera.Menu.WifiPasswd": "12345678",
	"Camera.Menu.FWversion": "2.2.31ww", "RearCamStatus": "CONNECT", "ExistNewParkingVideo": "NO",
}

func newMockDevice(dir string) (*mockDevice, error) {
	if dir == "" {
		dir = filepath.Join(os.TempDir(), "camweb-mock-sd")
	}
	m := &mockDevice{sd: dir, rec: true, rtsp: map[string]string{}}
	m.nv[0] = map[string]string{}
	for k, v := range mockDefaults {
		m.nv[0][k] = v
	}
	m.nv[1] = map[string]string{"wireless.apstaswitch": "AP", "wireless.ap.ssid": "70mai_A800S", "wireless.ap.wpa.psk": "12345678"}
	if err := populateMockSD(dir); err != nil {
		return nil, err
	}
	for cam, codec := range map[string]string{"front": codecH264, "rear": codecH265} {
		url, err := startMockRTSP(codec)
		if err != nil {
			log.Printf("mock: live view for %s unavailable: %v", cam, err)
			continue
		}
		m.rtsp[cam] = url
	}
	return m, nil
}

func (m *mockDevice) log(s string) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.fifo = append(m.fifo, time.Now().Format("15:04:05 ")+s)
	if len(m.fifo) > 200 {
		m.fifo = m.fifo[len(m.fifo)-200:]
	}
}

func (m *mockDevice) fifoLog() []string {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]string(nil), m.fifo...)
}

func (m *mockDevice) NvGet(typ int, key string) (string, error) {
	if typ != 0 && typ != 1 {
		return "", errors.New("bad type")
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.nv[typ][key], nil
}

func (m *mockDevice) NvSet(typ int, key, val string) error {
	if typ != 0 && typ != 1 {
		return errors.New("bad type")
	}
	if !validNvToken(key) || (val != "" && !validNvToken(val)) {
		return fmt.Errorf("invalid key/value")
	}
	m.mu.Lock()
	m.nv[typ][key] = val
	m.mu.Unlock()
	m.log(fmt.Sprintf("nvconf set %d %s %s", typ, key, val))
	return nil
}

func (m *mockDevice) NvDump(typ int) (map[string]string, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := map[string]string{}
	for k, v := range m.nv[typ] {
		out[k] = v
	}
	return out, nil
}

func (m *mockDevice) Fifo(cmd string) error {
	m.log("fifo: " + cmd)
	switch cmd {
	case "rec 1":
		m.mu.Lock()
		m.rec = true
		m.mu.Unlock()
	case "rec 0":
		m.mu.Lock()
		m.rec = false
		m.mu.Unlock()
	case "capture":
		m.mu.Lock()
		m.photos++
		n := m.photos
		m.mu.Unlock()
		src := filepath.Join(m.sd, "Photo", "Front", "PH20261217-101530-000001F.jpg")
		if b, err := os.ReadFile(src); err == nil {
			name := fmt.Sprintf("PH%s-%06dF.jpg", time.Now().Format("20060102-150405"), 100+n)
			os.WriteFile(filepath.Join(m.sd, "Photo", "Front", name), b, 0644)
		}
	}
	return nil
}

func (m *mockDevice) SetClock(t time.Time) error {
	m.log("set clock " + t.Format(time.DateTime))
	return nil
}

func (m *mockDevice) Reboot() error {
	m.log("reboot")
	return nil
}

func (m *mockDevice) SDRoot() string  { return m.sd }
func (m *mockDevice) SDMounted() bool { return true }

func (m *mockDevice) RTSPURL(cam string) string {
	if u, ok := m.rtsp[cam]; ok {
		return u
	}
	return "rtsp://127.0.0.1:1/unavailable"
}

func (m *mockDevice) FWVersion() string { return "2.2.31ww (mock)" }

func (m *mockDevice) Recording() (bool, bool) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.rec, true
}

// --- mock assets ---------------------------------------------------------

func ffmpeg(args ...string) error {
	cmd := exec.Command("ffmpeg", append([]string{"-hide_banner", "-loglevel", "error", "-y"}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		return fmt.Errorf("ffmpeg: %v: %s", err, strings.TrimSpace(string(out)))
	}
	return nil
}

func populateMockSD(dir string) error {
	marker := filepath.Join(dir, ".camweb-mock")
	if _, err := os.Stat(marker); err == nil {
		return nil
	}
	if _, err := exec.LookPath("ffmpeg"); err != nil {
		return errors.New("ffmpeg is required for -mock")
	}
	type clip struct {
		cat, cam, name, color string
		secs                  int
	}
	clips := []clip{
		{"Normal", "Front", "NO20261217-101500-000101F.mp4", "testsrc2", 6},
		{"Normal", "Front", "NO20261217-101600-000102F.mp4", "smptebars", 6},
		{"Normal", "Front", "NO20261217-101700-000103F.mp4", "testsrc", 6},
		{"Normal", "Back", "NO20261217-101500-000101B.mp4", "testsrc2", 6},
		{"Normal", "Back", "NO20261217-101600-000102B.mp4", "smptebars", 6},
		{"Event", "Front", "EV20261217-101642-000201F.mp4", "testsrc2", 4},
		{"Event", "Back", "EV20261217-101642-000201B.mp4", "testsrc2", 4},
		{"Parking", "Front", "PA20261216-223010-000301F.mp4", "smptebars", 4},
		{"Lapse", "Front", "TL20261216-230000-000401F.mp4", "testsrc", 4},
	}
	for _, c := range clips {
		for _, d := range []string{c.cam, ".s_" + c.cam} {
			if err := os.MkdirAll(filepath.Join(dir, c.cat, d), 0755); err != nil {
				return err
			}
		}
		src := fmt.Sprintf("%s=size=1280x720:rate=25,drawtext=text='%s':fontcolor=white:fontsize=40:x=20:y=20", c.color, c.name)
		if err := ffmpeg("-f", "lavfi", "-i", src, "-t", fmt.Sprint(c.secs), "-c:v", "libx264", "-preset", "veryfast",
			"-pix_fmt", "yuv420p", "-movflags", "+faststart", filepath.Join(dir, c.cat, c.cam, c.name)); err != nil {
			// drawtext needs freetype; retry without the label.
			src = fmt.Sprintf("%s=size=1280x720:rate=25", c.color)
			if err := ffmpeg("-f", "lavfi", "-i", src, "-t", fmt.Sprint(c.secs), "-c:v", "libx264", "-preset", "veryfast",
				"-pix_fmt", "yuv420p", "-movflags", "+faststart", filepath.Join(dir, c.cat, c.cam, c.name)); err != nil {
				return err
			}
		}
		if c.cam == "Front" { // the camera only writes preview streams for the front camera
			if err := ffmpeg("-i", filepath.Join(dir, c.cat, c.cam, c.name), "-vf", "scale=480:-2", "-c:v", "libx264",
				"-preset", "veryfast", "-movflags", "+faststart", filepath.Join(dir, c.cat, ".s_"+c.cam, c.name)); err != nil {
				return err
			}
		}
	}
	os.MkdirAll(filepath.Join(dir, "Photo", "Front"), 0755)
	os.MkdirAll(filepath.Join(dir, "Photo", "Back"), 0755)
	for i, src := range []string{"testsrc2", "smptebars"} {
		name := fmt.Sprintf("PH20261217-10153%d-00000%dF.jpg", i, i+1)
		if err := ffmpeg("-f", "lavfi", "-i", src+"=size=1920x1080", "-frames:v", "1", filepath.Join(dir, "Photo", "Front", name)); err != nil {
			return err
		}
	}
	// A short synthetic GPS log.
	var sb strings.Builder
	sb.WriteString("$V02\n")
	t0 := time.Date(2026, 12, 17, 10, 15, 0, 0, time.UTC).Unix()
	for i := 0; i < 300; i++ {
		lat := 52.5200 + float64(i)*0.00012
		lon := 13.4050 + float64(i)*0.00018 + 0.0004*float64(i%40)/40
		fmt.Fprintf(&sb, "%d,A,%.6f,%.6f,%d,%d,0.00,0.00,0.00,NO20261217-101500-000101F.mp4,0,0,0\n", t0+int64(i), lat, lon, 40+i%20, 45)
	}
	if err := os.WriteFile(filepath.Join(dir, "GPSData000001.txt"), []byte(sb.String()), 0644); err != nil {
		return err
	}
	os.WriteFile(filepath.Join(dir, "config.txt"), []byte("wifi_mode=AP # STA/AP/OFF\nwifi_ap_ssid=70mai_A800S\nwifi_ap_pass=12345678\nwifi_sta_ssid=MYCARWIFI\nwifi_sta_pass=carhotspotpass\nwifi_sta_time_sync=1\ngps_time_sync=0\ntimezone=3\ntelnet=1\nftpd=1\n"), 0644)
	return os.WriteFile(marker, []byte("ok"), 0644)
}

func startMockRTSP(codec string) (string, error) {
	file := filepath.Join(os.TempDir(), "camweb-mock-live."+codec)
	if _, err := os.Stat(file); err != nil {
		args := []string{"-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=25", "-t", "8"}
		if codec == codecH265 {
			args = append(args, "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
				"-x265-params", "aud=1:repeat-headers=1:bframes=0:keyint=25:log-level=error", "-f", "hevc", file)
		} else {
			args = append(args, "-c:v", "libx264", "-preset", "veryfast", "-profile:v", "main", "-pix_fmt", "yuv420p",
				"-bf", "0", "-g", "25", "-x264-params", "aud=1:repeat-headers=1", "-f", "h264", file)
		}
		if err := ffmpeg(args...); err != nil {
			return "", err
		}
	}
	b, err := os.ReadFile(file)
	if err != nil {
		return "", err
	}
	aus := splitAccessUnits(codec, b)
	if len(aus) == 0 {
		return "", errors.New("no frames")
	}
	srv, err := newFakeRTSPServer("127.0.0.1:0", codec, aus, 25)
	if err != nil {
		return "", err
	}
	return "rtsp://" + srv.Addr() + "/liveRTSP/av4", nil
}
