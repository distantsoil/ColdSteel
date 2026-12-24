//! Embeds the icon and version info in the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/windows/coldsteel.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resources();
    }
}

#[cfg(windows)]
fn embed_resources() {
    winresource::WindowsResource::new()
        .set_icon("assets/windows/coldsteel.ico")
        .set("ProductName", "ColdSteel")
        .set("FileDescription", "ColdSteel")
        .compile_for("coldsteel")
        .expect("embed Windows icon and version info");
}

// winresource is only built on Windows hosts, so cross builds need no windres.
#[cfg(not(windows))]
fn embed_resources() {
    println!("cargo:warning=not a Windows host: coldsteel.exe gets no icon or version info");
}
