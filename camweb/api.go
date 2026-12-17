package main

import (
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log"
	"mime"
	"net/http"
	"os"
	"path"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
)

type server struct {
	dev      Device
	live     *liveManager
	password string
	static   fs.FS
	mock     *mockDevice // non-nil in -mock mode
	started  time.Time

	upMu sync.Mutex // one firmware upload at a time
}

func (s *server) routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /api/status", s.handleStatus)
	mux.HandleFunc("GET /api/settings", s.handleGetSettings)
	mux.HandleFunc("POST /api/settings", s.handleSetSetting)
	mux.HandleFunc("GET /api/nvconf", s.handleNvDump)
	mux.HandleFunc("POST /api/nvconf", s.handleNvSet)
	mux.HandleFunc("POST /api/action", s.handleAction)
	mux.HandleFunc("POST /api/time", s.handleTime)
	mux.HandleFunc("GET /api/files", s.handleFiles)
	mux.HandleFunc("GET /api/files/summary", s.handleSummary)
	mux.HandleFunc("POST /api/files/delete", s.handleDelete)
	mux.HandleFunc("GET /media/{path...}", s.handleMedia)
	mux.HandleFunc("GET /api/live", s.handleLive)
	mux.HandleFunc("PUT /api/firmware", s.handleFirmware)
	mux.HandleFunc("GET /api/config", s.handleGetConfig)
	mux.HandleFunc("PUT /api/config", s.handlePutConfig)
	mux.HandleFunc("GET /api/gps", s.handleGPSList)
	mux.HandleFunc("GET /api/gps/{name}", s.handleGPSFile)
	if s.mock != nil {
		mux.HandleFunc("GET /api/debug/fifo", func(w http.ResponseWriter, r *http.Request) {
			writeJSON(w, s.mock.fifoLog())
		})
	}
	mux.Handle("GET /", http.FileServerFS(s.static))
	return s.middleware(mux)
}

const csp = "default-src 'self'; img-src 'self' blob: data:; media-src 'self' blob:; connect-src 'self'; " +
	"style-src 'self' 'unsafe-inline'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"

func (s *server) middleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := w.Header()
		h.Set("Content-Security-Policy", csp)
		h.Set("Referrer-Policy", "no-referrer")
		h.Set("X-Content-Type-Options", "nosniff")
		h.Set("X-Frame-Options", "DENY")
		h.Set("Permissions-Policy", "geolocation=(), camera=(), microphone=(), interest-cohort=()")
		if s.password != "" {
			_, pass, ok := r.BasicAuth()
			if !ok || subtle.ConstantTimeCompare([]byte(pass), []byte(s.password)) != 1 {
				h.Set("WWW-Authenticate", `Basic realm="camweb", charset="UTF-8"`)
				http.Error(w, "authentication required", http.StatusUnauthorized)
				return
			}
		}
		// State-changing requests must carry a custom header, which a
		// cross-site page cannot send without a CORS preflight (never granted).
		if r.Method != http.MethodGet && r.Method != http.MethodHead && r.Header.Get("X-Camweb") != "1" {
			http.Error(w, "missing X-Camweb header", http.StatusForbidden)
			return
		}
		next.ServeHTTP(w, r)
	})
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	json.NewEncoder(w).Encode(v)
}

func writeErr(w http.ResponseWriter, code int, err error) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	json.NewEncoder(w).Encode(map[string]string{"error": err.Error()})
}

func readJSON(r *http.Request, v any) error {
	return json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(v)
}

func (s *server) handleStatus(w http.ResponseWriter, r *http.Request) {
	rec, recKnown := s.dev.Recording()
	st := map[string]any{
		"firmware":       s.dev.FWVersion(),
		"recording":      rec,
		"recordingKnown": recKnown,
		"cameraTime":     time.Now().Format("2006-01-02T15:04:05"),
		"sdMounted":      s.dev.SDMounted(),
		"mock":           s.mock != nil,
		"uptime":         int(time.Since(s.started).Seconds()),
	}
	if free, total, err := sdFreeBytes(s.dev.SDRoot()); err == nil && s.dev.SDMounted() {
		st["sdFree"], st["sdTotal"] = free, total
	}
	rearStatus, _ := s.dev.NvGet(0, "RearCamStatus")
	st["rearCamera"] = rearStatus
	st["adasCalibrated"], _ = s.dev.NvGet(0, "Camera.Menu.AdasMark")
	st["wifiMode"], _ = s.dev.NvGet(1, "wireless.apstaswitch")
	st["newParkingVideo"], _ = s.dev.NvGet(0, "ExistNewParkingVideo")
	writeJSON(w, st)
}

func (s *server) handleGetSettings(w http.ResponseWriter, r *http.Request) {
	values := map[string]string{}
	dump, err := s.dev.NvDump(0)
	for _, st := range settingsSchema {
		key := "Camera.Menu." + st.Store
		if err == nil {
			if v, ok := dump[key]; ok {
				values[st.Prop] = v
				continue
			}
		}
		if v, err := s.dev.NvGet(0, key); err == nil && v != "" {
			values[st.Prop] = v
		}
	}
	writeJSON(w, map[string]any{"schema": settingsSchema, "values": values})
}

