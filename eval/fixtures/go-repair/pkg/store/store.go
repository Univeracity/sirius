package store

import (
	"errors"

	"example.com/gorepair/pkg/model"
)

// Store holds records in memory.
type Store struct {
	items map[string]model.Record
}

func New() *Store {
	return &Store{items: make(map[string]model.Record)}
}

// Lookup finds a record by ID.
func (s *Store) Lookup(id string) (model.Record, error) {
	rec, ok := s.items[id]
	if !ok {
		return model.Record{}, errors.New("not found")
	}
	return rec, nil
}
