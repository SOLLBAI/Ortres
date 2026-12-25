//! Where DLLs that are loaded by name may come from.

use std::io;

/// The application's folder, `System32` and folders added on purpose: not the working directory,
/// and not `PATH`.
const LOAD_LIBRARY_SEARCH_DEFAULT_DIRS: u32 = 0x0000_1000;

#[allow(unsafe_code)]
// SAFETY: the signature of the kernel32 function.
unsafe extern "system" {
    fn SetDefaultDllDirectories(flags: u32) -> i32;
}

/// Limits every later load by name in this process.
pub fn restrict_dll_search() -> io::Result<()> {
    // SAFETY: the function takes a flag and no pointer.
    #[allow(unsafe_code)]
    let done = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, unsafe_code)]
mod tests {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;

    // SAFETY: the signature of the kernel32 function.
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
    }

    fn loads(name: &str) -> bool {
        let wide: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain([0])
            .collect();
        // SAFETY: `wide` ends in a zero and lives through the call.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        !module.is_null()
    }

    /// Set in the process that loads the libraries, which runs in their folder.
    const PLANTED: &str = "ORTRES_TEST_PLANTED_LIBRARIES";
    const REFUSED: i32 = 42;

    /// A loaded library stays mapped and the search is limited for good, so both happen in a
    /// process of their own, whose folder can be removed after it.
    #[test]
    fn a_library_in_the_working_directory_is_not_loaded() {
        if std::env::var_os(PLANTED).is_some() {
            let unprotected = loads("ortres_planted_a.dll");
            super::restrict_dll_search().unwrap();
            let protected = loads("ortres_planted_b.dll");
            assert!(unprotected && !protected, "{unprotected} {protected}");
            std::process::exit(REFUSED);
        }
        let folder = tempfile::tempdir().unwrap();
        let system = std::env::var("SystemRoot").unwrap();
        let library = std::path::Path::new(&system)
            .join("System32")
            .join("version.dll");
        for name in ["ortres_planted_a.dll", "ortres_planted_b.dll"] {
            std::fs::copy(&library, folder.path().join(name)).unwrap();
        }
        let (_, tests) = module_path!().split_once("::").unwrap();
        let name = format!("{tests}::a_library_in_the_working_directory_is_not_loaded");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(PLANTED, "1")
            .current_dir(folder.path())
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(REFUSED), "{child:?}");
    }
}
