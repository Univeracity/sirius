//! Minimal, audited Unix file-descriptor wrappers for descriptor-confined I/O.
//!
//! All raw `libc` directory/file descriptor operations used by `root.rs` and `artifacts.rs`
//! are centralized here behind `BorrowedFd` / `OwnedFd` APIs so callers stay safe Rust.

use std::ffi::CStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// Opens a directory by path with `O_RDONLY | O_DIRECTORY | O_CLOEXEC` (and `O_NOFOLLOW`
/// when `nofollow` is true).
pub(crate) fn open_dir(path: &CStr, nofollow: bool) -> io::Result<OwnedFd> {
    let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    if nofollow {
        flags |= libc::O_NOFOLLOW;
    }
    // SAFETY: `path` is a valid NUL-terminated C string and `O_CREAT` is not set.
    let fd = unsafe { libc::open(path.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd >= 0` was freshly returned by `libc::open` and has no other owner.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens a direct child directory relative to `dir` without following symlinks.
pub(crate) fn openat_dir_nofollow(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is a live open directory fd, `name` is NUL-terminated, and `O_CREAT` is unset.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd >= 0` was freshly returned by `libc::openat` and has no other owner.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens a direct child file read-only without following symlinks and with `O_NONBLOCK` so
/// FIFOs/special files never block before `fstat` verifies `S_IFREG`.
pub(crate) fn openat_file_readonly_nofollow_nonblock(
    dir: BorrowedFd<'_>,
    name: &CStr,
) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is a live open directory fd, `name` is NUL-terminated, and `O_CREAT` is unset.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd >= 0` was freshly returned by `libc::openat` and has no other owner.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Atomically creates a new exclusive child file relative to `dir` without following symlinks.
pub(crate) fn openat_create_excl_nofollow(
    dir: BorrowedFd<'_>,
    name: &CStr,
    mode: u32,
) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is a live open directory fd, `name` is NUL-terminated, and `mode` is promoted
    // to `libc::c_uint` matching variadic `openat` C promotion rules.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd >= 0` was freshly created by `libc::openat` and has no other owner.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Calls `fstat(2)` on a live file descriptor.
pub(crate) fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is a valid open descriptor and `stat.as_mut_ptr()` points to writable memory.
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `libc::fstat` succeeded and fully initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

/// Calls `fstatat(2)` with `AT_SYMLINK_NOFOLLOW` relative to `dir`.
pub(crate) fn fstatat_nofollow(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir` is a valid open directory fd, `name` is NUL-terminated, and
    // `stat.as_mut_ptr()` points to writable memory.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `libc::fstatat` succeeded and fully initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

/// Creates a child directory relative to `dir`.
pub(crate) fn mkdirat(dir: BorrowedFd<'_>, name: &CStr, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `dir` is a valid open directory fd and `name` is NUL-terminated.
    let rc = unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), mode) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creates a hard link relative to open directory descriptors without following symlinks.
pub(crate) fn linkat(
    old_dir: BorrowedFd<'_>,
    old_name: &CStr,
    new_dir: BorrowedFd<'_>,
    new_name: &CStr,
) -> io::Result<()> {
    // SAFETY: both directory fds are valid and both C strings are NUL-terminated.
    let rc = unsafe {
        libc::linkat(
            old_dir.as_raw_fd(),
            old_name.as_ptr(),
            new_dir.as_raw_fd(),
            new_name.as_ptr(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Atomically renames a child entry relative to open directory descriptors.
pub(crate) fn renameat(
    old_dir: BorrowedFd<'_>,
    old_name: &CStr,
    new_dir: BorrowedFd<'_>,
    new_name: &CStr,
) -> io::Result<()> {
    // SAFETY: both directory fds are valid and both C strings are NUL-terminated.
    let rc = unsafe {
        libc::renameat(
            old_dir.as_raw_fd(),
            old_name.as_ptr(),
            new_dir.as_raw_fd(),
            new_name.as_ptr(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Unlinks a file entry relative to `dir`.
pub(crate) fn unlinkat(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    // SAFETY: `dir` is a valid open directory fd and `name` is NUL-terminated.
    let rc = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Enumerates direct child entry names (excluding `.` and `..`) of an open directory fd without
/// disturbing the caller's descriptor position.
pub(crate) fn read_dir_names(dir: BorrowedFd<'_>) -> io::Result<Vec<Vec<u8>>> {
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            // SAFETY: `DirGuard` is only constructed from a non-null `DIR*` returned by
            // `fdopendir` and dropped once.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    // SAFETY: `dir` is a live open directory fd; `F_DUPFD_CLOEXEC` duplicates it with `FD_CLOEXEC`.
    let dup_fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `dup_fd >= 0` is uniquely owned here; on success `fdopendir` takes ownership of it.
    let dir_ptr = unsafe { libc::fdopendir(dup_fd) };
    if dir_ptr.is_null() {
        let err = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `dup_fd` remains open and uniquely owned by us.
        unsafe {
            libc::close(dup_fd);
        }
        return Err(err);
    }

    let _guard = DirGuard(dir_ptr);
    // SAFETY: `dir_ptr` is a live `DIR*` owned by `_guard`.
    unsafe {
        libc::rewinddir(dir_ptr);
    }

    let mut names = Vec::new();
    loop {
        // SAFETY: `dir_ptr` is a live `DIR*` and is not accessed concurrently.
        let entry = unsafe { libc::readdir(dir_ptr) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `entry` is non-null and `d_name` is a NUL-terminated C string valid until the
        // next `readdir`/`closedir` call on `dir_ptr`.
        let c_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let bytes = c_name.to_bytes();
        if bytes.is_empty() || bytes == b"." || bytes == b".." {
            continue;
        }
        names.push(bytes.to_vec());
    }
    Ok(names)
}

#[cfg(test)]
pub(crate) fn mkfifo(path: &CStr, mode: libc::mode_t) -> io::Result<()> {
    // SAFETY: `path` is a valid NUL-terminated C string.
    let rc = unsafe { libc::mkfifo(path.as_ptr(), mode) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::fs;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn fresh_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "sirius_unix_fd_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn nofollow_rejects_symlinked_files_and_dirs_with_eloop() {
        let base = fresh_dir("symlink");
        let real_dir = base.join("real_dir");
        fs::create_dir_all(&real_dir).unwrap();
        let real_file = real_dir.join("secret.rs");
        fs::write(&real_file, "pub fn ok() {}\n").unwrap();

        let sym_dir = base.join("sym_dir");
        symlink(&real_dir, &sym_dir).unwrap();
        let sym_file = base.join("sym_file.rs");
        symlink(&real_file, &sym_file).unwrap();

        let c_sym_dir = CString::new(sym_dir.as_os_str().as_bytes()).unwrap();
        let err = open_dir(&c_sym_dir, true).unwrap_err();
        assert!(
            matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)),
            "expected ELOOP or ENOTDIR for O_DIRECTORY|O_NOFOLLOW on symlink, got: {err}"
        );

        let c_base = CString::new(base.as_os_str().as_bytes()).unwrap();
        let base_fd = open_dir(&c_base, true).unwrap();

        let c_sym_dir_name = CString::new("sym_dir").unwrap();
        let dir_err = openat_dir_nofollow(base_fd.as_fd(), &c_sym_dir_name).unwrap_err();
        assert!(
            matches!(
                dir_err.raw_os_error(),
                Some(libc::ELOOP) | Some(libc::ENOTDIR)
            ),
            "expected ELOOP or ENOTDIR for openat_dir_nofollow on symlink, got: {dir_err}"
        );

        let c_sym_file_name = CString::new("sym_file.rs").unwrap();
        let file_err =
            openat_file_readonly_nofollow_nonblock(base_fd.as_fd(), &c_sym_file_name).unwrap_err();
        assert_eq!(file_err.raw_os_error(), Some(libc::ELOOP));

        let st = fstatat_nofollow(base_fd.as_fd(), &c_sym_file_name).unwrap();
        assert_eq!(st.st_mode & libc::S_IFMT, libc::S_IFLNK);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fifo_opens_nonblocking_and_is_distinguished_from_regular_file() {
        let base = fresh_dir("fifo");
        let fifo = base.join("pipe.rs");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        mkfifo(&c_fifo, 0o600).unwrap();

        let c_base = CString::new(base.as_os_str().as_bytes()).unwrap();
        let base_fd = open_dir(&c_base, true).unwrap();
        let c_name = CString::new("pipe.rs").unwrap();

        let t0 = Instant::now();
        let fd = openat_file_readonly_nofollow_nonblock(base_fd.as_fd(), &c_name).unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "FIFO open should not block"
        );
        let st = fstat(fd.as_fd()).unwrap();
        assert_eq!(st.st_mode & libc::S_IFMT, libc::S_IFIFO);
        assert_ne!(st.st_mode & libc::S_IFMT, libc::S_IFREG);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mkdirat_create_link_rename_unlink_and_readdir_round_trip() {
        let base = fresh_dir("ops");
        let c_base = CString::new(base.as_os_str().as_bytes()).unwrap();
        let base_fd = open_dir(&c_base, true).unwrap();

        let c_sub = CString::new("sub").unwrap();
        mkdirat(base_fd.as_fd(), &c_sub, 0o755).unwrap();
        let sub_fd = openat_dir_nofollow(base_fd.as_fd(), &c_sub).unwrap();

        let c_tmp = CString::new(".tmp").unwrap();
        let c_final = CString::new("final.txt").unwrap();
        let c_final2 = CString::new("final2.txt").unwrap();

        let f_fd = openat_create_excl_nofollow(sub_fd.as_fd(), &c_tmp, 0o644).unwrap();
        let mut file = fs::File::from(f_fd);
        file.write_all(b"hello").unwrap();
        drop(file);

        linkat(sub_fd.as_fd(), &c_tmp, sub_fd.as_fd(), &c_final).unwrap();
        // Second linkat to same name must fail with EEXIST.
        let dup_err = linkat(sub_fd.as_fd(), &c_tmp, sub_fd.as_fd(), &c_final).unwrap_err();
        assert_eq!(dup_err.raw_os_error(), Some(libc::EEXIST));

        renameat(sub_fd.as_fd(), &c_tmp, sub_fd.as_fd(), &c_final2).unwrap();
        unlinkat(sub_fd.as_fd(), &c_final2).unwrap();

        let mut names = read_dir_names(sub_fd.as_fd()).unwrap();
        names.sort();
        assert_eq!(names, vec![b"final.txt".to_vec()]);

        let _ = fs::remove_dir_all(&base);
    }
}
