package main

import (
	"errors"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

// config.txt on the SD card is read at boot by the 350d custom firmware
// (Wi-Fi AP/STA, telnet, ftp, time sync). camweb edits it in place and keeps
// comments, ordering and unknown keys.

var configKeyRe = regexp.MustCompile(`^[a-z][a-z0-9_]{0,40}$`)

// Known keys, shown as a form in the UI.
var configKnownKeys = []string{
	"wifi_mode", "wifi_ap_ssid", "wifi_ap_pass", "wifi_ap_band",
	"wifi_sta_ssid", "wifi_sta_pass", "wifi_sta_band", "wifi_sta_ip", "wifi_sta_gateway",
	"wifi_sta_freq_list", "wifi_sta_time_sync", "gps_time_sync", "timezone", "telnet", "ftpd",
	"camweb_password",
}

type configLine struct {
	raw     string
	key     string
	value   string
	comment string // including leading whitespace and '#'
}

func parseConfigTxt(s string) []configLine {
	var out []configLine
	s = strings.ReplaceAll(s, "\r\n", "\n")
	for _, raw := range strings.Split(strings.TrimRight(s, "\n"), "\n") {
		l := configLine{raw: raw}
		body := raw
		if i := strings.Index(body, "#"); i >= 0 {
			// keep whitespace before '#' with the comment
			j := i
			for j > 0 && (body[j-1] == ' ' || body[j-1] == '\t') {
				j--
			}
			l.comment = body[j:]
			body = body[:j]
		}
		if k, v, ok := strings.Cut(body, "="); ok {
			k = strings.TrimSpace(k)
			if configKeyRe.MatchString(k) {
				l.key, l.value = k, strings.TrimSpace(v)
			}
		}
		out = append(out, l)
	}
	return out
}

func configValues(lines []configLine) map[string]string {
	m := map[string]string{}
	for _, l := range lines {
		if l.key != "" {
			m[l.key] = l.value
		}
	}
	return m
}

func validConfigValue(v string) bool {
	return len(v) <= 128 && !strings.ContainsAny(v, "\n\r#")
}

// updateConfigTxt applies updates (empty value removes the key).
func updateConfigTxt(s string, updates map[string]string) (string, error) {
	for k, v := range updates {
		if !configKeyRe.MatchString(k) {
			return "", errors.New("invalid key " + k)
		}
		if !validConfigValue(v) {
			return "", errors.New("invalid value for " + k)
		}
	}
	lines := parseConfigTxt(s)
	done := map[string]bool{}
	var out []string
	for _, l := range lines {
		if l.key == "" {
			out = append(out, l.raw)
			continue
		}
		v, ok := updates[l.key]
		if !ok {
			out = append(out, l.raw)
			continue
		}
		if done[l.key] || v == "" {
			done[l.key] = true
			continue // drop duplicates / removed keys
		}
		done[l.key] = true
		out = append(out, l.key+"="+v+l.comment)
	}
	for _, k := range configKnownKeys { // stable order for new keys
		if v, ok := updates[k]; ok && !done[k] && v != "" {
			out = append(out, k+"="+v)
			done[k] = true
		}
	}
	for k, v := range updates {
		if !done[k] && v != "" {
			out = append(out, k+"="+v)
		}
	}
	return strings.Join(out, "\n") + "\n", nil
}

// writeFileAtomic writes via a temp file and rename (works on FAT).
func writeFileAtomic(name string, data []byte) error {
	tmp := filepath.Join(filepath.Dir(name), ".camweb-"+filepath.Base(name)+".tmp")
	if err := os.WriteFile(tmp, data, 0644); err != nil {
		return err
	}
	f, err := os.Open(tmp)
	if err == nil {
		f.Sync()
		f.Close()
	}
	if err := os.Rename(tmp, name); err != nil {
		os.Remove(tmp)
		return err
	}
	return nil
}
