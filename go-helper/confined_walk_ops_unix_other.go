//go:build unix && !linux

package main

import "syscall"

func openAt(dirfd int, name string, flags int, mode uint32) (int, error) {
	return openAtViaFchdir(dirfd, name, flags, mode)
}

func fstatAtNoFollow(dirfd int, name string) (syscall.Stat_t, error) {
	return fstatAtNoFollowViaFchdir(dirfd, name)
}

func statCtime(st syscall.Stat_t) (int64, int64) {
	return int64(st.Ctimespec.Sec), int64(st.Ctimespec.Nsec)
}
