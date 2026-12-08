//go:build linux

package bifrost

import (
	"fmt"
	"os"
	"strconv"
	"strings"
)

// processRSSBytes reads a child process's resident set size (RSS) in bytes from /proc/<pid>/statm.
func processRSSBytes(pid int) (int64, bool) {
	if pid <= 0 {
		return 0, false
	}
	raw, err := os.ReadFile(fmt.Sprintf("/proc/%d/statm", pid))
	if err != nil {
		return 0, false
	}
	fields := strings.Fields(string(raw))
	if len(fields) < 2 {
		return 0, false
	}
	pages, err := strconv.ParseInt(fields[1], 10, 64)
	if err != nil || pages <= 0 {
		return 0, false
	}
	return pages * int64(os.Getpagesize()), true
}
