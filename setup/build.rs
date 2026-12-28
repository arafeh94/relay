// The version is the one in Relay's Cargo.toml, so the two can't differ. The icon is Relay's too: the
// Start menu and the list of installed apps show the one of Relay.exe.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../Cargo.toml");
    println!("cargo:rerun-if-changed=../store");
    let toml = std::fs::read_to_string("../Cargo.toml").expect("../Cargo.toml");
    let version = toml.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).expect("version in ../Cargo.toml");
    println!("cargo:rustc-env=RELAY_VERSION={version}");
    let mut n = version.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0));
    let mut next = || n.next().unwrap_or(0);
    let four = next() << 48 | next() << 32 | next() << 16;
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "Relay")
        .set("FileDescription", "Relay")
        .set("FileVersion", version)
        .set("ProductVersion", version)
        .set("LegalCopyright", "Copyright (c) 2026 Mohamad Arafeh. MIT License.")
        .set_version_info(winresource::VersionInfo::FILEVERSION, four)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, four)
        // Windows takes a program with "setup" in its name for one that needs admin rights, unless it says otherwise.
        .set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
<dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings><dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness></windowsSettings></application>
</assembly>"#,
        );
    res.set_icon("../store/icon.ico");
    res.compile().expect("version resource");
}
