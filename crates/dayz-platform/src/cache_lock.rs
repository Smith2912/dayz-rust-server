//! One cache-lock acquisition attempt matching the measured Windows open flags.
//!
//! REA Evidence ev_3559ed2c3b227549c0c719791a6c0f973e14414029513ef3568109dfb26923d8
//! identifies CreateFileA(GENERIC_READ, share=0, CREATE_ALWAYS,
//! FILE_ATTRIBUTE_NORMAL) in FUN_140b1cd30. Its caller passes `cache_lock`.
//! This module uses the wide Windows API for Rust paths; flag equivalence is
//! tested on ASCII paths. It does not reproduce the native infinite retry loop,
//! decode cache.ch, or establish startup/game compatibility.

use std::{
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL},
};

/// An owned, exclusive `cache_lock` file handle. Drop releases the lease.
///
/// The caller supplies an existing, owned cache directory. Only its dedicated
/// `cache_lock` marker is created/truncated; cache contents are never opened.
/// The constructor performs one attempt and returns the OS error immediately.
#[derive(Debug)]
pub struct CacheLease {
    file: File,
    path: PathBuf,
}

impl CacheLease {
    pub fn try_acquire(cache_directory: impl AsRef<Path>) -> io::Result<Self> {
        let path = cache_directory.as_ref().join("cache_lock");
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache directory contains an embedded NUL",
            ));
        }
        wide.push(0);
        // SAFETY: `wide` is NUL-terminated and live for the call; security and
        // template pointers are null. Flags match the recorded native attempt.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                0,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateFileW returned a newly owned, valid file handle. It is
        // transferred once to File, which closes it through normal RAII.
        let file = unsafe { File::from_raw_handle(handle) };
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Metadata is read through the owned handle, without reopening the marker.
    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.file.metadata()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::CString,
        fs,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION},
        Storage::FileSystem::CreateFileA,
    };

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "dayz-cache-lease-{}-{nonce}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            // Only remove the exact marker in the freshly created test directory.
            // Unexpected content makes remove_dir fail rather than recurse.
            let _ = fs::remove_file(self.0.join("cache_lock"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn native_ansi_attempt(path: &Path) -> io::Result<File> {
        let text = path.to_str().unwrap();
        assert!(
            text.is_ascii(),
            "ANSI differential case requires an ASCII test path"
        );
        let name = CString::new(text).unwrap();
        // SAFETY: Same measured Win32 call as the original, with a valid owned
        // test pathname and no pointer arguments requiring external allocation.
        let handle = unsafe {
            CreateFileA(
                name.as_ptr().cast(),
                GENERIC_READ,
                0,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: The valid native handle is owned and transferred once.
            Ok(unsafe { File::from_raw_handle(handle) })
        }
    }

    #[test]
    fn excludes_a_second_opener_and_releases_on_drop() {
        let directory = TestDirectory::new();
        let first = CacheLease::try_acquire(&directory.0).unwrap();
        let error = CacheLease::try_acquire(&directory.0).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        drop(first);
        CacheLease::try_acquire(&directory.0).unwrap();
    }

    #[test]
    fn interoperates_with_original_ansi_open_flags_in_both_directions() {
        let directory = TestDirectory::new();
        let native = native_ansi_attempt(&directory.0.join("cache_lock")).unwrap();
        let error = CacheLease::try_acquire(&directory.0).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        drop(native);
        let rust = CacheLease::try_acquire(&directory.0).unwrap();
        let error = native_ansi_attempt(rust.path()).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32));
        drop(rust);
        native_ansi_attempt(&directory.0.join("cache_lock")).unwrap();
    }

    #[test]
    fn creates_or_truncates_only_the_dedicated_marker() {
        let directory = TestDirectory::new();
        fs::write(directory.0.join("cache_lock"), b"old marker").unwrap();
        let lease = CacheLease::try_acquire(&directory.0).unwrap();
        assert_eq!(lease.metadata().unwrap().len(), 0);
        assert_eq!(lease.path(), directory.0.join("cache_lock"));
    }

    #[test]
    fn surfaces_the_observed_malformed_path_error_without_retrying() {
        let error = CacheLease::try_acquire(r#""D:\Dayz\DataCache"#).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_INVALID_NAME as i32));
    }

    #[test]
    fn does_not_create_a_missing_cache_directory() {
        let directory = TestDirectory::new();
        let missing = directory.0.join("not-created");
        let error = CacheLease::try_acquire(&missing).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_PATH_NOT_FOUND as i32));
        assert!(!missing.exists());
    }
}