func (s *server) handleSetSetting(w http.ResponseWriter, r *http.Request) {
	var req struct{ Prop, Value string }
	if err := readJSON(r, &req); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	st, ok := findSetting(req.Prop)
	if !ok {
		writeErr(w, http.StatusBadRequest, fmt.Errorf("unknown setting %q", req.Prop))
		return
	}
	if !st.allows(req.Value) {
		writeErr(w, http.StatusBadRequest, fmt.Errorf("value %q not allowed", req.Value))
		return
	}
	if err := s.dev.NvSet(0, "Camera.Menu."+st.Store, req.Value); err != nil {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	resp := map[string]any{"ok": true}
	if err := s.dev.Fifo(fmt.Sprintf("MenuSet %s=%s", st.Prop, req.Value)); err != nil {
		resp["warning"] = "Saved. The recorder did not accept the change live; it applies after a restart."
	}
	writeJSON(w, resp)
}

func (s *server) handleNvDump(w http.ResponseWriter, r *http.Request) {
	typ, _ := strconv.Atoi(r.URL.Query().Get("type"))
	if typ != 0 && typ != 1 {
		writeErr(w, http.StatusBadRequest, errors.New("type must be 0 or 1"))
		return
	}
	m, err := s.dev.NvDump(typ)
	if err != nil {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	// Never expose Wi-Fi secrets through the raw view.
	for k := range m {
		lk := strings.ToLower(k)
		if strings.Contains(lk, "psk") || strings.Contains(lk, "passwd") || strings.Contains(lk, "cryptokey") || strings.Contains(lk, "token") {
			m[k] = "••••••"
		}
	}
	writeJSON(w, m)
}

func (s *server) handleNvSet(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Type       int
		Key, Value string
	}
	if err := readJSON(r, &req); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	if req.Type != 0 && req.Type != 1 {
		writeErr(w, http.StatusBadRequest, errors.New("type must be 0 or 1"))
		return
	}
	if err := s.dev.NvSet(req.Type, req.Key, req.Value); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true})
}

// Actions map to the commands the vendor CGI / UI send to cardv.
var actionCommands = map[string]string{
	"record_start":  "rec 1",
	"record_stop":   "rec 0",
	"photo":         "capture",
	"format_sd":     "app 14",
	"factory_reset": "FactoryReset 0",
}

func (s *server) handleAction(w http.ResponseWriter, r *http.Request) {
	var req struct{ Action string }
	if err := readJSON(r, &req); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	if req.Action == "reboot" {
		writeJSON(w, map[string]any{"ok": true})
		go func() {
			time.Sleep(time.Second)
			if err := s.dev.Reboot(); err != nil {
				log.Printf("reboot: %v", err)
			}
		}()
		return
	}
	cmd, ok := actionCommands[req.Action]
	if !ok {
		writeErr(w, http.StatusBadRequest, fmt.Errorf("unknown action %q", req.Action))
		return
	}
	if err := s.dev.Fifo(cmd); err != nil {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true})
}

// handleTime sets the camera clock to the phone's local wall-clock time.
// Like the vendor TimeSettings command, the system clock holds local time.
func (s *server) handleTime(w http.ResponseWriter, r *http.Request) {
	var req struct{ Year, Month, Day, Hour, Minute, Second int }
	if err := readJSON(r, &req); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	t := time.Date(req.Year, time.Month(req.Month), req.Day, req.Hour, req.Minute, req.Second, 0, time.UTC)
	if req.Year < 2020 || req.Year > 2037 || t.Month() != time.Month(req.Month) || t.Day() != req.Day {
		writeErr(w, http.StatusBadRequest, errors.New("invalid date (camera supports 2020-2037)"))
		return
	}
	if err := s.dev.SetClock(t); err != nil {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true, "cameraTime": t.Format("2006-01-02T15:04:05")})
}

func (s *server) handleFiles(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	offset, _ := strconv.Atoi(q.Get("offset"))
	limit, _ := strconv.Atoi(q.Get("limit"))
	if limit <= 0 || limit > 200 {
		limit = 60
	}
	cam := q.Get("camera")
	if cam == "" {
		cam = "front"
	}
	items, total, err := listMedia(s.dev.SDRoot(), q.Get("category"), cam, max(offset, 0), limit)
	if err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	writeJSON(w, map[string]any{"total": total, "items": items})
}

func (s *server) handleSummary(w http.ResponseWriter, r *http.Request) {
	writeJSON(w, summarizeMedia(s.dev.SDRoot()))
}

