package infracontrol

import (
	"crypto/subtle"
	"encoding/base64"
	"fmt"
	"math"
	"os"
	"path"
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
		cgroupFree, err := bhceCgroupMemoryAvailable("/sys/fs/cgroup", "/proc/self/cgroup", "/proc/self/mountinfo")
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

func bhceCgroupMemoryAvailable(root, membershipPath, mountinfoPath string) (uint64, error) {
	membership, err := os.ReadFile(membershipPath)
	if err != nil {
		return 0, fmt.Errorf("read cgroup membership: %w", err)
	}
	var group, controller string
	for _, line := range strings.Split(strings.TrimSpace(string(membership)), "\n") {
		fields := strings.SplitN(line, ":", 3)
		if len(fields) != 3 {
			return 0, fmt.Errorf("invalid cgroup membership")
		}
		if fields[0] == "0" && fields[1] == "" {
			group, controller = fields[2], "v2"
			break
		}
		for _, name := range strings.Split(fields[1], ",") {
			if name == "memory" {
				group, controller = fields[2], "v1"
			}
		}
	}
	if controller == "" {
		return math.MaxUint64, nil
	}
	if !strings.HasPrefix(group, "/") || strings.Contains(group, "..") {
		return 0, fmt.Errorf("invalid cgroup path")
	}
	base := root
	limitName, usageName := "memory.max", "memory.current"
	if controller == "v1" {
		base = filepath.Join(root, "memory")
		limitName, usageName = "memory.limit_in_bytes", "memory.usage_in_bytes"
	}
	mountinfo, err := os.ReadFile(mountinfoPath)
	if err != nil {
		return 0, fmt.Errorf("read cgroup mount: %w", err)
	}
	mountRoot := ""
	for _, line := range strings.Split(strings.TrimSpace(string(mountinfo)), "\n") {
		sides := strings.SplitN(line, " - ", 2)
		if len(sides) != 2 {
			continue
		}
		left, right := strings.Fields(sides[0]), strings.Fields(sides[1])
		if len(left) < 5 || len(right) < 1 || left[4] != base {
			continue
		}
		if controller == "v2" && right[0] != "cgroup2" || controller == "v1" && right[0] != "cgroup" {
			continue
		}
		if mountRoot != "" {
			return 0, fmt.Errorf("ambiguous cgroup mount")
		}
		mountRoot = left[3]
	}
	if mountRoot == "" || !strings.HasPrefix(mountRoot, "/") || strings.Contains(mountRoot, "..") {
		return 0, fmt.Errorf("cgroup memory mount unavailable")
	}
	group = path.Clean(group)
	mountRoot = path.Clean(mountRoot)
	if group != mountRoot && mountRoot != "/" && !strings.HasPrefix(group, mountRoot+"/") {
		return 0, fmt.Errorf("cgroup process is outside memory mount")
	}
	relativeGroup := strings.TrimPrefix(group, mountRoot)
	if mountRoot == "/" {
		relativeGroup = group
	}
	free := uint64(math.MaxUint64)
	measured := false
	for relative := strings.TrimPrefix(relativeGroup, "/"); ; relative = path.Dir(relative) {
		dir := filepath.Join(base, relative)
		limitData, limitErr := os.ReadFile(filepath.Join(dir, limitName))
		usageData, usageErr := os.ReadFile(filepath.Join(dir, usageName))
		if os.IsNotExist(limitErr) && os.IsNotExist(usageErr) {
			// The memory controller may omit both files at an ancestor.
		} else if limitErr != nil || usageErr != nil {
			return 0, fmt.Errorf("incomplete cgroup memory data")
		} else {
			measured = true
			limitText := strings.TrimSpace(string(limitData))
			if limitText != "max" {
				limit, err := strconv.ParseUint(limitText, 10, 64)
				if err != nil {
					return 0, fmt.Errorf("invalid cgroup memory limit")
				}
				usage, err := strconv.ParseUint(strings.TrimSpace(string(usageData)), 10, 64)
				if err != nil {
					return 0, fmt.Errorf("invalid cgroup memory usage")
				}
				remaining := uint64(0)
				if usage < limit {
					remaining = limit - usage
				}
				if remaining < free {
					free = remaining
				}
			}
		}
		if relative == "." {
			break
		}
	}
	if !measured {
		return 0, fmt.Errorf("cgroup memory data unavailable")
	}
	return free, nil
}
