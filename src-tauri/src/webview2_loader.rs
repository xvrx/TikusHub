//! Bundles the exact matching `WebView2Loader.dll` inside the executable on `windows-gnu`
//! and loads it from a version-hashed cache path so mismatched external DLL versions can never interfere.

#[cfg(all(target_os = "windows", target_env = "gnu"))]
mod inner {
    use sha2::{Digest, Sha256};
    use std::ffi::c_void;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

    static EMBEDDED_DLL: &[u8] = include_bytes!("../vendor/x64/WebView2Loader.dll");
    static LOADED_HANDLE: OnceLock<usize> = OnceLock::new();

    fn cache_dll_path() -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(EMBEDDED_DLL);
        let hash = hasher.finalize();
        let hex: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();

        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("tikusHub")
            .join("webview2");
        let _ = fs::create_dir_all(&base);
        base.join(format!("WebView2Loader_{hex}.dll"))
    }

    #[no_mangle]
    pub extern "C" fn synergy_load_bundled_webview2_loader() -> *mut c_void {
        let ptr = *LOADED_HANDLE.get_or_init(|| {
            let dll_path = cache_dll_path();
            let needs_write = fs::metadata(&dll_path)
                .map(|m| m.len() != EMBEDDED_DLL.len() as u64)
                .unwrap_or(true);
            if needs_write {
                let tmp = dll_path.with_extension(format!("tmp.{}", std::process::id()));
                if fs::write(&tmp, EMBEDDED_DLL).is_ok() {
                    if fs::rename(&tmp, &dll_path).is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                }
            }

            let wide: Vec<u16> = dll_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let h = unsafe { LoadLibraryW(wide.as_ptr()) };
            h as usize
        });
        ptr as *mut c_void
    }
}

pub fn init() {
    #[cfg(all(target_os = "windows", target_env = "gnu"))]
    {
        let _ = inner::synergy_load_bundled_webview2_loader as *const ();
    }
}
