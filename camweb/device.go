package main

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"
)

// Device abstracts the camera internals that the vendor CGI also uses:
// the nvconf settings store, the cardv command FIFO and the SD card.
type Device interface {
	NvGet(typ int, key string) (string, error)
	NvSet(typ int, key, val string) error
	NvDump(typ int) (map[string]string, error)
	Fifo(cmd string) error
	SetClock(t time.Time) error
	Reboot() error
	SDRoot() string
	SDMounted() bool
	RTSPURL(cam string) string
	FWVersion() string
	Recording() (rec bool, known bool)
}

// realDevice talks to the A800S firmware (run as root on the camera).
type realDevice struct {
	sd       string
	rtspHost string
	fifoPath string
	mu       sync.Mutex
}

func newRealDevice(sd, rtspHost string) *realDevice {
	return &realDevice{sd: sd, rtspHost: rtspHost, fifoPath: "/tmp/cardv_fifo"}
}

var nvconfEnv = append(os.Environ(),
	"PATH=/sbin:/bin:/customer/wifi:/usr/bin:/usr/sbin",
	"LD_LIBRARY_PATH=/lib:/customer/wifi/lib")

func nvconfBin() string {
	for _, p := range []string{"/customer/wifi/nvconf", "/usr/bin/nvconf", "/bin/nvconf"} {
		if _, err := os.Stat(p); err == nil {
			return p
		}
	}
	return "nvconf"
}

// parseNvGet normalises `nvconf get` output, which may be either the bare
// value or "key=value;;".
func parseNvGet(key, out string) string {
	v := strings.TrimSpace(out)
	if i := strings.LastIndexByte(v, '\n'); i >= 0 {
		v = strings.TrimSpace(v[i+1:])
	}
	v = strings.TrimPrefix(v, key+"=")
	v = strings.TrimSuffix(v, ";;")
	return v
}

func validNvToken(s string) bool {
	if s == "" || len(s) > 128 {
		return false
	}
	for _, c := range s {
		if c < 0x20 || c == 0x7f || c == ';' || c == '\n' || c == '=' {
			return false
		}
	}
	return true
}

func (d *realDevice) NvGet(typ int, key string) (string, error) {
	if !validNvToken(key) {
		return "", fmt.Errorf("invalid key %q", key)
	}
	cmd := exec.Command(nvconfBin(), "get", fmt.Sprint(typ), key)
	cmd.Env = nvconfEnv
	out, err := cmd.Output()
	if err != nil {
		return "", fmt.Errorf("nvconf get %s: %w", key, err)
	}
	v := parseNvGet(key, string(out))
	if strings.Contains(strings.ToLower(v), "no this key") {
		return "", nil
	}
	return v, nil
}

func (d *realDevice) NvSet(typ int, key, val string) error {
	if !validNvToken(key) {
		return fmt.Errorf("invalid key %q", key)
	}
	if val != "" && !validNvToken(val) {
		return fmt.Errorf("invalid value %q", val)
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	cmd := exec.Command(nvconfBin(), "set", fmt.Sprint(typ), key, val)
	cmd.Env = nvconfEnv
	if out, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("nvconf set %s: %v %s", key, err, bytes.TrimSpace(out))
	}
	return nil
}

func (d *realDevice) NvDump(typ int) (map[string]string, error) {
	name := "/config/cgi_config.bin"
	if typ == 1 {
		name = "/config/net_config.bin"
	}
	b, err := os.ReadFile(name)
	if err != nil {
		return nil, err
	}
	return parseNvDump(b), nil
}

// parseNvDump parses the nvconf store format: a small binary header followed
// by "key=value;;\n" lines.
func parseNvDump(b []byte) map[string]string {
	m := map[string]string{}
	for _, line := range bytes.Split(b, []byte("\n")) {
		s := string(bytes.TrimRight(line, "\r\x00"))
		if !strings.HasSuffix(s, ";;") {
			continue
		}
		s = strings.TrimSuffix(s, ";;")
		k, v, ok := strings.Cut(s, "=")
		if !ok || !validNvToken(k) {
			continue
		}
		m[k] = v
	}
	return m
}

func (d *realDevice) Fifo(cmd string) error {
	if strings.ContainsAny(cmd, "\n\r") {
		return errors.New("invalid fifo command")
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	f, err := os.OpenFile(d.fifoPath, os.O_WRONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		return fmt.Errorf("cardv fifo: %w", err)
	}
	defer f.Close()
	_, err = f.WriteString(cmd + "\n")
	return err
}

func (d *realDevice) SetClock(t time.Time) error {
	tv := syscall.NsecToTimeval(t.UnixNano())
	return syscall.Settimeofday(&tv)
}

func (d *realDevice) Reboot() error {
	syscall.Sync()
	return exec.Command("reboot").Start()
}

func (d *realDevice) SDRoot() string { return d.sd }

func (d *realDevice) SDMounted() bool {
	b, err := os.ReadFile("/proc/mounts")
	if err != nil {
		return false
	}
	return bytes.Contains(b, []byte(" "+filepath.Clean(d.sd)+" "))
}

func (d *realDevice) RTSPURL(cam string) string {
	ch := 4
	if cam == "rear" {
		ch = 5
	}
	return fmt.Sprintf("rtsp://%s/liveRTSP/av%d", d.rtspHost, ch)
}

func (d *realDevice) FWVersion() string {
	if b, err := os.ReadFile("/tmp/BanyaVersion"); err == nil {
		if v := strings.TrimSpace(string(b)); v != "" {
			return v
		}
	}
	v, _ := d.NvGet(0, "Camera.Menu.FWversion")
	return v
}

func (d *realDevice) Recording() (bool, bool) {
	b, err := os.ReadFile("/tmp/rec_status")
	if err != nil {
		return false, false
	}
	return strings.TrimSpace(string(b)) == "1", true
}
