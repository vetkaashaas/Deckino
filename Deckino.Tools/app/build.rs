// The exe's icon (Explorer, the taskbar, the installer's shortcuts).
fn main() {
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/deckino.ico");
    println!("cargo:rerun-if-env-changed=DECKINO_TOOLBOX_VERSION");
    let version = std::env::var("DECKINO_TOOLBOX_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    let [major, minor, patch]: [u16; 3] = version
        .split('.')
        .map(|part| part.parse().expect("numeric Toolbox version"))
        .collect::<Vec<_>>()
        .try_into()
        .expect("major.minor.patch");
    let display = format!("{major}.{minor}.{patch:02}");
    let code = (u64::from(major) << 48) | (u64::from(minor) << 32) | (u64::from(patch) << 16);
    resource
        .set("FileVersion", &display)
        .set("ProductVersion", &display)
        .set_version_info(winresource::VersionInfo::FILEVERSION, code)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, code);
    println!("cargo:rustc-env=DECKINO_TOOLBOX_VERSION={display}");
    resource.compile().expect("Windows resources");
}
