fn main() {
    // Core's Swift OCR bridge links libswift_Concurrency as @rpath; it lives in /usr/lib/swift. A
    // dependency's link args don't reach this binary, so it must add the rpath itself.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    // Embeds the exe icon. The application manifest (PerMonitorV2 DPI, common controls v6) comes from gpui's
    // `windows-manifest` feature; adding our own fails the link with CVT1100 (duplicate RT_MANIFEST).
    #[cfg(windows)]
    embed_resource::compile("icon.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
