//! Library-Statistik einer (kopierten) Library ausgeben und die Laufzeit messen:
//! `cargo run --release -p fotocore --example stats -- <library.sqlite>`
//! Öffnet die Datei nur lesend.

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).ok_or_else(|| anyhow::anyhow!("Pfad zur library.sqlite fehlt"))?;
    let conn = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let t = std::time::Instant::now();
    let s = fotocore::stats::compute(&conn, false)?;
    println!("in {:?}", t.elapsed());
    println!("{s:#?}");
    Ok(())
}