func (s *server) handleDelete(w http.ResponseWriter, r *http.Request) {
	var req struct{ Paths []string }
	if err := readJSON(r, &req); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	if len(req.Paths) > 500 {
		writeErr(w, http.StatusBadRequest, errors.New("too many files"))
		return
	}
	rec, _ := s.dev.Recording()
	failed := map[string]string{}
	deleted := 0
	for _, p := range req.Paths {
		if err := deleteMedia(s.dev.SDRoot(), p, rec, time.Now()); err != nil {
			failed[p] = err.Error()
			continue
		}
		deleted++
	}
	writeJSON(w, map[string]any{"deleted": deleted, "failed": failed})
}

func (s *server) handleMedia(w http.ResponseWriter, r *http.Request) {
	full, err := resolveMediaPath(s.dev.SDRoot(), r.PathValue("path"))
	if err != nil {
		http.Error(w, err.Error(), http.StatusForbidden)
		return
	}
	f, err := os.Open(full)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	defer f.Close()
	fi, err := f.Stat()
	if err != nil || fi.IsDir() {
		http.NotFound(w, r)
		return
	}
	name := filepath.Base(full)
	if ct := mime.TypeByExtension(strings.ToLower(path.Ext(name))); ct != "" {
		w.Header().Set("Content-Type", ct)
	}
	if r.URL.Query().Get("download") == "1" {
		w.Header().Set("Content-Disposition", mime.FormatMediaType("attachment", map[string]string{"filename": name}))
	}
	w.Header().Set("Cache-Control", "private, max-age=300")
	http.ServeContent(w, r, name, fi.ModTime(), f)
}

func (s *server) handleFirmware(w http.ResponseWriter, r *http.Request) {
	if !s.upMu.TryLock() {
		writeErr(w, http.StatusConflict, errors.New("another upload is in progress"))
		return
	}
	defer s.upMu.Unlock()
	if !s.dev.SDMounted() {
		writeErr(w, http.StatusServiceUnavailable, errors.New("SD card not mounted"))
		return
	}
	pauseRec := r.URL.Query().Get("pause") != "0"
	if pauseRec {
		s.dev.Fifo("rec 0") // like the vendor OTA path: stop recording during transfer
	}
	r.Body = http.MaxBytesReader(w, r.Body, fwMaxSize)
	header, err := stageFirmware(s.dev.SDRoot(), r.Body, r.ContentLength)
	if err != nil {
		if pauseRec {
			s.dev.Fifo("rec 1")
		}
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	if r.URL.Query().Get("force") == "1" {
		writeFileAtomic(filepath.Join(s.dev.SDRoot(), "FORCEUPD.txt"), []byte("\n"))
	}
	writeJSON(w, map[string]any{"ok": true, "header": header})
}

func (s *server) configPath() string { return filepath.Join(s.dev.SDRoot(), "config.txt") }

func (s *server) handleGetConfig(w http.ResponseWriter, r *http.Request) {
	b, err := os.ReadFile(s.configPath())
	exists := err == nil
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, map[string]any{
		"exists": exists,
		"raw":    string(b),
		"values": configValues(parseConfigTxt(string(b))),
		"known":  configKnownKeys,
	})
}

func (s *server) handlePutConfig(w http.ResponseWriter, r *http.Request) {
	var req struct {
		Values map[string]string
		Raw    *string
	}
	if err := readJSON(r, &req); err != nil {
		writeErr(w, http.StatusBadRequest, err)
		return
	}
	var out string
	if req.Raw != nil {
		if len(*req.Raw) > 64<<10 {
			writeErr(w, http.StatusBadRequest, errors.New("config too large"))
			return
		}
		out = strings.ReplaceAll(*req.Raw, "\r\n", "\n")
	} else {
		if v, ok := req.Values["wifi_ap_pass"]; ok && v != "" && len(v) != 8 {
			writeErr(w, http.StatusBadRequest, errors.New("the camera's hotspot password must be exactly 8 characters"))
			return
		}
		cur, _ := os.ReadFile(s.configPath())
		var err error
		out, err = updateConfigTxt(string(cur), req.Values)
		if err != nil {
			writeErr(w, http.StatusBadRequest, err)
			return
		}
	}
	if err := writeFileAtomic(s.configPath(), []byte(out)); err != nil {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, map[string]any{"ok": true, "values": configValues(parseConfigTxt(out))})
}

func (s *server) handleGPSList(w http.ResponseWriter, r *http.Request) {
	files, err := listGPSFiles(s.dev.SDRoot())
	if err != nil {
		writeErr(w, http.StatusInternalServerError, err)
		return
	}
	if files == nil {
		files = []gpsFile{}
	}
	writeJSON(w, files)
}

func (s *server) handleGPSFile(w http.ResponseWriter, r *http.Request) {
	p, ok := gpsPath(s.dev.SDRoot(), r.PathValue("name"))
	if !ok {
		writeErr(w, http.StatusBadRequest, errors.New("invalid name"))
		return
	}
	pts, err := parseGPSFile(p, 5000)
	if err != nil {
		writeErr(w, http.StatusNotFound, err)
		return
	}
	if pts == nil {
		pts = []gpsPoint{}
	}
	writeJSON(w, pts)
}
