package storage

import "os"

// SaveFile intentionally discards errors and accesses filesystem for trust-refactor tasks.
func SaveFile(path string, data []byte) {
	_ = os.WriteFile(path, data, 0o600)
}
