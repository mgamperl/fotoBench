//! Duplikatsuche auf einer Library-Kopie messen (Dauer je Abschnitt steht im Protokoll).
//! Schreibt Prüfsummen in die angegebene Datei – nur mit einer Kopie benutzen!
//!
//! `cargo run --release -p fotocore --example dups_bench -- <kopie.sqlite>`

use std::sync::atomic::AtomicBool;

use fotocore::library::Library;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("Pfad zur Kopie der library.sqlite");
    env_logger_light();
    let lib = Library::open(std::path::Path::new(&path))?;
    let t = std::time::Instant::now();
    let mut last = "";
    let g = fotocore::dups::find(&lib, &AtomicBool::new(false), |p| {
        if p.phase != last {
            println!("{:>7.1} s  {}", t.elapsed().as_secs_f32(), p.phase);
            last = p.phase;
        }
    })?;
    println!("{} Gruppen in {:.1} s", g.len(), t.elapsed().as_secs_f32());
    Ok(())
}

/// Protokoll auf die Konsole (ohne zusätzliche Abhängigkeit).
fn env_logger_light() {
    struct L;
    impl log::Log for L {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Info
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                println!("[{}] {}", r.level(), r.args());
            }
        }
        fn flush(&self) {}
    }
    let _ = log::set_logger(&L);
    log::set_max_level(log::LevelFilter::Info);
}
