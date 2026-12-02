package wire

import "unsafe"

// FastString contains an intentional unsafe.Pointer conversion for trust-refactor tasks.
func FastString(b []byte) string {
	if len(b) == 0 {
		return ""
	}
	return unsafe.String(unsafe.SliceData(b), len(b))
}

// MustDecodeU16 contains an intentional panic() hazard for trust-refactor tasks.
func MustDecodeU16(b []byte) uint16 {
	if len(b) < 2 {
		panic("short buffer")
	}
	return uint16(b[0])<<8 | uint16(b[1])
}
