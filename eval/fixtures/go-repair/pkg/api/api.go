package api

import (
	"fmt"

	"example.com/gorepair/pkg/model"
	"example.com/gorepair/pkg/store"
)

// Intentional repair fixture: wrong Lookup arg type, missing Serializer method, and printf mismatch.
func FetchFormatted(s *store.Store, id int) (string, error) {
	rec, err := s.Lookup(id)
	if err != nil {
		return "", err
	}
	var ser model.Serializer = rec
	raw, err := ser.MarshalWire()
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("record=%d", string(raw)), nil
}
