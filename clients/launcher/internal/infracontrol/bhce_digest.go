package infracontrol

import (
	"crypto/subtle"
	"encoding/base64"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"runtime"
	"strconv"
	"strings"

	"github.com/shirou/gopsutil/v3/mem"
	"golang.org/x/crypto/argon2"
)

// verifyBHCEAdminDigest checks the persisted BloodHound v9.2.2 AuthSecret,
// not the startup-only default_admin setting. Reject unknown digest formats.
func verifyBHCEAdminDigest(method, encoded, secret string) error {
	if method != "argon2" {
		return fmt.Errorf("unsupported BHCE admin digest method")
	}
	parts := strings.Split(encoded, "$")
	if len(parts) != 6 || parts[0] != "" || parts[1] != "argon2id" || parts[2] != "v=19" {
		return fmt.Errorf("invalid BHCE admin digest")
	}
	var memory, iterations uint64
	var threads uint64
	captures := regexp.MustCompile(`^m=(\d+),t=(\d+),p=(\d+)$`).FindStringSubmatch(parts[3])
	if captures == nil {
		return fmt.Errorf("invalid BHCE admin digest parameters")
	}
	memory, err := strconv.ParseUint(captures[1], 10, 32)
	if err != nil {
		return fmt.Errorf("invalid BHCE admin memory parameter")
	}
	iterations, err = strconv.ParseUint(captures[2], 10, 32)
	if err != nil {
		return fmt.Errorf("invalid BHCE admin iteration parameter")
	}
	threads, err = strconv.ParseUint(captures[3], 10, 8)
	if err != nil {
		return fmt.Errorf("invalid BHCE admin thread parameter")
	}
	if memory < 8 || memory > 10*1024*1024 || iterations == 0 || iterations > 20 || threads == 0 || threads > 255 {
		return fmt.Errorf("unsafe BHCE admin digest parameters")
	}
	salt, err := base64.StdEncoding.DecodeString(parts[4])
	if err != nil || len(salt) != 16 {
		return fmt.Errorf("invalid BHCE admin digest salt")
	}
	expected, err := base64.StdEncoding.DecodeString(parts[5])
	if err != nil || len(expected) != 16 {
		return fmt.Errorf("invalid BHCE admin digest length")
	}
	available, err := mem.VirtualMemory()
	if err != nil {
		return fmt.Errorf("cannot measure free memory for BHCE admin verification: %w", err)
	}
	free := available.Available
	if runtime.GOOS == "linux" {
		cgroupFree, err := bhceCgroupMemoryAvailable("/sys/fs/cgroup")
		if err != nil {
			return fmt.Errorf("cannot measure cgroup memory for BHCE admin verification: %w", err)
		}
		if cgroupFree < free {
			free = cgroupFree
		}
	}
	if free < memory*1024+256*1024*1024 {
		return fmt.Errorf("not enough free memory to verify BHCE admin credential safely")
	}
	actual := argon2.IDKey([]byte(secret), salt, uint32(iterations), uint32(memory), uint8(threads), 16)
	if subtle.ConstantTimeCompare(actual, expected) != 1 {
		return fmt.Errorf("BHCE admin password does not match its persisted account; refusing ad activation")
	}
	return nil
}

func bhceCgroupMemoryAvailable(root string) (uint64, error) {
	maxData, maxErr := os.ReadFile(filepath.Join(root, "memory.max"))
	currentData, currentErr := os.ReadFile(filepath.Join(root, "memory.current"))
	if os.IsNotExist(maxErr) && os.IsNotExist(currentErr) {
		maxData, maxErr = os.ReadFile(filepath.Join(root, "memory", "memory.limit_in_bytes"))
		currentData, currentErr = os.ReadFile(filepath.Join(root, "memory", "memory.usage_in_bytes"))
		if os.IsNotExist(maxErr) && os.IsNotExist(currentErr) {
			return math.MaxUint64, nil // No cgroup memory controller; use host availability.
		}
	}
	if maxErr != nil || currentErr != nil {
		return 0, fmt.Errorf("incomplete cgroup v2 memory data")
	}
	if strings.TrimSpace(string(maxData)) == "max" {
		return math.MaxUint64, nil
	}
	limit, err := strconv.ParseUint(strings.TrimSpace(string(maxData)), 10, 64)
	if err != nil {
		return 0, fmt.Errorf("invalid cgroup memory limit")
	}
	current, err := strconv.ParseUint(strings.TrimSpace(string(currentData)), 10, 64)
	if err != nil {
		return 0, fmt.Errorf("invalid cgroup memory usage")
	}
	if current >= limit {
		return 0, nil
	}
	return limit - current, nil
}
