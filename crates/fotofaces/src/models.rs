//! Modelldateien: beim ersten Gebrauch in den Modellordner ([`model_dir`], Standard `%APPDATA%\fotoSync\models`) laden (mit
//! SHA-256-Prüfung), nicht im Repository.
//!
//! | Datei | Zweck | Lizenz | Quelle |
//! |---|---|---|---|
//! | `face_detection_yunet_2023mar.onnx` (232 KB) | Gesichter + 5 Merkmalspunkte finden | MIT | OpenCV Zoo |
//! | `face_recognition_sface_2021dec.onnx` (37 MB) | 128-dim. Merkmalsvektor | Apache-2.0 | OpenCV Zoo |
//!
//! | `siglip_base_patch16_224_vision.onnx` (372 MB) | KI-Bewertung (Qualität, Schärfe, Szene) | Apache-2.0 | Google SigLIP, ONNX von Xenova (Hugging Face) |
//! | `siglip_base_patch16_224_text_fp16.onnx` (221 MB) | Freitextsuche (Suchtext → Vektor) | Apache-2.0 | wie oben |
//! | `siglip_base_patch16_224_tokenizer.json` (2,4 MB) | Freitextsuche (Text → Token) | Apache-2.0 | wie oben |
//!
//! Gesichter: dieselbe Kombination verwenden digiKam (ab 8.0) und LightCraft.
//! KI-Bewertung: siehe [`crate::quality`] (Lizenzprüfung dort).
//!
//! Verwaltung (Einstellungen → „Pfade und Speicherorte“ → KI-Modelle): [`status`] prüft eine
//! Datei (Größe, auf Wunsch SHA-256), [`redownload`] lädt sie neu. Welche Fassung „aktuell“ ist,
//! legt allein diese Programmversion fest (URL + Prüfsumme hier im Code) – es gibt keine
//! Online-Abfrage. Frühere Fassungen stehen in [`RETIRED`]; sie gelten als „veraltet“ und
//! werden wie abgebrochene Downloads ([`leftovers`]) zum Löschen angeboten.
//!
//! Gesperrte Dateien: ONNX Runtime liest das Modell beim Laden ganz ein und schließt die Datei
//! wieder; nur während des Ladens kann das Ersetzen scheitern. Dann bleibt die geprüfte neue
//! Datei als `<name>.new` liegen und [`apply_pending`] tauscht sie beim nächsten Start bzw.
//! vor dem nächsten Laden ([`ensure_all`]) aus.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use fotocore::{tk, tr};
use sha2::{Digest, Sha256};

pub struct ModelFile {
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    /// Anzeigename in den Einstellungen (Schlüssel; Anzeige über [`ModelFile::title_text`]).
    pub title: &'static str,
    /// Wofür das Modell gebraucht wird (Einstellungen, MCP; deutscher Schlüssel, Anzeige über
    /// [`ModelFile::purpose_text`]).
    pub purpose: &'static str,
}

impl ModelFile {
    /// Anzeigename in der Oberflächensprache.
    pub fn title_text(&self) -> &'static str {
        fotocore::i18n::t(self.title)
    }

    /// Zweck in der Oberflächensprache.
    pub fn purpose_text(&self) -> &'static str {
        fotocore::i18n::t(self.purpose)
    }
}

pub const YUNET: ModelFile = ModelFile {
    name: "face_detection_yunet_2023mar.onnx",
    url: "https://huggingface.co/opencv/face_detection_yunet/resolve/main/face_detection_yunet_2023mar.onnx",
    sha256: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
    size: 232_589,
    title: "YuNet (2023mar)",
    purpose: tk!("Gesichter finden"),
};

pub const SFACE: ModelFile = ModelFile {
    name: "face_recognition_sface_2021dec.onnx",
    url: "https://huggingface.co/opencv/face_recognition_sface/resolve/main/face_recognition_sface_2021dec.onnx",
    sha256: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
    size: 38_696_353,
    title: "SFace (2021dec)",
    purpose: tk!("Gesichter Personen zuordnen"),
};

