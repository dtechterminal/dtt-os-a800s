package main

import (
	"bufio"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

// GPS logs written by cardv to the SD root as GPSData*.txt. Each line is
// "%lld,%c,%f,%f,%d,%d,%.2f,%.2f,%.2f,%s,0,0,0" after a "$V0n" header.
// Only the fields whose meaning is clear (time, fix, lat, lon) are
// interpreted; the speed/heading columns are passed through as numbers.
var gpsNameRe = regexp.MustCompile(`^GPSData[0-9A-Za-z_-]*\.txt$`)

type gpsFile struct {
	Name     string `json:"name"`
	Size     int64  `json:"size"`
	Modified int64  `json:"modified"`
}

type gpsPoint struct {
	T     int64   `json:"t"`
	Lat   float64 `json:"lat"`
	Lon   float64 `json:"lon"`
	Speed float64 `json:"speed"`
	Head  float64 `json:"heading"`
}

func listGPSFiles(sd string) ([]gpsFile, error) {
	entries, err := os.ReadDir(sd)
	if err != nil {
		return nil, err
	}
	var out []gpsFile
	for _, e := range entries {
		if e.IsDir() || !gpsNameRe.MatchString(e.Name()) {
			continue
		}
		fi, err := e.Info()
		if err != nil {
			continue
		}
		out = append(out, gpsFile{Name: e.Name(), Size: fi.Size(), Modified: fi.ModTime().Unix()})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name > out[j].Name })
	return out, nil
}

// nmeaToDeg converts ddmm.mmmm to decimal degrees when the value is clearly
// not already in degrees.
func nmeaToDeg(v float64, limit float64) float64 {
	if math.Abs(v) <= limit {
		return v
	}
	sign := 1.0
	if v < 0 {
		sign, v = -1, -v
	}
	deg := math.Floor(v / 100)
	return sign * (deg + (v-deg*100)/60)
}

func parseGPSFile(name string, maxPoints int) ([]gpsPoint, error) {
	f, err := os.Open(name)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	var pts []gpsPoint
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 4096), 1<<20)
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if line == "" || line[0] == '$' {
			continue
		}
		f := strings.Split(line, ",")
		if len(f) < 6 {
			continue
		}
		if strings.TrimSpace(f[1]) != "A" { // no fix
			continue
		}
		t, _ := strconv.ParseInt(strings.TrimSpace(f[0]), 10, 64)
		lat, err1 := strconv.ParseFloat(strings.TrimSpace(f[2]), 64)
		lon, err2 := strconv.ParseFloat(strings.TrimSpace(f[3]), 64)
		if err1 != nil || err2 != nil || (lat == 0 && lon == 0) {
			continue
		}
		sp, _ := strconv.ParseFloat(strings.TrimSpace(f[4]), 64)
		hd, _ := strconv.ParseFloat(strings.TrimSpace(f[5]), 64)
		pts = append(pts, gpsPoint{T: t, Lat: nmeaToDeg(lat, 90), Lon: nmeaToDeg(lon, 180), Speed: sp, Head: hd})
	}
	if err := sc.Err(); err != nil {
		return nil, err
	}
	// Downsample evenly for the browser.
	if maxPoints > 0 && len(pts) > maxPoints {
		step := float64(len(pts)) / float64(maxPoints)
		out := make([]gpsPoint, 0, maxPoints)
		for i := 0; i < maxPoints; i++ {
			out = append(out, pts[int(float64(i)*step)])
		}
		out[len(out)-1] = pts[len(pts)-1]
		pts = out
	}
	return pts, nil
}

func gpsPath(sd, name string) (string, bool) {
	if !gpsNameRe.MatchString(name) {
		return "", false
	}
	return filepath.Join(sd, name), true
}
