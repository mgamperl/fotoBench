//! Bettet das fotoSync-Logo als Programmsymbol in die EXE ein.

#[allow(dead_code)]
#[path = "src/icon.rs"]
mod icon;

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=../core/src/appicon.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out.join("fotosync.ico");
    std::fs::write(&ico, icon::ico(&[16, 20, 24, 32, 40, 48, 64, 128, 256])).unwrap();
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico.to_str().unwrap());
    res.set("FileDescription", "fotoSync – SD-Karten-Import und Katalog-Backup");
    res.set("ProductName", "fotoSync");
    if let Err(e) = res.compile() {
        println!("cargo:warning=Programmsymbol nicht eingebettet: {e}");
    }
}
