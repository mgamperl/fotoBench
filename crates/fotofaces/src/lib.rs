//! Lokale Gesichtserkennung für fotoLib.
//!
//! * Erkennung: **YuNet** (OpenCV Zoo, MIT) – Rahmen + 5 Merkmalspunkte (daraus die Kopfdrehung, [`landmarks`])
//! * Merkmale: **SFace** (OpenCV Zoo, Apache-2.0) – 128-dim. Vektor, Kosinus-Ähnlichkeit
//! * Laufzeit: ONNX Runtime über `ort`, unter Windows mit DirectML (GPU), sonst CPU
//! * Modelle werden beim ersten Scan nach `%APPDATA%\fotoSync\models` geladen
//! * KI-Bewertung (Qualität, Schärfe, Szene, Bildvektor): **SigLIP** (Google, Apache-2.0) im CLIP-IQA-Verfahren, [`quality`]
//! * Freitextsuche: Textteil von SigLIP macht aus dem Suchtext einen Vektor, [`text`]
//!
//! Datenhaltung, Vorschläge und XMP liegen in `fotocore::faces` bzw. `fotocore::xmp_faces`.

pub mod align;
pub mod detect;
pub mod engine;
pub mod landmarks;
pub mod models;
pub mod quality;
pub mod scan;
pub mod text;

/// Kennung der Modellkombination (für `faces.model` und `face_scans.model`).
pub const MODEL_ID: &str = "yunet2023mar+sface2021dec";
