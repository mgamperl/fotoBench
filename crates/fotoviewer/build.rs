//! Bettet das Programmsymbol (für Explorer, „Öffnen mit“ und Standard-Apps) in die exe ein.

#[path = "../core/src/appicon.rs"]
mod appicon;

fn main() {
    println!("cargo:rerun-if-changed=../core/src/appicon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico_path = out.join("fotoviewer.ico");
    std::fs::write(&ico_path, appicon::ico(appicon::App::Viewer, &appicon::ICO_SIZES)).unwrap();
    let rc = out.join("fotoviewer.rc");
    let ico_str = ico_path.display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("1 ICON \"{ico_str}\"\n")).unwrap();
    let _ = embed_resource::compile(&rc, embed_resource::NONE);
}
