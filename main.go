// camweb is a self-hosted, telemetry-free web app for the 70mai A800S
// (DR2800) dash cam. It runs on the camera itself (started from an SD-card
// autorun script on the 350d custom firmware) and talks to the firmware the
// same way the vendor CGI does: nvconf for settings, /tmp/cardv_fifo for
// recorder commands, the SD card for recordings and live555 RTSP for live
// view. It makes no outbound network connections.
package main

import (
	"embed"
	"flag"
	"io/fs"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"runtime/debug"
	"time"
)

//go:embed web
var webFS embed.FS

func main() {
	listen := flag.String("listen", ":8080", "HTTP listen address")
	sd := flag.String("sd", "/mnt/mmc", "SD card mount point")
	rtspHost := flag.String("rtsp", "127.0.0.1:554", "camera RTSP server host:port")
	password := flag.String("password", "", "require this password (HTTP basic auth); defaults to camweb_password in config.txt")
	rtspControl := flag.Bool("rtsp-control", true, "turn the camera's RTSP streamer on/off around live viewing")
	maxViewers := flag.Int("max-viewers", 2, "maximum concurrent live viewers")
	mock := flag.Bool("mock", false, "run against a simulated camera (for development)")
	mockDir := flag.String("mock-dir", "", "SD card directory for -mock (default: a cached temp dir)")
	logFile := flag.String("log", "", "log to this file instead of stderr")
	flag.Parse()

	if *logFile != "" {
		f, err := os.OpenFile(*logFile, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0644)
		if err == nil {
			log.SetOutput(f)
		}
	}
	debug.SetMemoryLimit(48 << 20) // the camera has little RAM to spare

	static, err := fs.Sub(webFS, "web")
	if err != nil {
		log.Fatal(err)
	}
	s := &server{static: static, started: time.Now()}
	if *mock {
		md, err := newMockDevice(*mockDir)
		if err != nil {
			log.Fatalf("mock: %v", err)
		}
		s.dev, s.mock = md, md
		log.Printf("mock camera: SD at %s", md.SDRoot())
	} else {
		s.dev = newRealDevice(*sd, *rtspHost)
	}
	s.password = *password
	if s.password == "" {
		if b, err := os.ReadFile(filepath.Join(s.dev.SDRoot(), "config.txt")); err == nil {
			s.password = configValues(parseConfigTxt(string(b)))["camweb_password"]
		}
	}
	s.live = &liveManager{dev: s.dev, control: *rtspControl && !*mock, maxViewers: *maxViewers}

	srv := &http.Server{
		Addr:              *listen,
		Handler:           s.routes(),
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       120 * time.Second,
	}
	log.Printf("camweb listening on %s (auth: %v)", *listen, s.password != "")
	log.Fatal(srv.ListenAndServe())
}
