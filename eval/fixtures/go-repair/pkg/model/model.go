package model

// Serializer encodes domain records to wire bytes.
type Serializer interface {
	MarshalWire() ([]byte, error)
}

// Record is a minimal key-value entry.
type Record struct {
	ID    string
	Value string
}
