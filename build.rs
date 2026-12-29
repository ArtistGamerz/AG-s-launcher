//! Puts the AG icon inside the Windows .exe.
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        if let Err(e) = winresource::WindowsResource::new().set_icon("assets/icon.ico").compile() {
            println!("cargo:warning=Could not add the exe icon: {e}");
        }
    }
}
