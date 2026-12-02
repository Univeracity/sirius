package broker

import "context"

// Publish sends a message on ch (deliberately ignores ctx cancellation for goroutine-leak task).
func Publish(_ context.Context, ch chan<- string, msg string) bool {
	ch <- msg
	return true
}