/// Bildteil von SigLIP base/16 (224 px), fp32. Gewichte Google (Apache-2.0), nach ONNX
/// gewandelt von Xenova für Transformers.js. int8 trennt scharf/unscharf deutlich schlechter.
pub const SIGLIP_VISION: ModelFile = ModelFile {
    name: "siglip_base_patch16_224_vision.onnx",
    url: "https://huggingface.co/Xenova/siglip-base-patch16-224/resolve/main/onnx/vision_model.onnx",
    sha256: "f89d41bac7f4d4b87e010a467d93f98689d708916ed22f5a07f96fdfa26f475f",
    size: 371_819_850,
    title: tk!("SigLIP base/16 (Bildteil)"),
    purpose: tk!("KI-Bewertung: Qualität, Schärfe, Szene"),
};

/// Textteil von SigLIP base/16, fp16 (für die Freitextsuche, siehe [`crate::text`]). Gleiche
/// Vektoren wie fp32 bei halber Größe; int8 wich merklich ab (Kosinus nur 0,97).
pub const SIGLIP_TEXT: ModelFile = ModelFile {
    name: "siglip_base_patch16_224_text_fp16.onnx",
    url: "https://huggingface.co/Xenova/siglip-base-patch16-224/resolve/main/onnx/text_model_fp16.onnx",
    sha256: "ebffbfd71ae11b3f9df5233095815953f44b02ca241c317722edd8c49a9de0f6",
    size: 220_867_426,
    title: tk!("SigLIP base/16 (Textteil)"),
    purpose: tk!("Freitextsuche im Suchfeld"),
};

/// SentencePiece-Tokenizer von SigLIP (zerlegt den Suchtext für [`SIGLIP_TEXT`]).
pub const SIGLIP_TOKENIZER: ModelFile = ModelFile {
    name: "siglip_base_patch16_224_tokenizer.json",
    url: "https://huggingface.co/Xenova/siglip-base-patch16-224/resolve/main/tokenizer.json",
    sha256: "4a17c975210be5ab4c36b47d8dae4eefb866dbfb1e676e394aad85dc30a3ae08",
    size: 2_398_744,
    title: tk!("SigLIP base/16 (Tokenizer)"),
    purpose: tk!("Freitextsuche im Suchfeld"),
};

/// Modelle der Gesichtserkennung.
pub const ALL: [&ModelFile; 2] = [&YUNET, &SFACE];
/// Modelle der KI-Bewertung.
pub const QUALITY: [&ModelFile; 1] = [&SIGLIP_VISION];
/// Modelle der Freitextsuche.
pub const TEXT: [&ModelFile; 2] = [&SIGLIP_TEXT, &SIGLIP_TOKENIZER];
/// Alle Modelle, die diese Programmversion benutzt.
pub const KNOWN: [&ModelFile; 5] = [&YUNET, &SFACE, &SIGLIP_VISION, &SIGLIP_TEXT, &SIGLIP_TOKENIZER];

/// Eine frühere Modellfassung.
pub struct Retired {
    /// Dateiname im Modellordner.
    pub name: &'static str,
    /// SHA-256 der alten Fassung. Bei gleichem Dateinamen wie ein aktuelles Modell erkennt
    /// [`status`] daran „veraltet“ (statt „beschädigt“).
    pub sha256: &'static str,
    /// Dateiname des Nachfolgers.
    pub replaced_by: &'static str,
}

/// Frühere Fassungen. Bisher keine – wechselt eine Programmversion ein Modell, kommt die alte
/// Datei hierher, damit sie als veraltet erkannt und zum Löschen angeboten wird.
pub const RETIRED: &[Retired] = &[];

