//! Finds libcronet next to this library.

use std::path::PathBuf;

use crate::{Failure, LIBCRONET};

#[cfg(windows)]
const NAME: &str = "libcronet.dll";
#[cfg(target_vendor = "apple")]
const NAME: &str = "libcronet.dylib";
#[cfg(not(any(windows, target_vendor = "apple")))]
const NAME: &str = "libcronet.so";

pub fn find() -> Result<PathBuf, Failure> {
    let failure = |why: String| Failure(LIBCRONET, why);
    let own = own().ok_or_else(|| failure("cannot tell where this library is".into()))?;
    let beside = |library: &PathBuf| library.with_file_name(NAME);
    // An application may keep its libraries inside of its package, where only
    // the loader can see them.
    if cfg!(target_os = "android") {
        return Ok(beside(&own));
    }
    let real = own.canonicalize().unwrap_or_else(|_| own.clone());
    let mut places = vec![beside(&own), beside(&real)];
    if cfg!(target_vendor = "apple") {
        // Both are frameworks in the same directory. On macOS they have
        // versions inside.
        let frameworks = real
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "framework"))
            .and_then(|framework| framework.parent());
        places.extend(frameworks.map(|d| d.join("Cronet.framework").join("Cronet")));
    }
    let found = places.into_iter().find(|path| path.is_file());
    found.ok_or_else(|| {
        failure(format!(
            "there is no {NAME} next to {}; set its path",
            own.display()
        ))
    })
}

/// The file that this code was loaded from.
#[cfg(unix)]
fn own() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
    // SAFETY: the address is in this library, and the result is only read
    // after success. Its string lives as long as the library.
    let name = unsafe {
        if libc::dladdr(own as *const libc::c_void, info.as_mut_ptr()) == 0 {
            return None;
        }
        let name = info.assume_init().dli_fname;
        if name.is_null() {
            return None;
        }
        CStr::from_ptr(name)
    };
    let path = PathBuf::from(OsStr::from_bytes(name.to_bytes()));
    std::path::absolute(path).ok()
}

/// The file that this code was loaded from.
#[cfg(windows)]
fn own() -> Option<PathBuf> {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;

    /// Take an address, not a name, and do not count the use.
    const FROM_ADDRESS: u32 = 4;
    const UNCHANGED_REFCOUNT: u32 = 2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
    }

    let mut module = std::ptr::null_mut();
    let mut name = vec![0; 32_768];
    // SAFETY: the address is in this library, and the buffer is as long as it
    // says.
    let len = unsafe {
        let flags = FROM_ADDRESS | UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, own as *const c_void, &mut module) == 0 {
            return None;
        }
        GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32)
    } as usize;
    // As long as the buffer means cut off.
    (1..name.len())
        .contains(&len)
        .then(|| OsString::from_wide(&name[..len]).into())
}
