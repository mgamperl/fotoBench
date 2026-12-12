//! Programm-Updates im Hintergrunddienst (Logik in `fotocore::update`).
//!
//! Ein Thread prüft alle paar Sekunden die Anforderungsdatei (fotoLib, fotoViewer und das
//! Einstellungsfenster schreiben sie) und einmal am Tag GitHub. Gefundene Updates werden
//! gemeldet; installiert wird auf Wunsch bzw. mit „automatisch aktualisieren“ – aber nie,
//! solange ein Sync oder Backup läuft. Nach dem Austausch startet sich der Dienst neu
//! (`--after-update`); fotoLib und fotoViewer zeigen dann „bitte neu starten“.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
#[cfg(windows)]
use fotocore::update::Http;
use fotocore::update::{self, Release, Request, Status, Version};

use crate::config::Config;
use fotocore::tr;
use crate::system::notify;

/// Während des Austauschs: keine neuen Syncs oder Backups beginnen.
pub static UPDATING: AtomicBool = AtomicBool::new(false);

/// Erste automatische Prüfung erst einige Zeit nach dem Start (Anmeldung nicht ausbremsen).
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(120);

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn save(st: &Status) {
    if let Err(e) = st.save() {
        log::warn!("Update-Status speichern: {e:#}");
    }
}

/// Startet den Update-Thread. `busy()` meldet, ob gerade ein Sync oder Backup läuft.
pub fn start(busy: impl Fn() -> bool + Send + 'static) {
    std::thread::spawn(move || {
        if let Ok(root) = update::install_root() {
            let n = update::cleanup_old(&root);
            if n > 0 {
                log::info!("{n} Reste eines früheren Updates entfernt");
            }
        }
        // Laufende Aktivität eines beendeten Dienstes nicht stehen lassen
        let mut st = Status::load();
        if !st.activity.is_empty() {
            st.activity.clear();
            save(&st);
        }
        let started = Instant::now();
        let mut pending_install = false;
        let mut notified: Option<String> = None;
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let cfg = Config::load().unwrap_or_default();
            let req = update::take_request();
            let due = cfg.update_check && started.elapsed() >= FIRST_CHECK_DELAY && now() - Status::load().checked_at >= update::CHECK_INTERVAL_SECS;
            if req.is_some() || due {
                let manual = req.is_some();
                match check_now(&cfg, manual) {
                    Ok(Some(rel)) => {
                        let v = rel.tag_name.clone();
                        if notified.as_deref() != Some(v.as_str()) && !manual {
                            notified = Some(v.clone());
                            notify(
                                tr!("Update verfügbar"),
                                &if cfg.update_auto {
                                    tr!("Version {v} wird installiert, sobald kein Sync oder Backup läuft.", v)
                                } else {
                                    tr!("Version {v} ist verfügbar. Installieren im Tray-Menü oder unter Einstellungen → Allgemein.", v)
                                },
                            );
                        }
                        if cfg.update_auto || req == Some(Request::Install) {
                            pending_install = true;
                        }
                    }
                    Ok(None) => pending_install = false,
                    Err(e) => log::warn!("Update-Prüfung: {e:#}"),
                }
            }
            if pending_install {
                if busy() {
                    set_activity(tr!("Wartet, bis Sync und Backup fertig sind"));
                    continue;
                }
                pending_install = false;
                if let Err(e) = install(&cfg, &busy) {
                    log::error!("Update: {e:#}");
                    let mut st = Status::load();
                    st.activity.clear();
                    st.error = tr!("Update fehlgeschlagen: {e}", e = format!("{e:#}"));
                    save(&st);
                    notify(tr!("Update fehlgeschlagen"), &format!("{e:#}"));
                }
            }
        }
    });
}

fn set_activity(text: &str) {
    let mut st = Status::load();
    if st.activity != text {
        st.activity = text.to_string();
        save(&st);
    }
}

/// Fragt GitHub; schreibt das Ergebnis in den Status. `Some`, wenn eine neuere Version da ist.
fn check_now(cfg: &Config, manual: bool) -> Result<Option<Release>> {
    let mut st = Status::load();
    let Some(repo) = update::repo(&cfg.update_repo) else {
        st.checked_at = now();
        st.error = if manual { tr!("Kein Update-Repository eingetragen (Entwickler-Build).").into() } else { String::new() };
        save(&st);
        return Ok(None);
    };
    set_activity(tr!("Suche nach Updates …"));
    let res = update::check(&update::UreqHttp::default(), &repo, &Version::current());
    let mut st = Status::load();
    st.activity.clear();
    st.checked_at = now();
    match &res {
        Ok(Some(rel)) => {
            st.available = rel.version().map(|v| v.to_string());
            st.url = rel.html_url.clone();
            st.notes = update::short_notes(rel.body.as_deref().unwrap_or(""));
            st.error.clear();
            log::info!("Update verfügbar: {} ({})", rel.tag_name, rel.html_url);
        }
        Ok(None) => {
            st.available = None;
            st.notes.clear();
            st.error.clear();
        }
        Err(e) => st.error = tr!("Prüfung fehlgeschlagen: {e}", e = format!("{e:#}")),
    }
    let root = update::install_root().ok();
    st.blocked = root.as_deref().and_then(update::self_update_blocker).unwrap_or_default();
    save(&st);
    res
}

