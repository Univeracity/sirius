//go:build linux

package main

import "syscall"

func openAt(dirfd int, name string, flags int, mode uint32) (int, error) {
	if !isSinglePathComponent(name) {
		return -1, syscall.EINVAL
	}
	return syscall.Openat(dirfd, name, flags, mode)
}

func fstatAtNoFollow(dirfd int, name string) (syscall.Stat_t, error) {
	if !isSinglePathComponent(name) {
		return syscall.Stat_t{}, syscall.EINVAL
	}
	// On Linux, `openat` with O_PATH|O_NOFOLLOW + fstat avoids any race without external packages.
	const oPath = 0x200000 // Linux O_PATH
	fd, err := syscall.Openat(dirfd, name, oPath|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
	if err != nil {
		return syscall.Stat_t{}, err
	}
	defer closeFdBestEffort(fd)
	var st syscall.Stat_t
	if err := syscall.Fstat(fd, &st); err != nil {
		return syscall.Stat_t{}, err
	}
	return st, nil
}

func statCtime(st syscall.Stat_t) (int64, int64) {
	return int64(st.Ctim.Sec), int64(st.Ctim.Nsec)
}
