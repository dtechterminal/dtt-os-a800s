package main

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Recording folders on the SD card (from libDCF / Config.cgi).
var categories = []string{"Normal", "Event", "Parking", "Lapse", "Photo"}
var cameras = map[string]string{"front": "Front", "rear": "Back"}

func validCategory(c string) bool {
	for _, x := range categories {
		if x == c {
			return true
		}
	}
	return false
}

// fileNameRe matches "%2s%4d%02d%02d-%02d%02d%02d-%06d%c.%s",
// e.g. NO20260204-112820-000123F.mp4
var fileNameRe = regexp.MustCompile(`^([A-Z]{2})(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})-(\d{6})([A-Z])\.(mp4|MP4|jpg|JPG|ts|TS)$`)

type MediaFile struct {
	Name     string  `json:"name"`
	Path     string  `json:"path"` // relative to SD root, forward slashes
	Sub      string  `json:"sub,omitempty"`
	Size     int64   `json:"size"`
	Modified int64   `json:"modified"` // unix seconds
	Time     string  `json:"time,omitempty"`
	Kind     string  `json:"kind"` // video | photo
	Duration float64 `json:"duration,omitempty"`
}

func parseNameTime(name string) string {
	m := fileNameRe.FindStringSubmatch(name)
	if m == nil {
		return ""
	}
	return fmt.Sprintf("%s-%s-%sT%s:%s:%s", m[2], m[3], m[4], m[5], m[6], m[7])
}

func mediaKind(name string) string {
	switch strings.ToLower(path.Ext(name)) {
	case ".mp4", ".ts", ".mov":
		return "video"
	case ".jpg", ".jpeg":
		return "photo"
	}
	return ""
}

// listMedia lists one category/camera folder, newest first.
func listMedia(sd, category, cam string, offset, limit int) ([]MediaFile, int, error) {
	if !validCategory(category) {
		return nil, 0, errors.New("unknown category")
	}
	camDir, ok := cameras[cam]
	if !ok {
		return nil, 0, errors.New("unknown camera")
	}
	dir := filepath.Join(sd, category, camDir)
	entries, err := os.ReadDir(dir)
	if errors.Is(err, os.ErrNotExist) {
		return []MediaFile{}, 0, nil
	}
	if err != nil {
		return nil, 0, err
	}
	var names []string
	for _, e := range entries {
		if e.IsDir() || strings.HasPrefix(e.Name(), ".") || mediaKind(e.Name()) == "" {
			continue
		}
		names = append(names, e.Name())
	}
	sort.Slice(names, func(i, j int) bool {
		ti, tj := parseNameTime(names[i]), parseNameTime(names[j])
		if ti != tj {
			return ti > tj
		}
		return names[i] > names[j]
	})
	total := len(names)
	if offset > total {
		offset = total
	}
	end := total
	if limit > 0 && offset+limit < total {
		end = offset + limit
	}
	out := make([]MediaFile, 0, end-offset)
	for _, n := range names[offset:end] {
		full := filepath.Join(dir, n)
		fi, err := os.Stat(full)
		if err != nil {
			continue
		}
		mf := MediaFile{
			Name:     n,
			Path:     path.Join(category, camDir, n),
			Size:     fi.Size(),
			Modified: fi.ModTime().Unix(),
			Time:     parseNameTime(n),
			Kind:     mediaKind(n),
		}
		// Low-resolution companion stream written by the camera for previews.
		sub := filepath.Join(sd, category, ".s_"+camDir, n)
		if _, err := os.Stat(sub); err == nil {
			mf.Sub = path.Join(category, ".s_"+camDir, n)
		}
		if mf.Kind == "video" {
			if d, err := mp4Duration(full); err == nil {
				mf.Duration = d
			}
		}
		out = append(out, mf)
	}
	return out, total, nil
}

// resolveMediaPath maps an API path to a file inside an allowed SD folder.
// Only recording folders (and their .s_ preview folders) and GPS logs are
// reachable; everything else on the card stays private.
func resolveMediaPath(sd, rel string) (string, error) {
	rel = strings.TrimPrefix(path.Clean("/"+rel), "/")
	if rel == "" || strings.Contains(rel, "..") {
		return "", errors.New("invalid path")
	}
	parts := strings.Split(rel, "/")
	switch {
	case len(parts) == 1 && gpsNameRe.MatchString(parts[0]):
	case len(parts) == 3 && validCategory(parts[0]):
		folder := strings.TrimPrefix(parts[1], ".s_")
		if folder != "Front" && folder != "Back" {
			return "", errors.New("invalid folder")
		}
		if mediaKind(parts[2]) == "" || strings.HasPrefix(parts[2], ".") {
			return "", errors.New("invalid file")
		}
	default:
		return "", errors.New("path not allowed")
	}
	return filepath.Join(sd, filepath.FromSlash(rel)), nil
}

