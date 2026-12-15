//! Freie Textsuche über den Bildinhalt („Hund am Strand“, „sunset over the sea“).
//!
//! Jede Aufnahme mit KI-Bewertung hat einen normierten Bildvektor (SigLIP, Tabelle
//! `ai_embedding`, siehe [`crate::quality_ai`]). Der Suchtext wird mit dem Textteil desselben
//! Modells in einen Vektor desselben Raums übersetzt ([`prompt`]: „a photo of …“ davor); die
//! Kosinus-Ähnlichkeit sagt, wie gut Foto und Text zusammenpassen.
//!
//! **Welche Fotos treffen**: SigLIP-Kosinuswerte taugen nicht als feste Schwelle – je Suchtext
//! liegen die besten Fotos mal bei 0,10, mal bei 0,13, und selbst sinnloser Text kommt auf
//! ähnliche Werte. Die Rangfolge ist dagegen gut (Messung an einer echten Library mit
//! `fotofaces/examples/text_search_eval.rs`: bei „dog“/„cat“ waren die besten 200 Fotos zu 99 %
//! Tierfotos). Treffer sind daher Fotos, die höchstens [`SPAN`] hinter dem besten Foto der
//! ganzen Library liegen. Der Hintergrund-Thread geht dazu einmal je Suchtext über alle
//! Bildvektoren (eigene, nur lesende Verbindung zur Library aus [`register`]) und merkt sich die
//! Treffer als Menge (Ordner, Name). Die Suche selbst schlägt nur noch darin nach – über alle
//! Vektoren zu rechnen dauerte bei 80 000 Fotos rund eine Sekunde, zu lang für die Oberfläche.
//! Nach [`MAX_AGE`] wird ein Suchtext neu gerechnet (neue Fotos); bis dahin gilt die alte Liste.
//!
//! **Einbindung ins Suchfeld**: [`crate::album::Query::sql`] ergänzt die Textsuche (Ordner,
//! Dateiname, Stichwort) um „… oder der Bildinhalt passt“, sobald der Suchtext übersetzt ist
//! ([`lookup`]) – außer der Text ist genau der Name einer Person oder eines Stichworts (dann ist
//! das gemeint; ein Name ergäbe sonst zufällige Bildinhalt-Treffer). Die SQL-Funktion
//! `ai_text_hit(folder, stem, text)` ([`register`]) holt die Treffer über den Suchtext aus dem
//! Zwischenspeicher, so bleiben die SQL-Argumente reine Texte.
//!
//! **Textmodell**: liegt in `fotofaces::text` (ONNX Runtime) und meldet sich mit
//! [`set_embedder`] an – nur in Programmen, die es laden (fotoLib). Ohne Encoder bleibt die
//! Suche, wie sie war. [`lookup`] blockiert nie: fehlt der Suchtext im Zwischenspeicher, rechnet
//! ein Hintergrund-Thread ihn (immer nur den zuletzt gewünschten) und ruft danach den Rückruf aus
//! [`set_notify`], damit die Oberfläche die Suche neu lädt. Werkzeuge ohne Oberfläche (MCP)
//! nehmen [`prepare_blocking`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OpenFlags};

/// Rechnet den normierten Textvektor eines Texts (den [`prompt`]).
pub type Embedder = fn(&str) -> Result<Vec<f32>>;

/// Treffer liegen höchstens so weit (Kosinus) hinter dem besten Foto. Gemessen: 0,030 hält bei
/// Tieren 90–97 % Treffergenauigkeit; 0,045 bringt rund doppelt so viele Treffer bei 60–90 %.
pub const SPAN: f32 = 0.030;

static EMBEDDER: OnceLock<Embedder> = OnceLock::new();
/// Ein-/ausgeschaltet (fotoLib: mit der KI-Bewertung)
static ENABLED: AtomicBool = AtomicBool::new(true);
type Notify = Box<dyn Fn() + Send + Sync>;
static NOTIFY: OnceLock<Notify> = OnceLock::new();
/// Library-Datei für die Suche nach dem besten Foto (erste angemeldete Verbindung).
static DB_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Übersetzter Suchtext mit seinen Treffern.
pub struct Entry {
    /// Aufnahmen, deren Bildinhalt passt: Ordner → Namen (so geht das Nachschlagen mit `&str`,
    /// ohne die Texte je Zeile zu kopieren)
    pub hits: HashMap<String, HashSet<String>>,
    /// Berechnet um
    made: Instant,
}

