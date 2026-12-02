fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");

    #[cfg(target_os = "windows")]
    {
        let is_windows_target = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
        let has_desktop_feature = std::env::var("CARGO_FEATURE_DESKTOP").is_ok();

        if is_windows_target && has_desktop_feature {
            let mut res = winresource::WindowsResource::new();
            // GPUI Windows loads the window/taskbar icon via LoadImageW(..., PCWSTR(1), IMAGE_ICON).
            // Resource ID "1" is also selected by Windows Explorer as the executable's main icon.
            res.set_icon_with_id("icons/icon.ico", "1")
                .set("ProductName", "MPFM")
                .set("FileDescription", "Multi-Protocol File Manager");
            if let Err(err) = res.compile() {
                panic!("Failed to compile Windows icon and version resources: {err}");
            }
        }
    }
}
