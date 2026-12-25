//! The libfuse 2.9 high-level interface, which FUSE-T and macFUSE both provide. Only
//! the callbacks a read-only filesystem needs are filled in; the rest stay null and
//! libfuse answers them with "not supported".
//!
//! This is deliberately not the low-level interface: FUSE-T speaks NFS to the kernel
//! and only implements libfuse's own session loop, not the raw `/dev/fuse` protocol.
//!
//! Symbols are resolved at runtime with `dlopen`/`dlsym` instead of weak-linking at
//! build time. That way a binary built on a machine without FUSE-T (such as CI) still
//! loads the user's FUSE-T or macFUSE library on demand, and a missing or blocked
//! library returns a readable error instead of jumping to address 0.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[repr(C)]
pub struct FuseArgs {
    pub argc: c_int,
    pub argv: *mut *mut c_char,
    pub allocated: c_int,
}

#[repr(C)]
pub struct FuseContext {
    pub fuse: *mut c_void,
    pub uid: u32,
    pub gid: u32,
    pub pid: i32,
    pub private_data: *mut c_void,
    pub umask: u32,
}

pub type Filler = unsafe extern "C" fn(
    buf: *mut c_void,
    name: *const c_char,
    stat: *const libc::stat,
    offset: libc::off_t,
) -> c_int;

type Unused = Option<unsafe extern "C" fn()>;

/// `struct fuse_operations` (libfuse 2.9 ABI) up to `utimens`, enabling both
/// read-only and read-write mounts.
#[repr(C)]
pub struct Operations {
    pub getattr: Option<unsafe extern "C" fn(*const c_char, *mut libc::stat) -> c_int>,
    pub readlink: Unused,
    pub getdir: Unused,
    pub mknod: Option<unsafe extern "C" fn(*const c_char, libc::mode_t, libc::dev_t) -> c_int>,
    pub mkdir: Option<unsafe extern "C" fn(*const c_char, libc::mode_t) -> c_int>,
    pub unlink: Option<unsafe extern "C" fn(*const c_char) -> c_int>,
    pub rmdir: Option<unsafe extern "C" fn(*const c_char) -> c_int>,
    pub symlink: Unused,
    pub rename: Option<unsafe extern "C" fn(*const c_char, *const c_char) -> c_int>,
    pub link: Unused,
    pub chmod: Option<unsafe extern "C" fn(*const c_char, libc::mode_t) -> c_int>,
    pub chown: Option<unsafe extern "C" fn(*const c_char, libc::uid_t, libc::gid_t) -> c_int>,
    pub truncate: Option<unsafe extern "C" fn(*const c_char, libc::off_t) -> c_int>,
    pub utime: Unused,
    pub open: Option<unsafe extern "C" fn(*const c_char, *mut c_void) -> c_int>,
    pub read: Option<
        unsafe extern "C" fn(*const c_char, *mut c_char, usize, libc::off_t, *mut c_void) -> c_int,
    >,
    pub write: Option<
        unsafe extern "C" fn(
            *const c_char,
            *const c_char,
            usize,
            libc::off_t,
            *mut c_void,
        ) -> c_int,
    >,
    pub statfs: Unused,
    pub flush: Option<unsafe extern "C" fn(*const c_char, *mut c_void) -> c_int>,
    pub release: Option<unsafe extern "C" fn(*const c_char, *mut c_void) -> c_int>,
    pub fsync: Unused,
    pub setxattr: Unused,
    pub getxattr: Unused,
    pub listxattr: Unused,
    pub removexattr: Unused,
    pub opendir: Unused,
    pub readdir: Option<
        unsafe extern "C" fn(
            *const c_char,
            *mut c_void,
            Filler,
            libc::off_t,
            *mut c_void,
        ) -> c_int,
    >,
    pub releasedir: Unused,
    pub fsyncdir: Unused,
    pub init: Unused,
    pub destroy: Unused,
    pub access: Unused,
    pub create: Option<unsafe extern "C" fn(*const c_char, libc::mode_t, *mut c_void) -> c_int>,
    pub ftruncate: Unused,
    pub fgetattr: Unused,
    pub lock: Unused,
    pub utimens: Option<unsafe extern "C" fn(*const c_char, *const libc::timespec) -> c_int>,
}