/// Danach wird ein Suchtext neu gerechnet (inzwischen bewertete Fotos kommen dazu).
const MAX_AGE: Duration = Duration::from_secs(600);

#[derive(Default)]
struct State {
    /// Fertige Einträge je (vereinheitlichtem) Suchtext
    cache: HashMap<String, Arc<Entry>>,
    /// Vom Hintergrund-Thread zu rechnen (nur der zuletzt gewünschte)
    wanted: Option<String>,
    /// Rechnet gerade
    busy: bool,
    /// Letzter Fehler (z. B. Modell nicht ladbar) und wann; bis [`RETRY`] danach kein neuer Versuch
    failed: Option<(String, Instant)>,
    worker: bool,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
static WAKE: Condvar = Condvar::new();

/// Nach einem Fehler erst so viel später erneut versuchen.
const RETRY: Duration = Duration::from_secs(60);
/// Höchstens so viele Suchtexte behalten (je 3 KB).
const CACHE_MAX: usize = 200;

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Meldet das Textmodell an (einmal beim Programmstart).
pub fn set_embedder(f: Embedder) {
    let _ = EMBEDDER.set(f);
}

/// Rückruf, wenn ein Suchtext fertig übersetzt ist (Oberfläche lädt die Suche neu).
pub fn set_notify(f: impl Fn() + Send + Sync + 'static) {
    let _ = NOTIFY.set(Box::new(f));
}

/// Ein- oder ausschalten (aus: Suche wie ohne Textmodell, es wird nichts geladen).
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Ist ein Textmodell angemeldet und die Suche nach dem Bildinhalt eingeschaltet?
pub fn available() -> bool {
    EMBEDDER.get().is_some() && ENABLED.load(Ordering::Relaxed)
}

/// Text, den das Modell zu sehen bekommt: „a photo of …“ vor dem Suchtext (wie bei den
/// Szenen; ordnet laut Messung besser als der nackte Begriff), außer er beginnt schon so.
pub fn prompt(text: &str) -> String {
    let k = key(text);
    if ["a photo", "photo of", "a picture", "an image"].iter().any(|p| k.starts_with(p)) { k } else { format!("a photo of {k}") }
}

/// Vereinheitlichter Suchtext (Schlüssel des Zwischenspeichers).
fn key(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Taugt der Text für die Suche nach dem Bildinhalt? Mindestens drei Buchstaben, mehr
/// Buchstaben als Ziffern, und nichts, was nach Pfad oder Dateiname aussieht (`DSCF0012`,
/// `2025\12`, `bild.jpg`) – dort wäre die Bildinhalt-Suche nur Rauschen.
pub fn applies(text: &str) -> bool {
    let t = text.trim();
    let letters = t.chars().filter(|c| c.is_alphabetic()).count();
    let digits = t.chars().filter(|c| c.is_ascii_digit()).count();
    let file_like = |w: &str| w.rsplit_once('.').is_some_and(|(a, e)| !a.is_empty() && (2..=4).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()));
    let pathish = t.contains(['\\', '/', ':', '*', '%']) || t.split_whitespace().any(file_like);
    letters >= 3 && letters > digits && !pathish
}

/// Übersetzter Suchtext aus dem Zwischenspeicher. Fehlt er, wird er im Hintergrund gerechnet
/// (danach Rückruf über [`set_notify`]) und es kommt `None`. Ohne Textmodell, bei untauglichem
/// Text oder ohne Bildvektoren in der Library immer `None`.
pub fn lookup(text: &str) -> Option<Arc<Entry>> {
    if !available() || !applies(text) {
        return None;
    }
    let k = key(text);
    let mut st = state();
    let have = st.cache.get(&k).cloned();
    if let Some(e) = &have
        && e.made.elapsed() < MAX_AGE
    {
        return (!e.hits.is_empty()).then(|| e.clone());
    }
    if st.failed.as_ref().is_some_and(|(_, t)| t.elapsed() < RETRY) {
        return have.filter(|e| !e.hits.is_empty());
    }
    st.wanted = Some(k);
    if !st.worker {
        st.worker = true;
        if let Err(e) = std::thread::Builder::new().name("ki-textsuche".into()).spawn(worker) {
            log::warn!("Freitextsuche: Thread nicht startbar: {e}");
            st.worker = false;
        }
    }
    WAKE.notify_one();
    // Veraltete Liste gilt weiter, bis die neue fertig ist
    have.filter(|e| !e.hits.is_empty())
}

/// Nur nachsehen, nichts anstoßen (für die SQL-Funktion).
fn cached(text: &str) -> Option<Arc<Entry>> {
    state().cache.get(&key(text)).cloned()
}

/// Übersetzt den Suchtext sofort, falls nötig (wartet auf das Modell; für MCP und Tests).
/// Danach nimmt [`crate::album::Query::sql`] den Bildinhalt mit. `false`, wenn das nicht geht
/// (kein Textmodell, untauglicher Text, Fehler).
pub fn prepare_blocking(text: &str) -> bool {
    if !available() || !applies(text) {
        return false;
    }
    let k = key(text);
    if let Some(e) = cached(&k)
        && e.made.elapsed() < MAX_AGE
    {
        return !e.hits.is_empty();
    }
    match compute(&k) {
        Ok(e) => !store(k, e).hits.is_empty(),
        Err(e) => {
            log::warn!("Freitextsuche: {e:#}");
            false
        }
    }
}

/// Textvektor rechnen, alle Bildvektoren vergleichen und die Treffer sammeln (höchstens
/// [`SPAN`] hinter dem besten Foto).
fn compute(k: &str) -> Result<Entry> {
    let f = EMBEDDER.get().ok_or_else(|| anyhow!("kein Textmodell"))?;
    let vec = f(&prompt(k))?;
    let path = DB_PATH.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| anyhow!("keine Library angemeldet"))?;
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("Library {} öffnen", path.display()))?;
    conn.busy_timeout(Duration::from_secs(10))?;
    let mut st = conn.prepare("SELECT folder, stem, vec FROM ai_embedding")?;
    let mut rows = st.query([])?;
    // Kandidaten: alles, was die Grenze zum bisher Besten schafft (Liste bleibt klein)
    let mut best = f32::NEG_INFINITY;
    let mut cand: Vec<(f32, String, String)> = Vec::new();
    while let Some(r) = rows.next()? {
        let Some(s) = r.get_ref(2)?.as_blob_or_null()?.and_then(|b| similarity(b, &vec)) else { continue };
        if s >= best - SPAN {
            best = best.max(s);
            cand.push((s, r.get(0)?, r.get(1)?));
        }
    }
    let mut hits: HashMap<String, HashSet<String>> = HashMap::new();
    for (_, folder, stem) in cand.into_iter().filter(|c| c.0 >= best - SPAN) {
        hits.entry(folder).or_default().insert(stem);
    }
    Ok(Entry { hits, made: Instant::now() })
}

