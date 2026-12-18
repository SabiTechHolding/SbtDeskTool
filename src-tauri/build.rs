fn main() {
    let use_msvc_linker_manifest = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");

    let attributes = if use_msvc_linker_manifest {
        tauri_build::Attributes::new()
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest())
    } else {
        tauri_build::Attributes::new()
    };

    tauri_build::try_build(attributes).expect("failed to run tauri-build");

    if use_msvc_linker_manifest {
        // `tauri_build` only links `resource.lib` to `--bin` targets (`rustc-link-arg-bins`),
        // leaving `--lib` test harnesses without ComCtl32 v6 (`0xc0000139` via `rfd`).
        // Embedding the ComCtl32 v6 manifest via the MSVC linker applies it to both
        // binaries and `--lib` unit-test executables without duplicate `RT_MANIFEST` entries.
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
