//! Bettet das Logo als EXE-Symbol ein (Explorer, Taskleiste, Verknüpfungen).
//! Die `.ico` wird aus demselben Code gezeichnet wie das Fenster-Symbol (`fotocore::appicon`).

#[path = "../core/src/appicon.rs"]
mod appicon;

fn main() {
    println!("cargo:rerun-if-changed=../core/src/appicon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out.join("fotorating.ico");
    std::fs::write(&ico, appicon::ico(appicon::App::Lib, &appicon::ICO_SIZES)).expect("Symbol schreiben");
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico.to_str().unwrap());
    res.set("FileDescription", "fotoLib – Fotos sichten und bewerten");
    res.set("ProductName", "fotoLib");
    if let Err(e) = res.compile() {
        // Ohne Windows-SDK (rc.exe) trotzdem bauen, nur ohne EXE-Symbol
        println!("cargo:warning=EXE-Symbol nicht eingebettet: {e}");
    }
}
