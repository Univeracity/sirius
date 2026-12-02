package stats_test

import (
	"testing"

	"example.com/goconc/pkg/stats"
)

func TestTrackerBasic(t *testing.T) {
	tr := stats.NewTracker()
	tr.Inc("hits")
	if tr.Get("hits") != 1 {
		t.Fatalf("expected 1, got %d", tr.Get("hits"))
	}
}
