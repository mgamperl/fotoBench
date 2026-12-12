//! Programm-Aktualisierung über GitHub-Releases.
//!
//! Ablauf (ausgeführt vom Hintergrunddienst fotoSync, siehe `fotosync/src/updater.rs`):
//! 1. [`check`] fragt `https://api.github.com/repos/<repo>/releases/latest` ab und vergleicht
//!    die Version des Tags (`v1.2.3`) mit [`VERSION`].
//! 2. [`download_and_verify`] lädt `SHA256SUMS.txt` und das Paket der eigenen Plattform
//!    ([`package_name`], ein `.tar.gz`), prüft die SHA-256-Prüfsumme (aus `SHA256SUMS.txt` und,
//!    falls GitHub sie liefert, zusätzlich aus dem `digest` des Assets) und entpackt es in
//!    einen Bereitstellungsordner.
//! 3. [`apply`] tauscht die Dateien im Programmordner aus: neue Datei als `<name>.new-update`
//!    daneben kopieren, die alte in `<name>.old-update` umbenennen (geht unter Windows auch bei
//!    laufenden EXEs), die neue an ihren Platz schieben. Schlägt ein Schritt fehl, wird alles
//!    zurückgerollt. Übrig gebliebene `.old-update` räumt [`cleanup_old`] beim nächsten Start weg.
//!
//! Den Stand teilen die Programme über `update-status.json` im Konfigurationsordner
//! ([`Status`]); fotoLib und fotoViewer zeigen daraus nur einen Hinweis und bitten den Dienst
//! über eine Anforderungsdatei ([`request`]) um Prüfung oder Installation.
//!
//! Die Release-Assets entstehen im GitHub-Workflow `.github/workflows/release.yml`; Namen und
//! Aufbau müssen zu [`package_name`], [`installer_name`] und [`SUMS_NAME`] passen.
//! Das Netzwerk steckt hinter [`Http`], damit die Tests ohne Internet laufen.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

/// Version dieses Builds (gemeinsame Workspace-Version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub-Repository (`besitzer/name`), aus dem Updates kommen. Der Release-Workflow setzt
/// beim Bauen `FOTOSYNC_UPDATE_REPO` auf das eigene Repository; lokale Builds haben keins
/// (dann nur über die Einstellung `update_repo` in `config.toml`).
pub const BUILD_REPO: Option<&str> = option_env!("FOTOSYNC_UPDATE_REPO");

/// Datei mit den Prüfsummen aller Assets eines Releases (Format von `sha256sum`).
pub const SUMS_NAME: &str = "SHA256SUMS.txt";

/// Wie oft der Dienst von sich aus nachsieht.
pub const CHECK_INTERVAL_SECS: i64 = 24 * 3600;

/// Repository für Updates: Einstellung vor Build-Konstante; `None` = Updates aus.
pub fn repo(setting: &str) -> Option<String> {
    let s = setting.trim().trim_matches('/');
    if !s.is_empty() {
        return valid_repo(s).then(|| s.to_string());
    }
    BUILD_REPO.map(str::trim).filter(|r| valid_repo(r)).map(str::to_string)
}

/// `besitzer/name` aus Buchstaben, Ziffern, `-`, `_`, `.`
fn valid_repo(s: &str) -> bool {
    let mut parts = s.split('/');
    let ok = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

// ---------------------------------------------------------------------------
// Versionen
// ---------------------------------------------------------------------------

/// Semantische Version `MAJOR.MINOR.PATCH[-PRE]`; Build-Metadaten (`+…`) zählen nicht.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// Vorabversion (`beta.1`); leer = endgültige Version.
    pub pre: String,
}

