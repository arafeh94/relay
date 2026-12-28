// Gives relay.exe and relayw.exe a Windows version resource: product "Relay", the crate's version. Signed releases
// (SignPath, see README "Code signing policy") check these, and Explorer shows them under Properties > Details.
// And the icon, store/icon.ico.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=store");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "Relay")
            .set("FileDescription", "Relay")
            .set("LegalCopyright", "Copyright (c) 2026 Mohamad Arafeh. MIT License.");
        res.set_icon("store/icon.ico");
        if let Err(e) = res.compile() {
            println!("cargo:warning=no version resource: {e}");
        }
    }
}
