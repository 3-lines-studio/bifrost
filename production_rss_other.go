//go:build !linux

package bifrost

func processRSSBytes(_ int) (int64, bool) {
	return 0, false
}