impl Version {
    /// Liest `1.2.3`, `v1.2.3`, `1.2` oder `1.2.3-beta.1+abc`.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, p.to_string()),
            None => (s, String::new()),
        };
        let mut nums = core.split('.').map(|p| p.parse::<u64>().ok());
        let major = nums.next()??;
        let minor = nums.next().unwrap_or(Some(0))?;
        let patch = nums.next().unwrap_or(Some(0))?;
        if nums.next().is_some() {
            return None;
        }
        Some(Version { major, minor, patch, pre })
    }

    pub fn current() -> Version {
        Version::parse(VERSION).expect("Workspace-Version ist gültig")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        (self.major, self.minor, self.patch).cmp(&(o.major, o.minor, o.patch)).then_with(|| match (self.pre.is_empty(), o.pre.is_empty()) {
            (true, true) => Equal,
            (true, false) => Greater, // 1.0.0 > 1.0.0-beta
            (false, true) => Less,
            (false, false) => cmp_pre(&self.pre, &o.pre),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

/// Vorabversionen teilweise vergleichen: Zahlen numerisch, sonst als Text (SemVer 2.0).
fn cmp_pre(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => {
                let o = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(n), Ok(m)) => n.cmp(&m),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    _ => x.cmp(y),
                };
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Plattform und Asset-Namen
// ---------------------------------------------------------------------------

/// Kennung der Plattform in den Asset-Namen, z. B. `windows-x64`, `macos-arm64`, `linux-x64`.
pub fn platform() -> String {
    platform_for(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn platform_for(os: &str, arch: &str) -> String {
    let os = match os {
        "windows" => "windows",
        "macos" => "macos",
        other => other,
    };
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

/// Paket für den Austausch durch den Updater: `fotoSync-1.2.3-windows-x64.tar.gz`.
/// Inhalt: die Dateien des Programmordners (unter macOS die `.app`-Bündel) ohne Oberordner.
pub fn package_name(version: &Version, platform: &str) -> String {
    format!("fotoSync-{version}-{platform}.tar.gz")
}

/// Installer zum Herunterladen von Hand bzw. wenn der Programmordner nicht beschreibbar ist.
pub fn installer_name(version: &Version, platform: &str) -> Option<String> {
    let (os, _) = platform.split_once('-')?;
    match os {
        "windows" => Some(format!("fotoSync-{version}-{platform}-setup.exe")),
        "macos" => Some(format!("fotoSync-{version}-{platform}.dmg")),
        "linux" => Some(format!("fotoSync-{version}-{platform}.deb")),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Releases
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// GitHub gibt seit 2025 `sha256:<hex>` mit; ältere Antworten haben das Feld nicht.
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
    /// Veröffentlicht am (ISO 8601, z. B. `2026-12-12T10:11:00Z`)
    #[serde(default)]
    pub published_at: Option<String>,
}

impl Release {
    pub fn parse(json: &str) -> Result<Release> {
        serde_json::from_str(json).context("Antwort von GitHub ist kein Release")
    }

    pub fn version(&self) -> Option<Version> {
        Version::parse(&self.tag_name)
    }

    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// Die für diese Plattform nötigen Assets eines Releases.
#[derive(Debug, Clone)]
pub struct Selected<'a> {
    pub version: Version,
    pub package: &'a Asset,
    pub sums: &'a Asset,
    pub installer: Option<&'a Asset>,
}

/// Wählt Paket, Prüfsummen und Installer für `platform` aus; Fehler, wenn etwas fehlt.
pub fn select_assets<'a>(release: &'a Release, platform: &str) -> Result<Selected<'a>> {
    let version = release.version().with_context(|| format!("Tag „{}“ ist keine Versionsnummer", release.tag_name))?;
    let pkg = package_name(&version, platform);
    let package = release.asset(&pkg).with_context(|| format!("Release {version} hat kein Paket für {platform} ({pkg})"))?;
    let sums = release.asset(SUMS_NAME).with_context(|| format!("Release {version} hat keine {SUMS_NAME}"))?;
    let installer = installer_name(&version, platform).and_then(|n| release.asset(&n));
    Ok(Selected { version, package, sums, installer })
}

/// `SHA256SUMS.txt` lesen: `<hex>  <name>` bzw. `<hex> *<name>` je Zeile → Name → hex (klein).
pub fn parse_sums(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((hash, name)) = line.split_once(char::is_whitespace) else { continue };
        let name = name.trim_start().trim_start_matches('*').trim();
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) && !name.is_empty() {
            // Pfade aus `sha256sum dist/*` auf den Dateinamen kürzen
            let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
            out.insert(name.to_string(), hash.to_ascii_lowercase());
        }
    }
    out
}

/// SHA-256 einer Datei als Hex-Text (klein).
pub fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path).with_context(|| format!("{} öffnen", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).with_context(|| format!("{} lesen", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Prüft eine heruntergeladene Datei gegen `SHA256SUMS.txt` und (falls vorhanden) den
/// `digest` des Assets. Beides muss passen; fehlt der Eintrag in den Summen, ist das ein Fehler.
pub fn verify(path: &Path, asset: &Asset, sums: &HashMap<String, String>) -> Result<()> {
    let expected = sums.get(&asset.name).with_context(|| format!("{} steht nicht in {SUMS_NAME}", asset.name))?;
    let actual = sha256_file(path)?;
    ensure!(&actual == expected, "Prüfsumme von {} falsch (erwartet {expected}, erhalten {actual})", asset.name);
    if let Some(d) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) {
        ensure!(d.eq_ignore_ascii_case(&actual), "Prüfsumme von {} passt nicht zur Angabe von GitHub", asset.name);
    }
    if asset.size > 0 {
        let len = std::fs::metadata(path)?.len();
        ensure!(len == asset.size, "{}: {len} statt {} Bytes", asset.name, asset.size);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Netzwerk
// ---------------------------------------------------------------------------

/// Netzwerkzugriff (in Tests ersetzt).
pub trait Http: Send + Sync {
    /// Text holen (JSON der API, `SHA256SUMS.txt`).
    fn get_text(&self, url: &str) -> Result<String>;
    /// Datei nach `dest` laden; `progress(geladen, gesamt)` gibt `false` zurück zum Abbrechen.
    fn download(&self, url: &str, dest: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<()>;
}

/// Echter Zugriff über HTTPS (ureq, TLS des Betriebssystems).
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl Default for UreqHttp {
    fn default() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build())
            .timeout_connect(Some(std::time::Duration::from_secs(20)))
            .build()
            .into();
        UreqHttp { agent }
    }
}

const USER_AGENT: &str = concat!("fotoSync-Updater/", env!("CARGO_PKG_VERSION"));

impl Http for UreqHttp {
    fn get_text(&self, url: &str) -> Result<String> {
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/vnd.github+json")
            .call()
            .with_context(|| format!("{url} abrufen"))?;
        resp.body_mut().with_config().limit(4 * 1024 * 1024).read_to_string().with_context(|| format!("{url} lesen"))
    }

    fn download(&self, url: &str, dest: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<()> {
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/octet-stream")
            .call()
            .with_context(|| format!("{url} laden"))?;
        let total = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut r = resp.body_mut().with_config().limit(2 * 1024 * 1024 * 1024).reader();
        let mut out = std::io::BufWriter::new(std::fs::File::create(dest).with_context(|| format!("{} anlegen", dest.display()))?);
        let mut buf = vec![0u8; 1 << 16];
        let mut got = 0u64;
        loop {
            let n = r.read(&mut buf).with_context(|| format!("{url} laden"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            got += n as u64;
            if !progress(got, total) {
                bail!("abgebrochen");
            }
        }
        out.flush()?;
        Ok(())
    }
}

/// Neueres Release als `current`? Entwürfe und Vorabversionen zählen nicht.
pub fn check(http: &dyn Http, repo: &str, current: &Version) -> Result<Option<Release>> {
    ensure!(valid_repo(repo), "Repository „{repo}“ ist ungültig (erwartet besitzer/name)");
    let json = http.get_text(&format!("https://api.github.com/repos/{repo}/releases/latest"))?;
    let rel = Release::parse(&json)?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let v = rel.version().with_context(|| format!("Tag „{}“ ist keine Versionsnummer", rel.tag_name))?;
    Ok((v > *current).then_some(rel))
}

/// Alle veröffentlichten Releases (neueste zuerst, höchstens 50), ohne Entwürfe und
/// Vorabversionen – für die Versionsliste im Hilfefenster.
pub fn list_releases(http: &dyn Http, repo: &str) -> Result<Vec<Release>> {
    ensure!(valid_repo(repo), "Repository „{repo}“ ist ungültig (erwartet besitzer/name)");
    let json = http.get_text(&format!("https://api.github.com/repos/{repo}/releases?per_page=50"))?;
    let all: Vec<Release> = serde_json::from_str(&json).context("Antwort von GitHub ist keine Release-Liste")?;
    let mut out: Vec<Release> = all.into_iter().filter(|r| !r.draft && !r.prerelease && r.version().is_some()).collect();
    out.sort_by(|a, b| b.version().cmp(&a.version()));
    Ok(out)
}

/// Ein bestimmtes Release (`tag`, z. B. `v0.1.4`), das neuer als `current` sein muss –
/// ältere Versionen werden nicht installiert (die Library könnte schon ein neueres Format haben).
pub fn release_by_tag(http: &dyn Http, repo: &str, tag: &str, current: &Version) -> Result<Release> {
    ensure!(valid_repo(repo), "Repository „{repo}“ ist ungültig (erwartet besitzer/name)");
    ensure!(tag.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c)) && !tag.is_empty(), "Version „{tag}“ ist ungültig");
    let json = http.get_text(&format!("https://api.github.com/repos/{repo}/releases/tags/{tag}"))?;
    let rel = Release::parse(&json)?;
    let v = rel.version().with_context(|| format!("Tag „{}“ ist keine Versionsnummer", rel.tag_name))?;
    ensure!(v > *current, "Version {v} ist nicht neuer als die installierte {current}");
    Ok(rel)
}

/// Lädt Paket und Prüfsummen nach `work_dir`, prüft sie und entpackt das Paket in
/// `work_dir/staged`. Gibt den Bereitstellungsordner zurück.
pub fn download_and_verify(
    http: &dyn Http,
    release: &Release,
    platform: &str,
    work_dir: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<PathBuf> {
    let sel = select_assets(release, platform)?;
    std::fs::create_dir_all(work_dir).with_context(|| format!("{} anlegen", work_dir.display()))?;
    let sums = parse_sums(&http.get_text(&sel.sums.browser_download_url)?);
    let archive = work_dir.join(&sel.package.name);
    let part = work_dir.join(format!("{}.part", sel.package.name));
    let _ = std::fs::remove_file(&part);
    http.download(&sel.package.browser_download_url, &part, progress)?;
    if let Err(e) = verify(&part, sel.package, &sums) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let _ = std::fs::remove_file(&archive);
    std::fs::rename(&part, &archive)?;
    let staged = work_dir.join("staged");
    if staged.exists() {
        std::fs::remove_dir_all(&staged).with_context(|| format!("{} leeren", staged.display()))?;
    }
    extract_tar_gz(&archive, &staged)?;
    ensure!(std::fs::read_dir(&staged)?.next().is_some(), "Paket {} ist leer", sel.package.name);
    Ok(staged)
}

/// Entpackt ein `.tar.gz`; Einträge mit absoluten Pfaden oder `..` werden abgelehnt.
pub fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    let f = std::fs::File::open(archive).with_context(|| format!("{} öffnen", archive.display()))?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(std::io::BufReader::new(f)));
    std::fs::create_dir_all(dest)?;
    for entry in ar.entries().context("Paket lesen")? {
        let mut entry = entry.context("Paket lesen")?;
        let path = entry.path().context("Pfad im Paket")?.into_owned();
        ensure!(
            path.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)),
            "unzulässiger Pfad im Paket: {}",
            path.display()
        );
        let ty = entry.header().entry_type();
        ensure!(ty.is_file() || ty.is_dir(), "unzulässiger Eintrag im Paket: {}", path.display());
        entry.unpack_in(dest).with_context(|| format!("{} entpacken", path.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Installieren
// ---------------------------------------------------------------------------

#[cfg(test)]
thread_local! {
    /// Test-Hook: Einsetzen dieses Eintrags schlägt fehl (prüft das Zurückrollen).
    static FAIL_ON: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

const NEW_SUFFIX: &str = ".new-update";
const OLD_SUFFIX: &str = ".old-update";

/// Ordner, dessen Inhalt das Paket ersetzt: der Programmordner; unter macOS der Ordner,
/// in dem die `.app`-Bündel liegen (`…/fotoSync.app/Contents/MacOS/fotosync` → `…`).
pub fn install_root() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("Programmpfad")?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    install_root_of(&exe)
}

pub fn install_root_of(exe: &Path) -> Result<PathBuf> {
    let dir = exe.parent().context("Programmordner")?;
    if cfg!(target_os = "macos") {
        if let Some(app) = dir.parent().and_then(|c| c.parent()).filter(|a| a.extension().is_some_and(|e| e == "app")) {
            return Ok(app.parent().context("Ordner des App-Bündels")?.to_path_buf());
        }
    }
    Ok(dir.to_path_buf())
}

/// Darf der Updater hier Dateien tauschen? Nicht in Entwickler-Builds (`target\debug|release`),
/// nicht in Systemordnern der Paketverwaltung und nur, wenn der Ordner beschreibbar ist.
/// Der Grund ist für die Anzeige (Oberflächensprache) und landet in [`Status::blocked`].
pub fn self_update_blocker(root: &Path) -> Option<String> {
    let comps: Vec<String> = root.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    if comps.windows(2).any(|w| w[0] == "target" && (w[1] == "debug" || w[1] == "release")) || comps.last().is_some_and(|c| c == "deps") {
        return Some(crate::tr!("Entwickler-Build (Cargo-Zielordner) – wird nicht automatisch ersetzt").into());
    }
    #[cfg(target_os = "linux")]
    if root.starts_with("/usr") || root.starts_with("/opt") {
        return Some(crate::tr!("über die Paketverwaltung installiert – bitte das .deb-Paket installieren").into());
    }
    let probe = root.join(format!(".fotosync-write-test-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            None
        }
        Err(_) => Some(crate::tr!("{dir} ist nicht beschreibbar – bitte den Installer verwenden", dir = root.display())),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

fn copy_recursive(src: &Path, dst: &Path) -> Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst).with_context(|| format!("{} anlegen", dst.display()))?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_recursive(&e.path(), &dst.join(e.file_name()))?;
        }
    } else {
        std::fs::copy(src, dst).with_context(|| format!("{} nach {} kopieren", src.display(), dst.display()))?;
    }
    Ok(())
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// Alte Kopie wegräumen; eine noch laufende EXE lässt sich nicht löschen, wohl aber umbenennen.
fn clear_old(old: &Path) -> Result<()> {
    if std::fs::symlink_metadata(old).is_err() {
        return Ok(());
    }
    if remove_any(old).is_ok() {
        return Ok(());
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    let alt = with_suffix(old, &format!("-{t}"));
    std::fs::rename(old, &alt).with_context(|| format!("{} wegräumen", old.display()))
}

/// Ergebnis von [`apply`]: ausgetauschte Einträge (Namen im Programmordner).
#[derive(Debug, Default)]
pub struct Applied {
    pub replaced: Vec<String>,
}

/// Ersetzt die Einträge von `root` durch die aus `staged` (siehe Modul-Doku). Entweder alles
/// oder nichts: bei einem Fehler wird der vorige Stand wiederhergestellt.
pub fn apply(staged: &Path, root: &Path) -> Result<Applied> {
    let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(staged).with_context(|| format!("{} lesen", staged.display()))?.filter_map(|e| e.ok().map(|e| e.file_name())).collect();
    names.sort();
    ensure!(!names.is_empty(), "nichts zu installieren");

    // 1. Neue Dateien neben die alten kopieren (langsamer Teil, ändert noch nichts Laufendes)
    let cleanup_new = |names: &[std::ffi::OsString]| {
        for n in names {
            let _ = remove_any(&with_suffix(&root.join(n), NEW_SUFFIX));
        }
    };
    for n in &names {
        let new = with_suffix(&root.join(n), NEW_SUFFIX);
        let _ = remove_any(&new);
        if let Err(e) = copy_recursive(&staged.join(n), &new) {
            cleanup_new(&names);
            return Err(e);
        }
    }

    // 2. Umbenennen: alt → .old-update, neu → Name. Bei Fehler zurückrollen.
    let mut done: Vec<(PathBuf, bool)> = Vec::new(); // (Ziel, hatte vorher eine Datei)
    let mut result: Result<()> = Ok(());
    for n in &names {
        let target = root.join(n);
        let old = with_suffix(&target, OLD_SUFFIX);
        let new = with_suffix(&target, NEW_SUFFIX);
        let step = (|| -> Result<bool> {
            clear_old(&old)?;
            let existed = std::fs::symlink_metadata(&target).is_ok();
            if existed {
                std::fs::rename(&target, &old).with_context(|| format!("{} umbenennen", target.display()))?;
            }
            #[cfg(test)]
            if FAIL_ON.with(|f| f.borrow().as_deref() == Some(n.to_string_lossy().as_ref())) {
                if existed {
                    let _ = std::fs::rename(&old, &target);
                }
                bail!("Testfehler bei {}", target.display());
            }
            if let Err(e) = std::fs::rename(&new, &target) {
                if existed {
                    let _ = std::fs::rename(&old, &target);
                }
                return Err(anyhow::Error::new(e).context(format!("{} einsetzen", target.display())));
            }
            Ok(existed)
        })();
        match step {
            Ok(existed) => done.push((target, existed)),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    if let Err(e) = result {
        for (target, existed) in done.into_iter().rev() {
            let _ = remove_any(&target);
            if existed {
                let _ = std::fs::rename(with_suffix(&target, OLD_SUFFIX), &target);
            }
        }
        cleanup_new(&names);
        return Err(e.context("Update zurückgerollt"));
    }
    Ok(Applied { replaced: names.iter().map(|n| n.to_string_lossy().into_owned()).collect() })
}

/// Reste früherer Updates (`*.old-update*`, `*.new-update`) im Programmordner löschen –
/// was noch läuft, bleibt bis zum nächsten Mal liegen.
pub fn cleanup_old(root: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(root) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if (name.contains(OLD_SUFFIX) || name.ends_with(NEW_SUFFIX)) && remove_any(&e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// Arbeitsordner für Downloads: `%LOCALAPPDATA%\fotoSync\updates` (fest, unabhängig vom Vorschau-Cache).
pub fn work_dir() -> PathBuf {
    crate::paths::local_dir().join("updates")
}

// ---------------------------------------------------------------------------
// Gemeinsamer Stand (fotoSync schreibt, fotoLib/fotoViewer lesen)
// ---------------------------------------------------------------------------

/// Stand der Aktualisierung in `%APPDATA%\fotoSync\update-status.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Status {
    /// Letzte Prüfung (Unix-Sekunden); 0 = noch nie.
    pub checked_at: i64,
    /// Neueste verfügbare Version, falls neuer als die installierte.
    pub available: Option<String>,
    /// Release-Seite (Versionshinweise).
    pub url: String,
    /// Versionshinweise (Markdown-Text des Releases, gekürzt).
    pub notes: String,
    /// Zuletzt installierte Version (nach einem Update; Programme mit älterer Version
    /// sollten neu gestartet werden).
    pub installed: Option<String>,
    /// Was der Dienst gerade tut („lädt …“, „wartet auf Ende des Backups“); leer = nichts.
    pub activity: String,
    /// Letzter Fehler (leer = keiner).
    pub error: String,
    /// Warum der Updater hier nicht selbst tauschen kann (z. B. Entwickler-Build).
    pub blocked: String,
}

impl Status {
    pub fn path() -> PathBuf {
        crate::paths::app_dir().join("update-status.json")
    }

    pub fn load() -> Status {
        std::fs::read_to_string(Self::path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        std::fs::create_dir_all(path.parent().context("Konfigurationsordner")?)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Verfügbare Version, sofern neuer als dieses Programm.
    pub fn newer_available(&self) -> Option<Version> {
        self.available.as_deref().and_then(Version::parse).filter(|v| *v > Version::current())
    }

    /// Wurde inzwischen eine neuere Version installiert, als dieses Programm hat?
    pub fn restart_needed(&self) -> Option<Version> {
        self.installed.as_deref().and_then(Version::parse).filter(|v| *v > Version::current())
    }
}

/// Fragt GitHub und schreibt das Ergebnis in den [`Status`]. Gemeinsam für fotoSync (täglich
/// und bei jedem Start) und fotoLib (beim Öffnen). `repo_setting` ist `update_repo` aus der
/// Konfiguration; `manual` meldet einen fehlenden Repository-Eintrag als Fehler.
/// `Some`, wenn eine neuere Version da ist.
pub fn check_and_store(repo_setting: &str, manual: bool) -> Result<Option<Release>> {
    let now = || chrono::Utc::now().timestamp();
    let Some(repo) = repo(repo_setting) else {
        let mut st = Status::load();
        st.checked_at = now();
        st.error = if manual { crate::tr!("Kein Update-Repository eingetragen (Entwickler-Build).").into() } else { String::new() };
        st.save()?;
        return Ok(None);
    };
    let mut st = Status::load();
    st.activity = crate::tk!("Suche nach Updates …").into();
    let _ = st.save();
    let res = check(&UreqHttp::default(), &repo, &Version::current());
    let mut st = Status::load();
    st.activity.clear();
    st.checked_at = now();
    match &res {
        Ok(Some(rel)) => {
            st.available = rel.version().map(|v| v.to_string());
            st.url = rel.html_url.clone();
            st.notes = short_notes(rel.body.as_deref().unwrap_or(""));
            st.error.clear();
            log::info!("Update verfügbar: {} ({})", rel.tag_name, rel.html_url);
        }
        Ok(None) => {
            st.available = None;
            st.notes.clear();
            st.error.clear();
        }
        Err(e) => st.error = crate::tr!("Prüfung fehlgeschlagen: {e}", e = format!("{e:#}")),
    }
    let root = install_root().ok();
    st.blocked = root.as_deref().and_then(self_update_blocker).unwrap_or_default();
    st.save()?;
    res
}

/// Versionshinweise (Markdown aus dem Release) als einfache Zeilen für die Anzeige:
/// `(Überschrift?, Text)`. Fett-Sterne fallen weg, Listenpunkte werden zu „•“, die
/// Zeile „Full Changelog“ entfällt (dafür gibt es den Link zur Release-Seite).
pub fn note_lines(notes: &str) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    for line in notes.lines() {
        let t = line.trim_end();
        if t.contains("Full Changelog") {
            continue;
        }
        let clean = |s: &str| s.replace("**", "");
        if let Some(h) = t.trim_start().strip_prefix('#') {
            out.push((true, clean(h.trim_start_matches('#').trim())));
        } else if let Some(item) = t.trim_start().strip_prefix("- ").or_else(|| t.trim_start().strip_prefix("* ")) {
            out.push((false, format!("• {}", clean(item.trim()))));
        } else if t.starts_with("  ") && !t.trim().is_empty() && out.last().is_some_and(|(h, _)| !h) {
            // Fortsetzung eines Listenpunkts
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(&clean(t.trim()));
            }
        } else if !t.trim().is_empty() {
            out.push((false, clean(t.trim())));
        }
    }
    out
}

/// Für fotoLib beim Öffnen: prüft im Hintergrund, falls Updates eingeschaltet sind und die
/// letzte Prüfung (egal von welchem Programm) älter als `max_age_secs` ist. Das Ergebnis
/// landet im [`Status`], den [`crate::ui_kit::update_dialog`] anzeigt.
pub fn check_in_background_if_stale(max_age_secs: i64) {
    let cfg = crate::sync_config::Config::load().unwrap_or_default();
    if !cfg.update_check || repo(&cfg.update_repo).is_none() {
        return;
    }
    if chrono::Utc::now().timestamp() - Status::load().checked_at < max_age_secs {
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = check_and_store(&cfg.update_repo, false) {
            log::warn!("Update-Prüfung: {e:#}");
        }
    });
}

/// Versionshinweise aus dem eingebetteten `CHANGELOG.md` (für die Versionsliste ohne Internet):
/// `(Version, Datum, Text)` je Abschnitt `## [x.y.z] - Datum`, neueste zuerst; „Unreleased“ fehlt.
pub fn changelog() -> Vec<(Version, String, String)> {
    parse_changelog(include_str!("../../../CHANGELOG.md"))
}

fn parse_changelog(text: &str) -> Vec<(Version, String, String)> {
    let mut out: Vec<(Version, String, String)> = Vec::new();
    let mut cur: Option<(Version, String, String)> = None;
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("## [") {
            if let Some(c) = cur.take() {
                out.push(c);
            }
            let (ver, rest) = head.split_once(']').unwrap_or((head, ""));
            cur = Version::parse(ver).map(|v| (v, rest.trim_start_matches([' ', '-']).trim().to_string(), String::new()));
        } else if let Some((_, _, body)) = &mut cur {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some(c) = cur {
        out.push(c);
    }
    for (_, _, body) in &mut out {
        *body = body.trim().to_string();
    }
    out
}

/// Anforderung an den Dienst.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Jetzt nach Updates suchen.
    Check,
    /// Verfügbares Update jetzt installieren (sobald kein Sync/Backup läuft).
    Install,
    /// Eine bestimmte neuere Version installieren (Tag, z. B. `v0.1.4`), gewählt in der
    /// Versionsliste des Hilfefensters.
    InstallVersion(String),
}

fn request_path() -> PathBuf {
    crate::paths::app_dir().join("update.request")
}

/// Bittet fotoSync um Prüfung oder Installation (wird innerhalb weniger Sekunden gelesen).
pub fn request(r: Request) -> std::io::Result<()> {
    std::fs::create_dir_all(crate::paths::app_dir())?;
    let text = match r {
        Request::Check => "check".to_string(),
        Request::Install => "install".to_string(),
        Request::InstallVersion(tag) => format!("install {tag}"),
    };
    std::fs::write(request_path(), text)
}

/// Liest und entfernt eine Anforderung (nur der Dienst).
pub fn take_request() -> Option<Request> {
    let path = request_path();
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    Some(parse_request(&text))
}

fn parse_request(text: &str) -> Request {
    match text.trim().split_once(' ') {
        Some(("install", tag)) if !tag.trim().is_empty() => Request::InstallVersion(tag.trim().to_string()),
        _ if text.trim() == "install" => Request::Install,
        _ => Request::Check,
    }
}

/// Versionshinweise für die Anzeige kürzen.
pub fn short_notes(body: &str) -> String {
    let t: String = body.chars().take(1500).collect();
    if t.len() < body.len() { format!("{t} …") } else { t }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fotocore_update_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn version_parse_and_order() {
        assert_eq!(v("v1.2.3"), Version { major: 1, minor: 2, patch: 3, pre: String::new() });
        assert_eq!(v("1.2"), v("1.2.0"));
        assert_eq!(v("1.2.3+build7"), v("1.2.3"));
        assert_eq!(v("2.0.0-rc.1").pre, "rc.1");
        assert!(Version::parse("x1.2").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("").is_none());
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("0.10.0") > v("0.9.0"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.9"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha"));
        assert!(v("1.0.0-alpha.1") > v("1.0.0-alpha"));
        assert_eq!(v("v0.3.1").to_string(), "0.3.1");
        assert_eq!(Version::current().to_string(), VERSION);
    }

    #[test]
    fn repo_setting() {
        assert_eq!(repo("me/fotoSync").as_deref(), Some("me/fotoSync"));
        assert_eq!(repo(" /me/foto.sync/ ").as_deref(), Some("me/foto.sync"));
        assert_eq!(repo("me/a/b"), None);
        assert_eq!(repo("me/a b"), None);
        assert_eq!(repo("https://evil"), None);
        assert_eq!(repo(""), BUILD_REPO.map(str::to_string));
    }

    #[test]
    fn platform_names() {
        assert_eq!(platform_for("windows", "x86_64"), "windows-x64");
        assert_eq!(platform_for("macos", "aarch64"), "macos-arm64");
        assert_eq!(platform_for("linux", "x86_64"), "linux-x64");
        assert_eq!(package_name(&v("1.2.3"), "windows-x64"), "fotoSync-1.2.3-windows-x64.tar.gz");
        assert_eq!(installer_name(&v("1.2.3"), "windows-x64").unwrap(), "fotoSync-1.2.3-windows-x64-setup.exe");
        assert_eq!(installer_name(&v("1.2.3"), "macos-arm64").unwrap(), "fotoSync-1.2.3-macos-arm64.dmg");
        assert_eq!(installer_name(&v("1.2.3"), "linux-x64").unwrap(), "fotoSync-1.2.3-linux-x64.deb");
    }

    fn release_json(tag: &str, names: &[&str]) -> String {
        let assets: Vec<String> = names
            .iter()
            .map(|n| format!(r#"{{"name":"{n}","browser_download_url":"https://dl/{n}","size":0}}"#))
            .collect();
        format!(r#"{{"tag_name":"{tag}","name":"fotoSync {tag}","body":"Neu: alles","html_url":"https://gh/rel","draft":false,"prerelease":false,"assets":[{}]}}"#, assets.join(","))
    }

    #[test]
    fn asset_selection() {
        let rel = Release::parse(&release_json(
            "v0.2.0",
            &[
                "SHA256SUMS.txt",
                "fotoSync-0.2.0-windows-x64.tar.gz",
                "fotoSync-0.2.0-windows-x64-setup.exe",
                "fotoSync-0.2.0-linux-x64.tar.gz",
                "fotoSync-0.2.0-macos-arm64.tar.gz",
                "fotoSync-0.2.0-macos-arm64.dmg",
            ],
        ))
        .unwrap();
        let s = select_assets(&rel, "windows-x64").unwrap();
        assert_eq!(s.version, v("0.2.0"));
        assert_eq!(s.package.name, "fotoSync-0.2.0-windows-x64.tar.gz");
        assert_eq!(s.installer.unwrap().name, "fotoSync-0.2.0-windows-x64-setup.exe");
        assert_eq!(s.sums.name, SUMS_NAME);
        let s = select_assets(&rel, "linux-x64").unwrap();
        assert!(s.installer.is_none());
        assert_eq!(select_assets(&rel, "macos-arm64").unwrap().installer.unwrap().name, "fotoSync-0.2.0-macos-arm64.dmg");
        let e = select_assets(&rel, "windows-arm64").unwrap_err().to_string();
        assert!(e.contains("kein Paket"), "{e}");
        let no_sums = Release::parse(&release_json("v0.2.0", &["fotoSync-0.2.0-windows-x64.tar.gz"])).unwrap();
        assert!(select_assets(&no_sums, "windows-x64").is_err());
        let bad_tag = Release::parse(&release_json("latest", &[])).unwrap();
        assert!(select_assets(&bad_tag, "windows-x64").is_err());
    }

    #[test]
    fn sums_parsing() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!("{a}  fotoSync-1.0.0-linux-x64.tar.gz\n{b} *dist/fotoSync-1.0.0-windows-x64.tar.gz\n# Kommentar\nkaputt\n123 zu-kurz\n");
        let m = parse_sums(&text);
        assert_eq!(m.len(), 2);
        assert_eq!(m["fotoSync-1.0.0-linux-x64.tar.gz"], a);
        assert_eq!(m["fotoSync-1.0.0-windows-x64.tar.gz"], "b".repeat(64));
    }

    #[test]
    fn checksum_verification() {
        let d = tmp("verify");
        let f = d.join("pkg.tar.gz");
        std::fs::write(&f, b"abc").unwrap();
        // SHA-256("abc")
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_file(&f).unwrap(), abc);
        let mut asset = Asset { name: "pkg.tar.gz".into(), browser_download_url: String::new(), size: 3, digest: Some(format!("sha256:{abc}")) };
        let sums: HashMap<String, String> = [("pkg.tar.gz".to_string(), abc.to_string())].into();
        verify(&f, &asset, &sums).unwrap();
        // falsche Summe
        let wrong: HashMap<String, String> = [("pkg.tar.gz".to_string(), "0".repeat(64))].into();
        assert!(verify(&f, &asset, &wrong).is_err());
        // fehlender Eintrag
        assert!(verify(&f, &asset, &HashMap::new()).is_err());
        // GitHub-Digest widerspricht
        asset.digest = Some(format!("sha256:{}", "1".repeat(64)));
        assert!(verify(&f, &asset, &sums).is_err());
        // falsche Größe
        asset.digest = None;
        asset.size = 4;
        assert!(verify(&f, &asset, &sums).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Nachgebautes GitHub: URLs → Inhalte; zählt Downloads.
    struct MockHttp {
        files: HashMap<String, Vec<u8>>,
        calls: Mutex<Vec<String>>,
    }

    impl Http for MockHttp {
        fn get_text(&self, url: &str) -> Result<String> {
            self.calls.lock().unwrap().push(url.to_string());
            let b = self.files.get(url).with_context(|| format!("404 {url}"))?;
            Ok(String::from_utf8(b.clone())?)
        }
        fn download(&self, url: &str, dest: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<()> {
            self.calls.lock().unwrap().push(url.to_string());
            let b = self.files.get(url).with_context(|| format!("404 {url}"))?;
            std::fs::write(dest, b)?;
            if !progress(b.len() as u64, b.len() as u64) {
                bail!("abgebrochen");
            }
            Ok(())
        }
    }

    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        {
            let mut b = tar::Builder::new(&mut gz);
            for (name, data) in files {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o755);
                h.set_cksum();
                b.append_data(&mut h, name, *data).unwrap();
            }
            b.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    fn sha_hex(data: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn mock_github(tag: &str, pkg: &[u8], sum_of: &[u8]) -> MockHttp {
        let ver = Version::parse(tag).unwrap();
        let pkg_name = package_name(&ver, "windows-x64");
        let mut files = HashMap::new();
        files.insert("https://api.github.com/repos/me/foto/releases/latest".to_string(), release_json(tag, &[SUMS_NAME, &pkg_name]).into_bytes());
        files.insert(format!("https://dl/{SUMS_NAME}"), format!("{}  {pkg_name}\n", sha_hex(sum_of)).into_bytes());
        files.insert(format!("https://dl/{pkg_name}"), pkg.to_vec());
        MockHttp { files, calls: Mutex::new(Vec::new()) }
    }

    #[test]
    fn check_finds_newer_release_only() {
        let http = mock_github("v0.5.0", b"", b"");
        let rel = check(&http, "me/foto", &v("0.4.9")).unwrap().unwrap();
        assert_eq!(rel.version().unwrap(), v("0.5.0"));
        assert!(check(&http, "me/foto", &v("0.5.0")).unwrap().is_none());
        assert!(check(&http, "me/foto", &v("0.6.0")).unwrap().is_none());
        assert!(check(&http, "nicht gültig", &v("0.1.0")).is_err());
        assert!(check(&http, "me/anders", &v("0.1.0")).is_err()); // 404
        // Vorabversionen und Entwürfe zählen nicht
        let mut pre = mock_github("v0.6.0-beta.1", b"", b"");
        let url = "https://api.github.com/repos/me/foto/releases/latest".to_string();
        let json = String::from_utf8(pre.files[&url].clone()).unwrap().replace(r#""prerelease":false"#, r#""prerelease":true"#);
        pre.files.insert(url, json.into_bytes());
        assert!(check(&pre, "me/foto", &v("0.1.0")).unwrap().is_none());
    }

    #[test]
    fn download_verify_extract() {
        let pkg = tar_gz(&[("fotosync.exe", b"NEU-SYNC"), ("fotolib.exe", b"NEU-LIB"), ("help/readme.txt", b"x")]);
        let http = mock_github("v0.5.0", &pkg, &pkg);
        let rel = check(&http, "me/foto", &v("0.1.0")).unwrap().unwrap();
        let work = tmp("dl");
        let mut seen = 0;
        let staged = download_and_verify(&http, &rel, "windows-x64", &work, &mut |g, _| {
            seen = g;
            true
        })
        .unwrap();
        assert_eq!(seen, pkg.len() as u64);
        assert_eq!(std::fs::read(staged.join("fotosync.exe")).unwrap(), b"NEU-SYNC");
        assert_eq!(std::fs::read(staged.join("help/readme.txt")).unwrap(), b"x");
        // erneut: Bereitstellungsordner wird geleert und neu befüllt
        download_and_verify(&http, &rel, "windows-x64", &work, &mut |_, _| true).unwrap();
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn download_rejects_bad_checksum() {
        let pkg = tar_gz(&[("fotosync.exe", b"NEU")]);
        let http = mock_github("v0.5.0", &pkg, b"etwas anderes");
        let rel = check(&http, "me/foto", &v("0.1.0")).unwrap().unwrap();
        let work = tmp("badsum");
        let e = download_and_verify(&http, &rel, "windows-x64", &work, &mut |_, _| true).unwrap_err().to_string();
        assert!(e.contains("Prüfsumme"), "{e}");
        assert!(!work.join("staged").exists());
        assert!(std::fs::read_dir(&work).unwrap().next().is_none(), "Teil-Download bleibt nicht liegen");
        // Abbruch über den Fortschritt
        let http = mock_github("v0.5.0", &pkg, &pkg);
        assert!(download_and_verify(&http, &rel, "windows-x64", &work, &mut |_, _| false).is_err());
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn extract_rejects_path_traversal() {
        let d = tmp("trav");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        {
            let mut b = tar::Builder::new(&mut gz);
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            // set_path lehnt „..“ ab – darum den Namen direkt ins Feld schreiben
            let name = b"../boese.exe";
            h.as_old_mut().name[..name.len()].copy_from_slice(name);
            h.set_cksum();
            b.append(&h, &b"x"[..]).unwrap();
            b.finish().unwrap();
        }
        let ar = d.join("x.tar.gz");
        std::fs::write(&ar, gz.finish().unwrap()).unwrap();
        assert!(extract_tar_gz(&ar, &d.join("out")).is_err());
        assert!(!d.join("boese.exe").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_replaces_and_cleans_up() {
        let d = tmp("apply");
        let (staged, root) = (d.join("staged"), d.join("app"));
        std::fs::create_dir_all(staged.join("bundle.app/Contents")).unwrap();
        std::fs::create_dir_all(root.join("bundle.app/Contents")).unwrap();
        std::fs::write(staged.join("fotosync.exe"), b"neu").unwrap();
        std::fs::write(staged.join("DirectML.dll"), b"dll-neu").unwrap();
        std::fs::write(staged.join("bundle.app/Contents/x"), b"neu").unwrap();
        std::fs::write(root.join("fotosync.exe"), b"alt").unwrap();
        std::fs::write(root.join("bundle.app/Contents/x"), b"alt").unwrap();
        std::fs::write(root.join("eigene.txt"), b"bleibt").unwrap();
        // Rest eines früheren Updates, der sich wegräumen lässt
        std::fs::write(root.join("fotosync.exe.old-update"), b"uralt").unwrap();

        let a = apply(&staged, &root).unwrap();
        assert_eq!(a.replaced.len(), 3);
        assert_eq!(std::fs::read(root.join("fotosync.exe")).unwrap(), b"neu");
        assert_eq!(std::fs::read(root.join("DirectML.dll")).unwrap(), b"dll-neu");
        assert_eq!(std::fs::read(root.join("bundle.app/Contents/x")).unwrap(), b"neu");
        assert_eq!(std::fs::read(root.join("eigene.txt")).unwrap(), b"bleibt");
        assert_eq!(std::fs::read(root.join("fotosync.exe.old-update")).unwrap(), b"alt");
        assert!(!root.join("fotosync.exe.new-update").exists());

        assert_eq!(cleanup_old(&root), 2); // fotosync.exe.old-update, bundle.app.old-update
        assert!(!root.join("fotosync.exe.old-update").exists());
        assert!(root.join("eigene.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_rolls_back_on_failure() {
        let d = tmp("rollback");
        let (staged, root) = (d.join("staged"), d.join("app"));
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        for n in ["a.exe", "b.exe", "c.exe"] {
            std::fs::write(staged.join(n), format!("neu-{n}")).unwrap();
        }
        std::fs::write(root.join("a.exe"), b"alt-a").unwrap();
        std::fs::write(root.join("c.exe"), b"alt-c").unwrap();
        // b.exe gibt es im Programmordner noch nicht; c.exe scheitert beim Einsetzen
        FAIL_ON.with(|f| *f.borrow_mut() = Some("c.exe".into()));
        let e = apply(&staged, &root).unwrap_err();
        FAIL_ON.with(|f| *f.borrow_mut() = None);
        assert!(format!("{e:#}").contains("zurückgerollt"), "{e:#}");
        assert_eq!(std::fs::read(root.join("a.exe")).unwrap(), b"alt-a", "a.exe zurückgerollt");
        assert_eq!(std::fs::read(root.join("c.exe")).unwrap(), b"alt-c");
        assert!(!root.join("b.exe").exists(), "neu hinzugekommene Datei wieder entfernt");
        let left: Vec<String> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left.len(), 2, "keine Reste: {left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn blocker_for_dev_builds() {
        assert!(self_update_blocker(Path::new(r"D:\dev\rust\fotoSync\target\release")).is_some());
        assert!(self_update_blocker(Path::new("/home/x/fotoSync/target/debug")).is_some());
        let d = tmp("blocker");
        assert!(self_update_blocker(&d).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn install_root_mac_bundle() {
        let exe = Path::new("/Applications/fotoSync.app/Contents/MacOS/fotosync");
        let root = install_root_of(exe).unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(root, Path::new("/Applications"));
        } else {
            assert_eq!(root, Path::new("/Applications/fotoSync.app/Contents/MacOS"));
        }
        // Backslash ist nur unter Windows ein Pfadtrenner
        #[cfg(windows)]
        assert_eq!(install_root_of(Path::new(r"C:\Prog\fotoSync\fotosync.exe")).unwrap(), Path::new(r"C:\Prog\fotoSync"));
    }

    #[test]
    fn status_versions() {
        let mut s = Status::default();
        assert!(s.newer_available().is_none());
        s.available = Some("999.0.0".into());
        assert_eq!(s.newer_available(), Some(v("999.0.0")));
        s.available = Some(VERSION.into());
        assert!(s.newer_available().is_none());
        s.installed = Some("999.1.0".into());
        assert_eq!(s.restart_needed(), Some(v("999.1.0")));
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Status>(&json).unwrap(), s);
        assert_eq!(serde_json::from_str::<Status>("{}").unwrap(), Status::default());
    }

    #[test]
    fn note_lines_markdown() {
        let n = "### New\r\n- Filter: **vier** Abschnitte,\r\n  neu sortiert\r\n\r\nText\r\n\r\n**Full Changelog**: https://x";
        assert_eq!(
            note_lines(n),
            vec![(true, "New".to_string()), (false, "• Filter: vier Abschnitte, neu sortiert".to_string()), (false, "Text".to_string())]
        );
    }


    #[test]
    fn request_roundtrip_text() {
        assert_eq!(parse_request("check"), Request::Check);
        assert_eq!(parse_request("install\n"), Request::Install);
        assert_eq!(parse_request("install v0.1.4\r\n"), Request::InstallVersion("v0.1.4".into()));
        assert_eq!(parse_request("quatsch"), Request::Check);
    }

    #[test]
    fn changelog_sections() {
        let t = "# Changelog\n\n## [Unreleased]\n- neu\n\n## [0.1.4] - 2026-12-12\n\n### New\n- A\n\n## [0.1.3] - 2026-12-11\n- B\n";
        let c = parse_changelog(t);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].0, v("0.1.4"));
        assert_eq!(c[0].1, "2026-12-12");
        assert_eq!(c[0].2, "### New\n- A");
        assert_eq!(c[1].2, "- B");
        // das eingebettete CHANGELOG.md hat die aktuelle Version
        assert!(changelog().iter().any(|(ver, _, _)| *ver == Version::current()));
    }

    #[test]
    fn list_and_tag() {
        let mut http = mock_github("v0.5.0", b"", b"");
        let list = format!("[{},{}]", release_json("v0.4.0", &[]), release_json("v0.5.0", &[]));
        http.files.insert("https://api.github.com/repos/me/foto/releases?per_page=50".into(), list.into_bytes());
        let rels = list_releases(&http, "me/foto").unwrap();
        assert_eq!(rels.iter().map(|r| r.tag_name.as_str()).collect::<Vec<_>>(), ["v0.5.0", "v0.4.0"]);
        http.files.insert("https://api.github.com/repos/me/foto/releases/tags/v0.5.0".into(), release_json("v0.5.0", &[]).into_bytes());
        assert!(release_by_tag(&http, "me/foto", "v0.5.0", &v("0.4.0")).is_ok());
        assert!(release_by_tag(&http, "me/foto", "v0.5.0", &v("0.5.0")).is_err()); // nicht neuer
        assert!(release_by_tag(&http, "me/foto", "v0.5.0/../x", &v("0.1.0")).is_err());
    }

}
