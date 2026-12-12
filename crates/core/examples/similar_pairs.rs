//! Abstände zwischen Bildpaaren in mehreren Rastern ausgeben (liest nur), zum Eichen der
//! Schwellen in [`fotocore::similar`].
//!
//! `cargo run --release -p fotocore --example similar_pairs -- <a> <b> [<a> <b> …]`

fn main() -> anyhow::Result<()> {
    let files: Vec<String> = std::env::args().skip(1).collect();
    for pair in files.chunks(2) {
        let [a, b] = pair else { break };
        let load = |f: &str| fotocore::similar::small_image(std::path::Path::new(f)).ok().flatten();
        let (Some(ia), Some(ib)) = (load(a), load(b)) else { continue };
        let mut s = String::new();
        for n in [16u32, 32, 64] {
            s += &format!("  {n}px {:>5.1}", fotocore::similar::block_distance_at(&ia, &ib, n));
        }
        println!("{s}   {a}  |  {b}");
    }
    Ok(())
}