/// Lädt, prüft und installiert das neueste Release, danach Neustart des Dienstes.
fn install(cfg: &Config, busy: &dyn Fn() -> bool) -> Result<()> {
    let repo = update::repo(&cfg.update_repo).context("kein Update-Repository eingetragen")?;
    let http = update::UreqHttp::default();
    let Some(rel) = update::check(&http, &repo, &Version::current())? else { return Ok(()) };
    let ver = rel.version().context("Versionsnummer")?;
    let platform = update::platform();
    let root = update::install_root()?;
    let exe = std::env::current_exe().context("Programmpfad")?;

    if let Some(why) = update::self_update_blocker(&root) {
        // Programmordner nicht beschreibbar (z. B. für alle Benutzer installiert):
        // Installer laden und starten, der fragt selbst nach Administratorrechten.
        #[cfg(windows)]
        if !dev_build(&root) {
            return run_installer(&http, &rel, &platform);
        }
        anyhow::bail!("{why}");
    }

    let work = update::work_dir().join(ver.to_string());
    let mut last = Instant::now() - Duration::from_secs(10);
    let staged = update::download_and_verify(&http, &rel, &platform, &work, &mut |got, total| {
        if last.elapsed() > Duration::from_millis(700) {
            last = Instant::now();
            let pct = if total > 0 { format!(" {} %", got * 100 / total) } else { String::new() };
            set_activity(&tr!("Lade Version {ver} …{pct}", ver, pct));
        }
        true
    })?;

    // Während des Downloads kann ein Sync begonnen haben
    while busy() {
        set_activity(tr!("Wartet, bis Sync und Backup fertig sind"));
        std::thread::sleep(Duration::from_secs(5));
    }
    UPDATING.store(true, Ordering::SeqCst);
    if busy() {
        UPDATING.store(false, Ordering::SeqCst);
        anyhow::bail!("Sync oder Backup hat gerade begonnen – nächster Versuch später");
    }
    set_activity(&tr!("Installiere Version {ver} …", ver));
    let applied = match update::apply(&staged, &root) {
        Ok(a) => a,
        Err(e) => {
            UPDATING.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
    log::info!("Update auf {ver} installiert: {}", applied.replaced.join(", "));
    let _ = std::fs::remove_dir_all(&work);
    let mut st = Status::load();
    st.installed = Some(ver.to_string());
    st.available = None;
    st.activity.clear();
    st.error.clear();
    save(&st);
    notify(tr!("Aktualisiert"), &tr!("fotoSync {ver} ist installiert. Offene Fenster von fotoLib und fotoViewer bitte neu starten.", ver));

    // Neustart mit der neuen EXE (gleicher Pfad); der neue Prozess wartet, bis dieser endet.
    match std::process::Command::new(&exe).arg("--after-update").spawn() {
        Ok(_) => {
            log::info!("Starte neu nach Update");
            std::process::exit(0);
        }
        Err(e) => {
            UPDATING.store(false, Ordering::SeqCst);
            Err(anyhow::Error::new(e).context("Neustart nach Update – bitte fotoSync von Hand neu starten"))
        }
    }
}

/// Entwickler-Build (Cargo-Zielordner)? Nicht am Text von `self_update_blocker` erkennen –
/// der ist übersetzt.
#[cfg(windows)]
fn dev_build(root: &std::path::Path) -> bool {
    let comps: Vec<String> = root.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    comps.windows(2).any(|w| w[0] == "target" && (w[1] == "debug" || w[1] == "release")) || comps.last().is_some_and(|c| c == "deps")
}

/// Windows ohne Schreibrecht im Programmordner: Installer laden, prüfen und starten.
#[cfg(windows)]
fn run_installer(http: &dyn Http, rel: &Release, platform: &str) -> Result<()> {
    let sel = update::select_assets(rel, platform)?;
    let inst = sel.installer.context("Release hat keinen Installer für diese Plattform")?;
    let work = update::work_dir().join(sel.version.to_string());
    std::fs::create_dir_all(&work)?;
    let sums = update::parse_sums(&http.get_text(&sel.sums.browser_download_url)?);
    let path = work.join(&inst.name);
    set_activity(&tr!("Lade Installer {ver} …", ver = &sel.version));
    http.download(&inst.browser_download_url, &path, &mut |_, _| true)?;
    update::verify(&path, inst, &sums)?;
    set_activity("");
    log::info!("Starte Installer {}", path.display());
    // /SILENT: Fortschritt sichtbar, keine Fragen; der Installer beendet fotoSync selbst
    std::process::Command::new(&path).args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).spawn().context("Installer starten")?;
    Ok(())
}

/// Text für den Menüeintrag im Tray (None = Eintrag „Nach Updates suchen“).
pub fn menu_text(st: &Status) -> Option<String> {
    if !st.activity.is_empty() {
        return Some(tr!("Update: {what}", what = &st.activity));
    }
    st.newer_available().map(|v| tr!("Update auf Version {v} installieren", v))
}