/// Nur ein Download gleichzeitig (Hintergrundarbeit und Einstellungen schreiben sonst in
/// dieselbe `.part`-Datei).
static DOWNLOAD: Mutex<()> = Mutex::new(());

/// Modellordner: eingestellt (`fotocore::paths`), Standard `%APPDATA%\fotoSync\models`, `FOTOFACES_MODELS` geht vor.
pub fn model_dir() -> PathBuf {
    fotocore::paths::model_dir()
}

pub fn path_of(m: &ModelFile) -> PathBuf {
    model_dir().join(m.name)
}

/// Neue, geprüfte Fassung, die beim nächsten Start die gesperrte Datei ersetzt.
fn pending_path(dir: &Path, m: &ModelFile) -> PathBuf {
    dir.join(format!("{}.new", m.name))
}

fn part_path(dir: &Path, m: &ModelFile) -> PathBuf {
    dir.join(format!("{}.part", m.name))
}

/// Sind alle Modelle der Gesichtserkennung vorhanden (nur Größe geprüft)?
pub fn present() -> bool {
    present_all(&ALL)
}

/// Sind alle genannten Modelle vorhanden (nur Größe geprüft)?
pub fn present_all(files: &[&ModelFile]) -> bool {
    files.iter().all(|m| std::fs::metadata(path_of(m)).is_ok_and(|md| md.len() == m.size))
}

fn sha256_file(p: &Path) -> Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Zustand einer Modelldatei.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Nicht im Modellordner (wird beim ersten Gebrauch geladen).
    Missing,
    /// Größe stimmt, Prüfsumme nicht geprüft.
    Present,
    /// Größe und SHA-256 stimmen.
    Verified,
    /// Größe oder Prüfsumme passen nicht (Text: Grund).
    Damaged(String),
    /// Datei einer früheren Fassung (siehe [`RETIRED`]).
    Outdated,
    /// Neue Fassung geladen, ersetzt die (gesperrte) Datei beim nächsten Start.
    Pending,
}

impl Status {
    /// Kurztext für Anzeige und MCP (Oberflächensprache).
    pub fn text(&self) -> String {
        match self {
            Status::Missing => tr!("fehlt (wird beim ersten Gebrauch geladen)").into(),
            Status::Present => tr!("vorhanden").into(),
            Status::Verified => tr!("vorhanden, Prüfsumme stimmt").into(),
            Status::Damaged(why) => tr!("beschädigt – {why}", why),
            Status::Outdated => tr!("veraltet (frühere Fassung)").into(),
            Status::Pending => tr!("neue Fassung geladen, wird beim nächsten Start übernommen").into(),
        }
    }

    /// Sollte neu geladen werden.
    pub fn needs_download(&self) -> bool {
        matches!(self, Status::Missing | Status::Damaged(_) | Status::Outdated)
    }
}

/// Zustand von `m` im Modellordner; `verify` rechnet zusätzlich SHA-256 (372 MB dauern etwa
/// eine Sekunde – im Hintergrund aufrufen).
pub fn status(m: &ModelFile, verify: bool) -> Status {
    status_in(&model_dir(), m, verify)
}

fn status_in(dir: &Path, m: &ModelFile, verify: bool) -> Status {
    if std::fs::metadata(pending_path(dir, m)).is_ok_and(|md| md.len() == m.size) {
        return Status::Pending;
    }
    let p = dir.join(m.name);
    let Ok(md) = std::fs::metadata(&p) else { return Status::Missing };
    let retired = || RETIRED.iter().filter(|r| r.name == m.name);
    if md.len() != m.size && !verify {
        return Status::Damaged(tr!("Größe {size} statt {expected}", size = fotocore::size_text(md.len()), expected = fotocore::size_text(m.size)));
    }
    if !verify {
        return Status::Present;
    }
    match sha256_file(&p) {
        Ok(sum) if sum == m.sha256 => Status::Verified,
        Ok(sum) if retired().any(|r| r.sha256 == sum) => Status::Outdated,
        Ok(_) if md.len() != m.size => Status::Damaged(tr!("Größe {size} statt {expected}", size = fotocore::size_text(md.len()), expected = fotocore::size_text(m.size))),
        Ok(_) => Status::Damaged(tr!("Prüfsumme passt nicht").into()),
        Err(e) => Status::Damaged(tr!("nicht lesbar: {e}", e)),
    }
}

