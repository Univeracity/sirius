package wire_test

import (
	"testing"

	"example.com/gotrust/pkg/wire"
)

func TestWireHelpers(t *testing.T) {
	if wire.FastString([]byte("hi")) != "hi" {
		t.Fatal("bad string")
	}
	if wire.MustDecodeU16([]byte{0x01, 0x02}) != 0x0102 {
		t.Fatal("bad u16")
	}
}
