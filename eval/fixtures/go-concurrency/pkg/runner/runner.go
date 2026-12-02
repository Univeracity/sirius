package runner

import "sync"

// RunSum sums values across goroutines (deliberately racy shared int for concurrency eval task).
func RunSum(values []int) int {
	total := 0
	var wg sync.WaitGroup
	for _, v := range values {
		wg.Add(1)
		go func(n int) {
			defer wg.Done()
			total += n
		}(v)
	}
	wg.Wait()
	return total
}