/// Eine Datei im Modellordner, die nicht mehr gebraucht wird.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub path: PathBuf,
    pub size: u64,
    /// Warum sie übrig ist („frühere Fassung von …“, „abgebrochener Download“).
    pub reason: String,
}

/// Nicht mehr benutzte Dateien im Modellordner: frühere Fassungen ([`RETIRED`]) und
/// abgebrochene Downloads (`<Modell>.part`). Nur bekannte Namen – fremde Dateien bleiben
/// unangetastet. Läuft gerade ein Download, zählen `.part`-Dateien nicht.
pub fn leftovers() -> Vec<Leftover> {
    let downloading = DOWNLOAD.try_lock().is_err();
    leftovers_in(&model_dir(), RETIRED, downloading)
}

fn leftovers_in(dir: &Path, retired: &[Retired], downloading: bool) -> Vec<Leftover> {
    let mut out = Vec::new();
    let mut add = |path: PathBuf, reason: String| {
        if let Ok(md) = std::fs::metadata(&path)
            && md.is_file()
        {
            out.push(Leftover { path, size: md.len(), reason });
        }
    };
    for r in retired {
        if !KNOWN.iter().any(|m| m.name.eq_ignore_ascii_case(r.name)) {
            add(dir.join(r.name), tr!("frühere Fassung, ersetzt durch {name}", name = r.replaced_by));
        }
    }
    if !downloading {
        for m in KNOWN {
            add(part_path(dir, m), tr!("abgebrochener Download").into());
        }
    }
    out
}

/// Legt übrig gebliebene Modelldateien in den Papierkorb. Nimmt nur Pfade, die [`leftovers`]
/// gerade meldet (Schutz vor falschen Pfaden). Gibt die Zahl der entfernten Dateien zurück.
pub fn remove_leftovers(paths: &[PathBuf]) -> Result<usize> {
    let now = leftovers();
    let ok: Vec<&PathBuf> = paths.iter().filter(|p| now.iter().any(|l| &l.path == *p)).collect();
    fotocore::os::trash(&ok, true).context("Modelldateien in den Papierkorb legen")?;
    for p in &ok {
        log::info!("Alte Modelldatei entfernt: {}", p.display());
    }
    Ok(ok.len())
}

/// Ersetzt Modelldateien durch wartende neue Fassungen (`<name>.new`, siehe [`redownload`]).
/// Beim Programmstart und vor dem Laden aufrufen. Gibt die Zahl der ersetzten Dateien zurück.
pub fn apply_pending() -> usize {
    apply_pending_in(&model_dir())
}

fn apply_pending_in(dir: &Path) -> usize {
    let mut n = 0;
    for m in KNOWN {
        let new = pending_path(dir, m);
        let Ok(md) = std::fs::metadata(&new) else { continue };
        if md.len() != m.size {
            // unvollständig – dann lieber neu laden lassen
            let _ = std::fs::remove_file(&new);
            continue;
        }
        match std::fs::rename(&new, dir.join(m.name)) {
            Ok(()) => {
                log::info!("Modell {} durch die neu geladene Fassung ersetzt", m.name);
                n += 1;
            }
            Err(e) => log::warn!("Modell {} noch gesperrt, Austausch beim nächsten Start: {e}", m.name),
        }
    }
    n
}

/// Lädt fehlende Modelle der Gesichtserkennung. `progress(name, geladen, gesamt)`; `cancel()` bricht ab.
pub fn ensure(progress: impl FnMut(&str, u64, u64), cancel: impl Fn() -> bool) -> Result<()> {
    ensure_all(&ALL, progress, cancel)
}