fn store(k: String, e: Entry) -> Arc<Entry> {
    let e = Arc::new(e);
    let mut st = state();
    if st.cache.len() >= CACHE_MAX {
        st.cache.clear();
    }
    st.cache.insert(k, e.clone());
    st.failed = None;
    e
}

/// Rechnet nacheinander die gewünschten Suchtexte (bei schnellem Tippen nur den letzten).
fn worker() {
    loop {
        let k = {
            let mut st = state();
            loop {
                if let Some(k) = st.wanted.take() {
                    if !st.cache.contains_key(&k) {
                        st.busy = true;
                        break k;
                    }
                    continue;
                }
                st = WAKE.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let ok = match compute(&k) {
            Ok(e) => {
                store(k, e);
                true
            }
            Err(e) => {
                log::warn!("Freitextsuche: {e:#}");
                state().failed = Some((format!("{e:#}"), Instant::now()));
                false
            }
        };
        let more = {
            let mut st = state();
            st.busy = false;
            st.wanted.is_some()
        };
        if ok
            && !more
            && let Some(n) = NOTIFY.get()
        {
            n();
        }
    }
}

/// Wird gerade ein Suchtext übersetzt (beim ersten Mal samt Laden des Modells)?
pub fn busy() -> bool {
    let st = state();
    st.busy || st.wanted.is_some()
}

/// Letzter Fehler des Textmodells, solange er nicht durch einen Erfolg überholt ist.
pub fn last_error() -> Option<String> {
    state().failed.as_ref().map(|(e, _)| e.clone())
}

/// Kosinus zwischen gespeichertem Bildvektor (f16-BLOB) und Textvektor.
pub fn similarity(blob: &[u8], text: &[f32]) -> Option<f32> {
    if blob.len() != 2 * text.len() {
        return None;
    }
    Some(blob.chunks_exact(2).zip(text).map(|(b, t)| crate::quality_ai::f16_to_f32(u16::from_le_bytes([b[0], b[1]])) * t).sum())
}

/// SQL-Funktion `ai_text_hit(folder, stem, text)` anmelden: 1, wenn der Bildinhalt der Aufnahme
/// zum Suchtext passt, sonst 0; NULL, solange der Suchtext nicht übersetzt ist. Merkt sich die Datei der Library
/// für die Suche nach dem besten Foto und legt die Vektortabelle an, damit Suchen auch auf einer
/// frischen Library gültiges SQL sind.
pub fn register(conn: &Connection) -> rusqlite::Result<()> {
    crate::quality_ai::ensure_table(conn)?;
    if let Some(p) = conn.path().filter(|p| !p.is_empty()) {
        let mut g = DB_PATH.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(PathBuf::from(p));
        }
    }
    conn.create_scalar_function("ai_text_hit", 3, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
        // Eintrag je Anweisung nur einmal suchen (Argument 2 ist für alle Zeilen gleich)
        let e = ctx.get_or_create_aux(2, |r| -> Result<Option<Arc<Entry>>, rusqlite::Error> { Ok(r.as_str().ok().and_then(cached)) })?;
        let Some(e) = e.as_ref() else { return Ok(None) };
        let (folder, stem) = (ctx.get_raw(0).as_str().unwrap_or_default(), ctx.get_raw(1).as_str().unwrap_or_default());
        Ok(Some(e.hits.get(folder).is_some_and(|s| s.contains(stem))))
    })
}

