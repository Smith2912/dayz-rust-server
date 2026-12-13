//! Shared loader for operator-selected native libraries.
use std::{
    ffi::{CString, c_void},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) unsafe fn open(path: &Path) -> io::Result<*mut c_void> {
    if !path.is_absolute() {
        return Err(io::Error::other("library path must be absolute"));
    }
    let name = CString::new(path.as_os_str().as_bytes())?;
    // Caller selects trusted code. Resolve all dependencies before initialization
    // and keep these symbols local to the library.
    let raw = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if raw.is_null() {
        let reason = unsafe { libc::dlerror() };
        if reason.is_null() {
            return Err(io::Error::other("dlopen failed"));
        }
        return Err(io::Error::other(
            unsafe { std::ffi::CStr::from_ptr(reason) }
                .to_string_lossy()
                .into_owned(),
        ));
    }
    Ok(raw)
}
