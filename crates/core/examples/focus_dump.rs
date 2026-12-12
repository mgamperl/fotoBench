//! `cargo run -p fotocore --example focus_dump -- <datei>...` – zeigt den Fuji-Fokuspunkt.
fn main() {
    for p in std::env::args().skip(1) {
        let f = fotocore::focus::read(std::path::Path::new(&p));
        println!("{p}: {f:?} rel={:?}", f.map(|f| f.relative()));
    }
}
