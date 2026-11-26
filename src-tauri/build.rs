use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    #[cfg(all(target_os = "windows", target_env = "gnu"))]
    build_bundled_webview2_shim();

    tauri_build::build();
}

/// On windows-gnu, webview2-com-sys dynamically links against `WebView2Loader.dll`.
/// We intercept `-lWebView2Loader.dll` with a tiny static archive that calls our Rust
/// loader (`synergy_load_bundled_webview2_loader`), which extracts the embedded exact-version
/// DLL to a version-hashed path and loads it via `LoadLibraryW`.
/// Result: 100% single standalone `.exe` with ZERO external `WebView2Loader.dll` dependency.
#[cfg(all(target_os = "windows", target_env = "gnu"))]
fn build_bundled_webview2_shim() {
    println!("cargo:rerun-if-changed=vendor/x64/WebView2Loader.dll");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let shim_dir = out_dir.join("wv2shim");
    fs::create_dir_all(&shim_dir).expect("create wv2shim dir");

    let c_src = r#"
#include <windows.h>

extern HMODULE synergy_load_bundled_webview2_loader(void);

typedef HRESULT (WINAPI *fn_CompareBrowserVersions)(LPCWSTR, LPCWSTR, int*);
typedef HRESULT (WINAPI *fn_CreateCoreWebView2Environment)(void*);
typedef HRESULT (WINAPI *fn_CreateCoreWebView2EnvironmentWithOptions)(LPCWSTR, LPCWSTR, void*, void*);
typedef HRESULT (WINAPI *fn_GetAvailableCoreWebView2BrowserVersionString)(LPCWSTR, LPWSTR*);
typedef HRESULT (WINAPI *fn_GetAvailableCoreWebView2BrowserVersionStringWithOptions)(LPCWSTR, void*, LPWSTR*);

HRESULT WINAPI CompareBrowserVersions(LPCWSTR v1, LPCWSTR v2, int* res) {
    HMODULE h = synergy_load_bundled_webview2_loader();
    if (!h) return E_FAIL;
    fn_CompareBrowserVersions fn = (fn_CompareBrowserVersions)GetProcAddress(h, "CompareBrowserVersions");
    return fn ? fn(v1, v2, res) : E_FAIL;
}

HRESULT WINAPI CreateCoreWebView2Environment(void* handler) {
    HMODULE h = synergy_load_bundled_webview2_loader();
    if (!h) return E_FAIL;
    fn_CreateCoreWebView2Environment fn = (fn_CreateCoreWebView2Environment)GetProcAddress(h, "CreateCoreWebView2Environment");
    return fn ? fn(handler) : E_FAIL;
}

HRESULT WINAPI CreateCoreWebView2EnvironmentWithOptions(LPCWSTR folder, LPCWSTR userData, void* opts, void* handler) {
    HMODULE h = synergy_load_bundled_webview2_loader();
    if (!h) return E_FAIL;
    fn_CreateCoreWebView2EnvironmentWithOptions fn = (fn_CreateCoreWebView2EnvironmentWithOptions)GetProcAddress(h, "CreateCoreWebView2EnvironmentWithOptions");
    return fn ? fn(folder, userData, opts, handler) : E_FAIL;
}

HRESULT WINAPI GetAvailableCoreWebView2BrowserVersionString(LPCWSTR folder, LPWSTR* ver) {
    HMODULE h = synergy_load_bundled_webview2_loader();
    if (!h) return E_FAIL;
    fn_GetAvailableCoreWebView2BrowserVersionString fn = (fn_GetAvailableCoreWebView2BrowserVersionString)GetProcAddress(h, "GetAvailableCoreWebView2BrowserVersionString");
    return fn ? fn(folder, ver) : E_FAIL;
}

HRESULT WINAPI GetAvailableCoreWebView2BrowserVersionStringWithOptions(LPCWSTR folder, void* opts, LPWSTR* ver) {
    HMODULE h = synergy_load_bundled_webview2_loader();
    if (!h) return E_FAIL;
    fn_GetAvailableCoreWebView2BrowserVersionStringWithOptions fn = (fn_GetAvailableCoreWebView2BrowserVersionStringWithOptions)GetProcAddress(h, "GetAvailableCoreWebView2BrowserVersionStringWithOptions");
    return fn ? fn(folder, opts, ver) : E_FAIL;
}

void* __imp_CompareBrowserVersions = (void*)CompareBrowserVersions;
void* __imp_CreateCoreWebView2Environment = (void*)CreateCoreWebView2Environment;
void* __imp_CreateCoreWebView2EnvironmentWithOptions = (void*)CreateCoreWebView2EnvironmentWithOptions;
void* __imp_GetAvailableCoreWebView2BrowserVersionString = (void*)GetAvailableCoreWebView2BrowserVersionString;
void* __imp_GetAvailableCoreWebView2BrowserVersionStringWithOptions = (void*)GetAvailableCoreWebView2BrowserVersionStringWithOptions;
"#;

    let c_path = shim_dir.join("wv2_shim.c");
    let o_path = shim_dir.join("wv2_shim.o");
    let a_path = shim_dir.join("libWebView2Loader.dll.a");
    fs::write(&c_path, c_src).expect("write wv2_shim.c");

    let gcc_status = Command::new("x86_64-w64-mingw32-gcc")
        .args(["-O2", "-c"])
        .arg(&c_path)
        .arg("-o")
        .arg(&o_path)
        .status()
        .expect("invoke x86_64-w64-mingw32-gcc");
    assert!(gcc_status.success(), "failed to compile wv2_shim.c");

    let ar_status = Command::new("ar")
        .args(["rcs"])
        .arg(&a_path)
        .arg(&o_path)
        .status()
        .expect("invoke ar");
    assert!(ar_status.success(), "failed to archive libWebView2Loader.dll.a");

    // Prepend our shim directory before webview2-com-sys's import library directory
    println!("cargo:rustc-link-search=native={}", shim_dir.display());
}