/// Function pointers resolved from `libfuse-t.dylib` or `libfuse.2.dylib`.
/// Kept alive for the lifetime of the process once loaded.
#[derive(Clone, Copy)]
pub struct LibFuse {
    pub fuse_opt_add_arg: unsafe extern "C" fn(args: *mut FuseArgs, arg: *const c_char) -> c_int,
    pub fuse_opt_free_args: unsafe extern "C" fn(args: *mut FuseArgs),
    pub fuse_mount:
        unsafe extern "C" fn(mountpoint: *const c_char, args: *mut FuseArgs) -> *mut c_void,
    pub fuse_unmount: unsafe extern "C" fn(mountpoint: *const c_char, channel: *mut c_void),
    pub fuse_new: unsafe extern "C" fn(
        channel: *mut c_void,
        args: *mut FuseArgs,
        operations: *const Operations,
        operations_size: usize,
        private_data: *mut c_void,
    ) -> *mut c_void,
    pub fuse_loop: unsafe extern "C" fn(fuse: *mut c_void) -> c_int,
    pub fuse_exit: unsafe extern "C" fn(fuse: *mut c_void),
    pub fuse_destroy: unsafe extern "C" fn(fuse: *mut c_void),
    pub fuse_get_context: unsafe extern "C" fn() -> *mut FuseContext,
}

const LIB_NAMES: [&str; 2] = ["libfuse-t.dylib", "libfuse.2.dylib"];
const DEFAULT_LIB_DIR: &str = "/usr/local/lib";
const NOT_INSTALLED_MSG: &str = "FUSE-T is not installed (https://www.fuse-t.org)";

/// Candidate library paths to try in order. An explicit `VELOCE_FUSE_LIB_DIR` is checked
/// first so local builds and custom installations can override `/usr/local/lib`.
pub(crate) fn candidate_paths(override_dir: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = override_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
        dirs.push(PathBuf::from(dir));
    }
    let default = PathBuf::from(DEFAULT_LIB_DIR);
    if !dirs.contains(&default) {
        dirs.push(default);
    }
    let mut paths = Vec::with_capacity(dirs.len() * LIB_NAMES.len());
    for dir in dirs {
        for name in LIB_NAMES {
            paths.push(dir.join(name));
        }
    }
    paths
}

pub fn fuse_installed() -> bool {
    let override_dir = std::env::var("VELOCE_FUSE_LIB_DIR").ok();
    candidate_paths(override_dir.as_deref())
        .iter()
        .any(|path| path.exists())
}

static LOADED: OnceLock<LibFuse> = OnceLock::new();
static LOAD_LOCK: Mutex<()> = Mutex::new(());

/// Fast path for callbacks that only run after `load()` has already succeeded.
pub fn loaded() -> &'static LibFuse {
    LOADED
        .get()
        .expect("libfuse callbacks only run after ffi::load() succeeds")
}

/// Load FUSE-T or macFUSE dynamically, caching the resolved table on first success.
/// Failures are not cached so installing FUSE-T while the app is running takes effect
/// on the next mount attempt without a restart.
pub fn load() -> Result<&'static LibFuse, String> {
    if let Some(lib) = LOADED.get() {
        return Ok(lib);
    }
    let _guard = LOAD_LOCK
        .lock()
        .map_err(|_| "FUSE loader lock poisoned".to_string())?;
    if let Some(lib) = LOADED.get() {
        return Ok(lib);
    }
    let override_dir = std::env::var("VELOCE_FUSE_LIB_DIR").ok();
    let paths = candidate_paths(override_dir.as_deref());
    let lib = load_from_paths(&paths)?;
    Ok(LOADED.get_or_init(|| lib))
}

