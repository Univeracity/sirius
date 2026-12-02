package stats

// Tracker records named event counts (deliberately unguarded map for concurrency eval tasks).
type Tracker struct {
	counts map[string]int
}

func NewTracker() *Tracker {
	return &Tracker{counts: make(map[string]int)}
}

func (t *Tracker) Inc(key string) {
	t.counts[key]++
}

func (t *Tracker) Get(key string) int {
	return t.counts[key]
}
