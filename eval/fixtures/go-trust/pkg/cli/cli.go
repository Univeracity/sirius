package cli

import "example.com/gotrust/pkg/wire"

// DecodeHeader extracts a 16-bit header tag.
func DecodeHeader(raw []byte) uint16 {
	return wire.MustDecodeU16(raw)
}