/// Lädt fehlende Modelle aus `files` (mit SHA-256-Prüfung).
pub fn ensure_all(files: &[&ModelFile], mut progress: impl FnMut(&str, u64, u64), cancel: impl Fn() -> bool) -> Result<()> {
    let _guard = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    let dir = model_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
    apply_pending_in(&dir);
    for &m in files {
        let p = dir.join(m.name);
        if std::fs::metadata(&p).is_ok_and(|md| md.len() == m.size) {
            continue;
        }
        let tmp = part_path(&dir, m);
        download(m, &tmp, &mut progress, &cancel)?;
        std::fs::rename(&tmp, &p).with_context(|| format!("{} ablegen", m.name))?;
    }
    Ok(())
}

/// Wie die neue Datei abgelegt wurde.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// Ersetzt, gilt ab dem nächsten Laden des Modells.
    Now,
    /// Datei war gesperrt (Modell wurde gerade geladen): wird beim nächsten Start ersetzt.
    NextStart,
}

/// Lädt `m` neu (auch wenn eine Datei vorhanden ist), prüft SHA-256 und ersetzt die
/// vorhandene Datei. Läuft schon ein Download (Hintergrundarbeit), kommt sofort ein Fehler.
pub fn redownload(m: &ModelFile, mut progress: impl FnMut(&str, u64, u64), cancel: impl Fn() -> bool) -> Result<Installed> {
    let _guard = DOWNLOAD.try_lock().map_err(|_| anyhow!("Es wird gerade schon ein Modell geladen (Hintergrundarbeit) – bitte später erneut versuchen."))?;
    let dir = model_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
    let tmp = part_path(&dir, m);
    download(m, &tmp, &mut progress, &cancel)?;
    install(&dir, m, &tmp)
}

/// Legt die geprüfte Datei `tmp` als `m` ab; ist die alte gesperrt, als `<name>.new`.
fn install(dir: &Path, m: &ModelFile, tmp: &Path) -> Result<Installed> {
    let p = dir.join(m.name);
    let new = pending_path(dir, m);
    match std::fs::rename(tmp, &p) {
        Ok(()) => {
            let _ = std::fs::remove_file(&new);
            log::info!("Modell {} neu geladen", m.name);
            Ok(Installed::Now)
        }
        Err(e) => {
            log::warn!("Modell {} gesperrt ({e}), wird beim nächsten Start ersetzt", m.name);
            std::fs::rename(tmp, &new).with_context(|| format!("{} ablegen", new.display()))?;
            Ok(Installed::NextStart)
        }
    }
}

