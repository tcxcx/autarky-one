use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FleetLockError {
    #[error("fleet brain already running (lock held at {path})")]
    AlreadyRunning { path: PathBuf },
    #[error("fleet lock I/O error: {0}")]
    Io(#[from] io::Error),
}

pub struct FleetLockGuard {
    file: File,
    path: PathBuf,
}

impl std::fmt::Debug for FleetLockGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetLockGuard")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl FleetLockGuard {
    pub fn acquire(lock_path: &Path) -> Result<Self, FleetLockError> {
        let parent = lock_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        crate::fs_util::ensure_private_dir(parent)?;

        if let Ok(meta) = std::fs::symlink_metadata(lock_path) {
            if meta.file_type().is_symlink() {
                return Err(FleetLockError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing to acquire lock on symlink {}", lock_path.display()),
                )));
            }
            if !meta.is_file() {
                return Err(FleetLockError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("lock path is not a regular file: {}", lock_path.display()),
                )));
            }
        }

        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }

        let file = opts.open(lock_path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(FleetLockError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("lock path is not a regular file: {}", lock_path.display()),
            )));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::io::AsRawFd;

            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                return match err.raw_os_error() {
                    Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                        Err(FleetLockError::AlreadyRunning {
                            path: lock_path.to_path_buf(),
                        })
                    }
                    _ => Err(FleetLockError::Io(err)),
                };
            }
        }

        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
            use windows_sys::Win32::Storage::FileSystem::{
                LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            };

            let mut overlapped = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                LockFileEx(
                    file.as_raw_handle(),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut overlapped,
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                return match err.raw_os_error() {
                    Some(code) if code == ERROR_LOCK_VIOLATION as i32 => {
                        Err(FleetLockError::AlreadyRunning {
                            path: lock_path.to_path_buf(),
                        })
                    }
                    _ => Err(FleetLockError::Io(err)),
                };
            }
        }

        Ok(Self {
            file,
            path: lock_path.to_path_buf(),
        })
    }

    pub fn is_lock_held(path: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let Ok(file) = opts.open(path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
                return false;
            }
            let code = io::Error::last_os_error().raw_os_error();
            matches!(code, Some(c) if c == libc::EWOULDBLOCK || c == libc::EAGAIN)
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
            use windows_sys::Win32::Storage::FileSystem::{
                LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            };
            let mut overlapped = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                LockFileEx(
                    file.as_raw_handle(),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                let _ = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut overlapped) };
                return false;
            }
            io::Error::last_os_error().raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = file;
            false
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FleetLockGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
            let mut overlapped = unsafe { std::mem::zeroed() };
            let _ = unsafe { UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &mut overlapped) };
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = &self.file;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use rand_core::{OsRng, RngCore};
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(label: &str) -> PathBuf {
        let mut nonce = [0u8; 4];
        OsRng.fill_bytes(&mut nonce);
        std::env::temp_dir().join(format!(
            "autarky-fleet-lock-{label}-{}-{:08x}",
            std::process::id(),
            u32::from_le_bytes(nonce)
        ))
    }

    #[test]
    fn flock_rejects_duplicate_releases_on_drop_and_isolates_distinct_fleets() {
        let base = temp_dir("acquire");
        let _ = std::fs::remove_dir_all(&base);
        let alpha_path = base.join("alpha").join("brain.lock");
        let beta_path = base.join("beta").join("brain.lock");

        let guard_alpha = FleetLockGuard::acquire(&alpha_path).expect("first alpha acquire");
        assert!(FleetLockGuard::is_lock_held(&alpha_path));
        assert!(!FleetLockGuard::is_lock_held(&beta_path));
        assert_eq!(guard_alpha.path(), alpha_path.as_path());
        let dir_mode = std::fs::metadata(alpha_path.parent().expect("parent"))
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&alpha_path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        let dup = FleetLockGuard::acquire(&alpha_path).expect_err("second alpha acquire must fail");
        assert!(matches!(
            dup,
            FleetLockError::AlreadyRunning { ref path } if path == &alpha_path
        ));

        let guard_beta = FleetLockGuard::acquire(&beta_path).expect("distinct fleet acquires");
        assert_eq!(guard_beta.path(), beta_path.as_path());

        drop(guard_alpha);
        assert!(!FleetLockGuard::is_lock_held(&alpha_path));
        let reacquired = FleetLockGuard::acquire(&alpha_path).expect("reacquire after drop");
        assert_eq!(reacquired.path(), alpha_path.as_path());

        drop(reacquired);
        drop(guard_beta);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn flock_refuses_symlink_lockfile_and_symlink_parent() {
        let base = temp_dir("symlink");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create base");

        let victim = base.join("victim");
        std::fs::write(&victim, b"safe").expect("write victim");

        let link = base.join("brain.lock");
        std::os::unix::fs::symlink(&victim, &link).expect("plant lock symlink");
        let err = FleetLockGuard::acquire(&link).expect_err("symlink lock must be refused");
        assert!(matches!(err, FleetLockError::Io(_)));

        let real_dir = base.join("real");
        std::fs::create_dir(&real_dir).expect("create real dir");
        let dir_link = base.join("symdir");
        std::os::unix::fs::symlink(&real_dir, &dir_link).expect("plant dir symlink");
        let dir_err = FleetLockGuard::acquire(&dir_link.join("brain.lock"))
            .expect_err("symlink parent must be refused");
        assert!(matches!(dir_err, FleetLockError::Io(_)));

        assert_eq!(std::fs::read(&victim).expect("read victim"), b"safe");
        let _ = std::fs::remove_dir_all(&base);
    }
}