pub(crate) fn load_from_paths(paths: &[PathBuf]) -> Result<LibFuse, String> {
    let existing: Vec<&Path> = paths.iter().map(PathBuf::as_path).filter(|p| p.exists()).collect();
    if existing.is_empty() {
        return Err(NOT_INSTALLED_MSG.to_string());
    }
    let mut errors = Vec::new();
    for path in existing {
        match load_one(path) {
            Ok(lib) => return Ok(lib),
            Err(error) => errors.push(format!("{}: {error}", path.display())),
        }
    }
    Err(format!("failed to load FUSE library ({})", errors.join("; ")))
}

fn last_dlerror() -> String {
    // SAFETY: `dlerror` returns either NULL or a NUL-terminated static string.
    let ptr = unsafe { libc::dlerror() };
    if ptr.is_null() {
        "unknown dynamic loader error".to_string()
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    // Clear any stale error before `dlsym`.
    let _ = unsafe { libc::dlerror() };
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return Err(format!(
            "missing symbol {}: {}",
            name.to_string_lossy(),
            last_dlerror()
        ));
    }
    // SAFETY: Caller specifies the exact C function pointer type for `name`, and all
    // function pointers on POSIX targets have the same size as `*mut c_void`.
    Ok(unsafe { std::mem::transmute_copy(&sym) })
}

fn load_one(path: &Path) -> Result<LibFuse, String> {
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "library path contains a NUL byte".to_string())?;
    // SAFETY: `c_path` is a valid NUL-terminated path string.
    let handle = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(last_dlerror());
    }
    let result = (|| unsafe {
        Ok(LibFuse {
            fuse_opt_add_arg: load_sym(handle, c"fuse_opt_add_arg")?,
            fuse_opt_free_args: load_sym(handle, c"fuse_opt_free_args")?,
            fuse_mount: load_sym(handle, c"fuse_mount")?,
            fuse_unmount: load_sym(handle, c"fuse_unmount")?,
            fuse_new: load_sym(handle, c"fuse_new")?,
            fuse_loop: load_sym(handle, c"fuse_loop")?,
            fuse_exit: load_sym(handle, c"fuse_exit")?,
            fuse_destroy: load_sym(handle, c"fuse_destroy")?,
            fuse_get_context: load_sym(handle, c"fuse_get_context")?,
        })
    })();
    if result.is_err() {
        // SAFETY: `handle` came from `dlopen` above and is not used again.
        unsafe { libc::dlclose(handle) };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_paths_include_default_fuse_t_and_macfuse() {
        let paths = candidate_paths(None);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/usr/local/lib/libfuse-t.dylib"),
                PathBuf::from("/usr/local/lib/libfuse.2.dylib"),
            ]
        );
    }

    #[test]
    fn candidate_paths_put_override_dir_first_without_duplicating_default() {
        let paths = candidate_paths(Some("/opt/custom/lib"));
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/opt/custom/lib/libfuse-t.dylib"),
                PathBuf::from("/opt/custom/lib/libfuse.2.dylib"),
                PathBuf::from("/usr/local/lib/libfuse-t.dylib"),
                PathBuf::from("/usr/local/lib/libfuse.2.dylib"),
            ]
        );

        let same_as_default = candidate_paths(Some("/usr/local/lib"));
        assert_eq!(same_as_default.len(), 2);
    }

    #[test]
    fn load_from_paths_reports_not_installed_when_no_files_exist() {
        let err = load_from_paths(&[PathBuf::from("/nonexistent/veloce/libfuse-t.dylib")])
            .err()
            .expect("missing library must return an error");
        assert_eq!(err, NOT_INSTALLED_MSG);
    }

    #[test]
    fn load_from_paths_returns_readable_error_for_invalid_dylib() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("libfuse-t.dylib");
        std::fs::write(&fake, b"not a mach-o dylib").expect("write fake dylib");

        let err = load_from_paths(std::slice::from_ref(&fake))
            .err()
            .expect("invalid dylib must return an error");
        assert!(
            err.contains(&fake.display().to_string()),
            "error should mention path: {err}"
        );
    }
}