/// Lädt `m` nach `tmp` und prüft SHA-256; bei Fehler oder Abbruch bleibt nichts liegen.
fn download(m: &ModelFile, tmp: &Path, progress: &mut impl FnMut(&str, u64, u64), cancel: &impl Fn() -> bool) -> Result<()> {
    log::info!("Lade Modell {} von {}", m.name, m.url);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build())
        .build()
        .into();
    let mut resp = agent.get(m.url).call().with_context(|| format!("{} laden", m.name))?;
    let res = (|| -> Result<()> {
        {
            let mut out = std::io::BufWriter::new(std::fs::File::create(tmp)?);
            let mut r = resp.body_mut().with_config().limit(512 * 1024 * 1024).reader();
            let mut buf = vec![0u8; 1 << 16];
            let mut got = 0u64;
            loop {
                if cancel() {
                    bail!("abgebrochen");
                }
                let n = r.read(&mut buf).with_context(|| format!("{} laden", m.name))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                got += n as u64;
                progress(m.name, got, m.size);
            }
            out.flush()?;
        }
        let sum = sha256_file(tmp)?;
        if sum != m.sha256 {
            bail!("{}: Prüfsumme falsch ({sum})", m.name);
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotofaces_models_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sha(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Test-Modell; `sha256` muss `'static` sein, daher geleakt (nur im Test).
    fn model(name: &'static str, data: &[u8]) -> ModelFile {
        ModelFile { name, url: "", sha256: Box::leak(sha(data).into_boxed_str()), size: data.len() as u64, title: "Test", purpose: "Test" }
    }

    #[test]
    fn status_detects_missing_present_damaged_and_pending() {
        let dir = tmp("status");
        let m = model("test.onnx", b"modell-v2");
        assert_eq!(status_in(&dir, &m, false), Status::Missing);
        std::fs::write(dir.join("test.onnx"), b"modell-v2").unwrap();
        assert_eq!(status_in(&dir, &m, false), Status::Present);
        assert_eq!(status_in(&dir, &m, true), Status::Verified);
        // gleiche Größe, anderer Inhalt
        std::fs::write(dir.join("test.onnx"), b"modell-xx").unwrap();
        assert_eq!(status_in(&dir, &m, false), Status::Present);
        assert!(matches!(status_in(&dir, &m, true), Status::Damaged(_)));
        assert!(status_in(&dir, &m, true).needs_download());
        std::fs::write(dir.join("test.onnx"), b"kurz").unwrap();
        assert!(matches!(status_in(&dir, &m, false), Status::Damaged(_)));
        // gesperrte Datei: neue Fassung wartet als .new
        std::fs::write(dir.join("test.onnx.part"), b"modell-v2").unwrap();
        assert_eq!(install(&dir, &m, &dir.join("test.onnx.part")).unwrap(), Installed::Now);
        assert_eq!(status_in(&dir, &m, true), Status::Verified);
        std::fs::write(pending_path(&dir, &m), b"modell-v2").unwrap();
        assert_eq!(status_in(&dir, &m, false), Status::Pending);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftovers_only_known_names() {
        let dir = tmp("left");
        std::fs::write(dir.join("alt_2019.onnx"), b"alt").unwrap();
        std::fs::write(dir.join("fremd.onnx"), b"fremd").unwrap();
        std::fs::write(dir.join(format!("{}.part", SFACE.name)), b"halb").unwrap();
        // aktuelles Modell als „frühere Fassung“ eingetragen: nie als übrig melden
        let retired = [
            Retired { name: "alt_2019.onnx", sha256: "", replaced_by: SFACE.name },
            Retired { name: YUNET.name, sha256: "", replaced_by: YUNET.name },
        ];
        std::fs::write(dir.join(YUNET.name), b"x").unwrap();
        let l = leftovers_in(&dir, &retired, false);
        let names: Vec<String> = l.iter().map(|l| l.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["alt_2019.onnx".to_string(), format!("{}.part", SFACE.name)]);
        // während eines Downloads keine .part-Dateien anbieten
        assert_eq!(leftovers_in(&dir, &retired, true).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_pending_replaces_only_complete_files() {
        let dir = tmp("pending");
        std::fs::write(dir.join(YUNET.name), b"alt").unwrap();
        // falsche Größe: verworfen
        std::fs::write(pending_path(&dir, &YUNET), b"neu").unwrap();
        assert_eq!(apply_pending_in(&dir), 0);
        assert!(!pending_path(&dir, &YUNET).exists());
        assert_eq!(std::fs::read(dir.join(YUNET.name)).unwrap(), b"alt");
        std::fs::write(pending_path(&dir, &YUNET), vec![0u8; YUNET.size as usize]).unwrap();
        assert_eq!(apply_pending_in(&dir), 1);
        assert_eq!(std::fs::metadata(dir.join(YUNET.name)).unwrap().len(), YUNET.size);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn known_models_have_texts() {
        for m in KNOWN {
            assert!(!m.title.is_empty() && !m.purpose.is_empty() && m.sha256.len() == 64);
        }
    }
}