/// Nur für Tests: Treffer eines Suchtexts direkt in den Zwischenspeicher legen.
#[doc(hidden)]
pub fn insert_for_test(text: &str, hits: &[(&str, &str)]) {
    let mut m: HashMap<String, HashSet<String>> = HashMap::new();
    for (f, s) in hits {
        m.entry(f.to_string()).or_default().insert(s.to_string());
    }
    store(key(text), Entry { hits: m, made: Instant::now() });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_words_not_files() {
        assert!(applies("Hund am Strand"));
        assert!(applies("sunset"));
        assert!(applies("2 dogs"));
        assert!(!applies("DSCF0012"));
        assert!(!applies("ab"));
        assert!(!applies("2025\\12"));
        assert!(!applies("bild.jpg"));
        assert!(!applies("20251224"));
        assert!(applies("Dr. Otto"));
    }

    #[test]
    fn prompt_template() {
        assert_eq!(prompt("  Hund am   Strand "), "a photo of hund am strand");
        assert_eq!(prompt("A photo of a cat"), "a photo of a cat");
    }

    #[test]
    fn sql_function_finds_cached_hits() {
        let conn = Connection::open_in_memory().unwrap();
        register(&conn).unwrap();
        insert_for_test("Lotte im Schnee", &[("C:\\Fotos\\Urlaub", "A")]);
        let hit = |folder: &str, stem: &str, text: &str| -> Option<bool> {
            conn.query_row("SELECT ai_text_hit(?1, ?2, ?3)", rusqlite::params![folder, stem, text], |r| r.get(0)).unwrap()
        };
        assert_eq!(hit("C:\\Fotos\\Urlaub", "A", "lotte  im SCHNEE"), Some(true));
        assert_eq!(hit("C:\\Fotos\\Urlaub", "B", "Lotte im Schnee"), Some(false));
        // nicht übersetzter Text: NULL statt Fehler
        assert_eq!(hit("C:\\Fotos\\Urlaub", "A", "Otto"), None);
    }
}
