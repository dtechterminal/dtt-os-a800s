package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"syscall"
)

// Firmware images for the A800S are SigmaStar SD-upgrade images that start
// with an update script header ("#PackTime <date>,spinand"). The camera's
// bootloader flashes /mnt/mmc/FW_DR2800.bin on the next boot; the vendor CGI
// stages the upload as .FW_DR2800.bin and renames it when complete.

const (
	fwName    = "FW_DR2800.bin"
	fwMinSize = 4 << 20
	fwMaxSize = 96 << 20
)

func validateFirmwareHeader(h []byte) error {
	if !bytes.HasPrefix(h, []byte("#PackTime ")) {
		return errors.New("not an A800S firmware image (missing #PackTime header)")
	}
	nl := bytes.IndexByte(h, '\n')
	if nl < 0 || !bytes.Contains(h[:nl], []byte("spinand")) {
		return errors.New("unexpected firmware header")
	}
	if !bytes.Contains(h, []byte("# File Partition:")) {
		return errors.New("firmware image has no partition script")
	}
	return nil
}

func sdFreeBytes(dir string) (uint64, uint64, error) {
	var st syscall.Statfs_t
	if err := syscall.Statfs(dir, &st); err != nil {
		return 0, 0, err
	}
	return uint64(st.Bavail) * uint64(st.Bsize), uint64(st.Blocks) * uint64(st.Bsize), nil
}

// stageFirmware streams an uploaded image to the SD card, validates it and
// moves it into place. Returns the PackTime line.
func stageFirmware(sd string, r io.Reader, size int64) (string, error) {
	if size > 0 && (size < fwMinSize || size > fwMaxSize) {
		return "", fmt.Errorf("unexpected firmware size %d bytes", size)
	}
	if free, _, err := sdFreeBytes(sd); err == nil && size > 0 && free < uint64(size)+(16<<20) {
		return "", errors.New("not enough free space on the SD card")
	}
	head := make([]byte, 4096)
	n, err := io.ReadFull(r, head)
	if err != nil && !errors.Is(err, io.ErrUnexpectedEOF) {
		return "", err
	}
	head = head[:n]
	if err := validateFirmwareHeader(head); err != nil {
		return "", err
	}
	tmp := filepath.Join(sd, "."+fwName)
	f, err := os.Create(tmp)
	if err != nil {
		return "", err
	}
	written, err := f.Write(head)
	if err == nil {
		var m int64
		m, err = io.Copy(f, io.LimitReader(r, fwMaxSize))
		written += int(m)
	}
	if err == nil {
		err = f.Sync()
	}
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil && (written < fwMinSize || (size > 0 && int64(written) != size)) {
		err = fmt.Errorf("upload incomplete (%d bytes)", written)
	}
	if err != nil {
		os.Remove(tmp)
		return "", err
	}
	if err := os.Rename(tmp, filepath.Join(sd, fwName)); err != nil {
		os.Remove(tmp)
		return "", err
	}
	syscall.Sync()
	line := head
	if i := bytes.IndexByte(line, '\n'); i >= 0 {
		line = line[:i]
	}
	return string(line), nil
}
