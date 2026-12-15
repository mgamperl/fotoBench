//! Textteil von SigLIP für die freie Textsuche: macht aus einem Suchtext einen Vektor im selben
//! Raum wie die gespeicherten Bildvektoren (`fotocore::quality_ai`, Tabelle `ai_embedding`).
//!
//! Ablauf wie in `tools/scene_text.py` (daraus stammen die fest eingebauten Szenen-Vektoren):
//! Text klein schreiben, Satzzeichen entfernen, mit dem SentencePiece-Tokenizer von SigLIP
//! (`tokenizer.json`) zerlegen, auf 64 Token kürzen bzw. mit ID 1 auffüllen (SigLIP wurde mit
//! fester Länge trainiert), `pooler_output` des Textmodells normieren.
//!
//! Modell: fp16-Fassung des Textteils (221 MB statt 441 MB), gleiche Vektoren wie fp32 (Test
//! `matches_python_reference`, Kosinus 1,000; int8 lag nur bei 0,97). Gerechnet wird immer auf
//! der CPU (ein Suchtext dauert Millisekunden).
//!
//! [`register`] hängt den Encoder in `fotocore::semantic` ein; geladen wird er erst beim ersten
//! Suchtext (Download beim ersten Gebrauch über [`models::ensure_all`]).

use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::Tokenizer;

use crate::engine::{oe, session};
use crate::models;

/// Feste Tokenlänge des SigLIP-Textteils.
const LEN: usize = 64;
/// Länge des Textvektors (wie der Bildvektor).
const DIM: usize = fotocore::quality_ai::EMBED_DIM;

pub struct TextEncoder {
    sess: Session,
    tok: Tokenizer,
}

impl TextEncoder {
    /// Lädt Textmodell und Tokenizer (müssen vorhanden sein, siehe [`models::ensure_all`]).
    pub fn load() -> Result<TextEncoder> {
        let tp = models::path_of(&models::SIGLIP_TOKENIZER);
        let tok = Tokenizer::from_file(&tp).map_err(|e| anyhow!("{e}")).with_context(|| format!("{} laden", tp.display()))?;
        let sess = session(&models::path_of(&models::SIGLIP_TEXT), false)?;
        Ok(TextEncoder { sess, tok })
    }

    /// Token-IDs eines Texts: klein, ohne Satzzeichen, mit Schluss-Token, auf [`LEN`] gebracht.
    pub fn ids(&self, text: &str) -> Result<Vec<i64>> {
        let clean = prepare(text);
        let enc = self.tok.encode(clean.as_str(), true).map_err(|e| anyhow!("{e}"))?;
        let mut ids: Vec<i64> = enc.get_ids().iter().take(LEN).map(|&i| i as i64).collect();
        ids.resize(LEN, 1);
        Ok(ids)
    }

    /// Normierter Textvektor.
    pub fn embed(&mut self, text: &str) -> Result<Vec<f32>> {
        let ids = self.ids(text)?;
        let input = Tensor::from_array(([1usize, LEN], ids)).map_err(oe)?;
        let out = self.sess.run(ort::inputs!["input_ids" => input]).map_err(oe)?;
        let (_, v) = out["pooler_output"].try_extract_tensor::<f32>().map_err(oe)?;
        if v.len() != DIM {
            bail!("unerwartete Ausgabe ({} Werte)", v.len());
        }
        let mut v = v.to_vec();
        fotocore::faces::normalize(&mut v);
        Ok(v)
    }
}

/// Wie `re.sub(r"[^\w\s]", "", text.lower()).strip()` in den Python-Werkzeugen.
fn prepare(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == '_' || c.is_whitespace()).collect::<String>().trim().to_string()
}

/// Encoder für [`fotocore::semantic`]: beim ersten Aufruf Modell laden (Download beim ersten
/// Gebrauch), danach im Speicher halten. Schlägt das Laden fehl, wird es beim nächsten Suchtext
/// erneut versucht.
static ENCODER: Mutex<Option<TextEncoder>> = Mutex::new(None);

fn embed_shared(text: &str) -> Result<Vec<f32>> {
    let mut g = ENCODER.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        models::ensure_all(&models::TEXT, |_, _, _| {}, || false)?;
        let e = TextEncoder::load()?;
        log::info!("Freitextsuche: Textmodell geladen");
        *g = Some(e);
    }
    g.as_mut().map_or_else(|| Err(anyhow!("Textmodell fehlt")), |e| e.embed(text))
}

/// Meldet den Encoder bei `fotocore::semantic` an (einmal beim Programmstart).
pub fn register() {
    fotocore::semantic::set_embedder(embed_shared);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_like_python() {
        assert_eq!(prepare("  A Photo of a Dog, at the Beach! "), "a photo of a dog at the beach");
        assert_eq!(prepare("Hund am Strand."), "hund am strand");
        assert_eq!(prepare("Grüße"), "grüße");
    }

    /// Vergleicht mit den in Python (fp32) gerechneten Gegen-Prompts aus `nsfw_text.bin`
    /// (Zeile 1 = „a photo of a person wearing clothes.“ usw.). Braucht die Modelle im
    /// Modellordner bzw. `FOTOFACES_MODELS`.
    #[test]
    #[ignore = "braucht Textmodell und Tokenizer"]
    fn matches_python_reference() {
        let bin = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../core/src/nsfw_text.bin")).unwrap();
        let rows: Vec<Vec<f32>> = bin.chunks_exact(4 * DIM).map(|r| r.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()).collect();
        let prompts = ["a photo of a person wearing clothes.", "a photo of people in swimwear at the beach.", "a photo of a landscape.", "a photo of food.", "a selfie."];
        let idx = [1, 2, 10, 14, 22];
        let mut enc = TextEncoder::load().unwrap();
        for (p, i) in prompts.iter().zip(idx) {
            let v = enc.embed(p).unwrap();
            let cos: f32 = v.iter().zip(&rows[i]).map(|(a, b)| a * b).sum();
            println!("{p}: {cos:.4}");
            assert!(cos > 0.995, "{p}: {cos}");
        }
    }
}
