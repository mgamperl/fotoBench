//! `cargo run --release -p fotocore --example preview_bench -- <datei>...`
//!
//! Misst je Datei: nur Miniatur, nur Bildschirmvorschau, beides zusammen (jeweils ohne Cache).
use fotocore::preview;
use std::path::Path;

fn main() {
    for p in std::env::args().skip(1) {
        let path = Path::new(&p);
        let (t, s) = preview::preview_paths(path);
        let clear = || {
            let _ = std::fs::remove_file(&t);
            let _ = std::fs::remove_file(&s);
        };
        let time = |f: &dyn Fn() -> anyhow::Result<preview::Outcome>| {
            clear();
            let start = std::time::Instant::now();
            let r = f();
            (start.elapsed(), r)
        };
        let (thumb, r) = time(&|| preview::generate_thumb(path));
        let (screen, _) = time(&|| preview::generate_screen(path));
        let (both, _) = time(&|| preview::generate(path));
        println!("{p}: {r:?} – Miniatur {thumb:?}, Bildschirm {screen:?}, beides {both:?}");
    }
}