// deleteMedia removes a recording and its preview companion.
// It refuses files that may still be written by the recorder.
func deleteMedia(sd, rel string, recording bool, now time.Time) error {
	full, err := resolveMediaPath(sd, rel)
	if err != nil {
		return err
	}
	parts := strings.Split(strings.TrimPrefix(path.Clean("/"+rel), "/"), "/")
	if len(parts) != 3 || strings.HasPrefix(parts[1], ".s_") {
		return errors.New("only recordings can be deleted")
	}
	fi, err := os.Stat(full)
	if err != nil {
		return err
	}
	if recording && now.Sub(fi.ModTime()) < 90*time.Second {
		return errors.New("file is still being recorded")
	}
	if err := os.Remove(full); err != nil {
		return err
	}
	sub := filepath.Join(sd, parts[0], ".s_"+parts[1], parts[2])
	if _, err := os.Stat(sub); err == nil {
		os.Remove(sub)
	}
	return nil
}

// mp4Duration reads mvhd from the moov box without loading the file.
func mp4Duration(name string) (float64, error) {
	f, err := os.Open(name)
	if err != nil {
		return 0, err
	}
	defer f.Close()
	fi, err := f.Stat()
	if err != nil {
		return 0, err
	}
	moov, size, err := findBox(f, 0, fi.Size(), "moov")
	if err != nil {
		return 0, err
	}
	mvhd, _, err := findBox(f, moov, moov+size, "mvhd")
	if err != nil {
		return 0, err
	}
	var hdr [32]byte
	if _, err := f.ReadAt(hdr[:], mvhd); err != nil {
		return 0, err
	}
	if hdr[0] == 1 {
		ts := binary.BigEndian.Uint32(hdr[20:24])
		dur := binary.BigEndian.Uint64(hdr[24:32])
		if ts == 0 {
			return 0, errors.New("zero timescale")
		}
		return float64(dur) / float64(ts), nil
	}
	ts := binary.BigEndian.Uint32(hdr[12:16])
	dur := binary.BigEndian.Uint32(hdr[16:20])
	if ts == 0 {
		return 0, errors.New("zero timescale")
	}
	return float64(dur) / float64(ts), nil
}

// findBox scans sibling boxes in [start,end) and returns the payload offset
// and payload size of the first box of type typ.
func findBox(r io.ReaderAt, start, end int64, typ string) (int64, int64, error) {
	var h [16]byte
	for off := start; off+8 <= end; {
		if _, err := r.ReadAt(h[:8], off); err != nil {
			return 0, 0, err
		}
		size := int64(binary.BigEndian.Uint32(h[:4]))
		hdr := int64(8)
		switch size {
		case 1:
			if _, err := r.ReadAt(h[8:16], off+8); err != nil {
				return 0, 0, err
			}
			size = int64(binary.BigEndian.Uint64(h[8:16]))
			hdr = 16
		case 0:
			size = end - off
		}
		if size < hdr {
			return 0, 0, errors.New("bad box size")
		}
		if string(h[4:8]) == typ {
			return off + hdr, size - hdr, nil
		}
		off += size
	}
	return 0, 0, fmt.Errorf("box %s not found", typ)
}

type folderSummary struct {
	Category string `json:"category"`
	Camera   string `json:"camera"`
	Count    int    `json:"count"`
	Bytes    int64  `json:"bytes"`
}

func summarizeMedia(sd string) []folderSummary {
	var out []folderSummary
	for _, c := range categories {
		for cam, dir := range cameras {
			entries, err := os.ReadDir(filepath.Join(sd, c, dir))
			fs := folderSummary{Category: c, Camera: cam}
			if err == nil {
				for _, e := range entries {
					if e.IsDir() || mediaKind(e.Name()) == "" || strings.HasPrefix(e.Name(), ".") {
						continue
					}
					fs.Count++
					if fi, err := e.Info(); err == nil {
						fs.Bytes += fi.Size()
					}
				}
			}
			out = append(out, fs)
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Category != out[j].Category {
			return out[i].Category < out[j].Category
		}
		return out[i].Camera < out[j].Camera
	})
	return out
}
