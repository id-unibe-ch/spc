// Embeds Windows version information into spc.exe; a no-op on other targets.
fn main() {
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Version, product name, and description default to the package metadata.
        let mut resource = winresource::WindowsResource::new();
        resource
            .set("CompanyName", "University of Bern, IT-Services")
            .set(
                "LegalCopyright",
                "University of Bern, IT-Services; MIT OR Apache-2.0",
            )
            .set("OriginalFilename", "spc.exe")
            .set("InternalName", "spc");
        resource
            .compile()
            .expect("failed to embed Windows version resource");
    }
}
