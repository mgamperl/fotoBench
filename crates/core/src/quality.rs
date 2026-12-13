//! Bildqualität aus mehreren Faktoren (klassisch gemessen, ohne KI) und Serien.
//!
//! **Messung** ([`measure`]): Das Bild wird gedreht und auf [`REF_SIDE`] Pixel an der langen
//! Kante gebracht (JPEGs werden dafür schon beim Dekodieren verkleinert). So sind Werte von
//! Kameras mit verschiedener Auflösung vergleichbar, und die Messung liegt deutlich über der
//! Auflösung der Vorschau.
//!
//! * **Schärfe** als *Kantenbreite*: Nach leichtem Entrauschen (Binomialfilter 3×3) wird je
//!   Richtung (waagrecht, senkrecht, zwei Diagonalen) verglichen, wie viel Kontrast zwischen
//!   Nachbarpixeln verloren geht, wenn man das Bild zusätzlich über 7 Pixel weichzeichnet
//!   (Verfahren nach Crété-Roffet). Eine harte Kante verliert viel, eine weiche wenig. Das
//!   Verhältnis hängt nicht vom Kontrast des Motivs ab und ergibt direkt die Breite einer Kante
//!   in Pixeln. Gezählt werden nur Stellen mit deutlichem Kontrast über die Fensterbreite
//!   (Rauschen und Flächen zählen nicht). Maß ist das Mittel aus waagrechter und senkrechter
//!   Breite. Gemessen wird an den **Gesichtern** (Vorrang), am **Fokuspunkt** – jeweils im
//!   schärfsten von 3×3 Teilfeldern, damit Hintergrund neben dem Motiv nicht mitzählt – und im
//!   schärfsten Feld eines 8×6-Rasters.
//! * **Verwacklung**: Kantenbreite je Richtung; ist eine Richtung deutlich breiter als die
//!   senkrecht dazu (0° gegen 90°, 45° gegen 135°), ist das Bild in diese Richtung verwischt.
//!   Gezählt werden je Richtung nur Kanten, die quer zu ihr liegen. Gemessen übers ganze Bild,
//!   denn Wackeln der Kamera betrifft alles. Stark gerichtete Muster (Wellen, Jalousien) können
//!   ähnlich aussehen; deshalb gilt erst ein deutlicher Unterschied (Faktor 1,9) als verwackelt.
//!   Dafür wird mit breiterem Fenster (15 Pixel) gemessen, damit lange Wischer nicht anstoßen.
//! * **Belichtung**: Anteil ausgefressener (fast weiß: alle Kanäle ≥ 240, einer ≥ 252) und
//!   abgesoffener (Helligkeit ≤ 4)
//!   Pixel, mittlere Helligkeit.
//! * **Rauschen**: Schätzung der Standardabweichung nach Immerkær (Laplace-Differenzkern) nur
//!   in ruhigen Bildteilen, in 8-Bit-Stufen.
//!
//! **Gesamtwert** ([`classic_score`], 0–100):
//! `Schärfe − Abzug Überbelichtung − Abzug Unterbelichtung − Abzug Rauschen − Abzug Verwacklung`
//! * Schärfe 0–100 aus der Kantenbreite der Hauptstelle (Gesicht, sonst Fokuspunkt, sonst
//!   schärfstes Feld): ≤ [`WIDTH_SHARP`] px = 100, ≥ [`WIDTH_BLURRY`] px = 0, linear dazwischen.
//!   Ist der Fokuspunkt ohne Struktur (z. B. Himmel), zählt das schärfste Feld.
//! * Überbelichtung: (Anteil − 1 %) × 200, höchstens 25; Unterbelichtung: (Anteil − 3 %) × 200,
//!   höchstens 20; Rauschen: (σ − 2,5) × 4, höchstens 15; Verwacklung: 10.
//!
//! Ein KI-Wert (andere Sitzung, eigene Tabelle) kann über [`combined_score`] einfließen.
//!
//! **Serien** ([`update_series`]): Aufnahmen im selben Ordner und von derselben Kamera, die
//! höchstens [`SERIES_GAP_S`] Sekunden auseinanderliegen und sich im Kleinbild ähneln, bilden
//! eine Serie. Gespeichert werden Serien-ID, Größe und der **Messrang**: Rang nach dem
//! Serienwert `series_key` = klassischer Gesamtwert abzüglich [`yaw_penalty`] für ein
//! abgewandtes Hauptgesicht (nur für die Rangfolge, nicht im Gesamtwert).
//!
//! **Rang in der Serie** ([`standings`], SQL in den Filterfeldern): wird beim *Lesen* aus
//! Messrang und Bewertung gebildet, denn Bewertungen ändern sich laufend (fotoLib, MCP,
//! Sidecar-Abgleich, Duplikate) und dürfen keine Neuberechnung der Serien anstoßen müssen.
//! Zuerst zählt die Wahl des Nutzers ([`choice_tier`]: Pick ✓ vor ohne, mehr Sterne vor
//! weniger, abgelehnt/„zu löschen“ ganz hinten), bei Gleichstand der Serienwert. Hebt sich
//! genau eine Aufnahme durch die Wahl ab, ist sie „von dir gewählt“. Sonst entscheidet die
//! Messung; liegen die besten dabei weniger als [`SERIES_TIE`] Punkte auseinander, gelten
//! sie als **gleichauf** (Kachel „≈“), alle zählen als „bestes der Serie“.
//!
//! **Speicherung**: Tabelle `quality` (eine Zeile je Aufnahme = Ordner + Name), angelegt mit
//! `CREATE TABLE IF NOT EXISTS`. Ungültig wird eine Zeile, wenn sich die gemessene Datei, die
//! Zahl der Gesichter oder [`VERSION`] ändert. Die Hintergrundberechnung
//! ([`spawn_background`]) läuft mit niedriger Priorität, pausiert während Sync/Backup und
//! stimmt sich über die Sperre `quality.lock` zwischen fotoSync und fotoLib ab.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use image::{DynamicImage, GrayImage, RgbImage};
use rusqlite::{Connection, OptionalExtension, params};

use crate::faces::FaceBox;
use crate::library::Library;
use crate::{tk, tr};

/// Stand der Messverfahren; ältere Zeilen werden im Hintergrund neu berechnet.
pub const VERSION: i64 = 1;
/// Lange Kante, auf der gemessen wird.
pub const REF_SIDE: u32 = 3000;
/// Kantenbreite (px bei [`REF_SIDE`]), ab der ein Bild als voll scharf gilt.
pub const WIDTH_SHARP: f32 = 3.3;
/// Kantenbreite, ab der ein Bild als ganz unscharf gilt.
pub const WIDTH_BLURRY: f32 = 6.5;
/// Größter Abstand zweier Aufnahmen einer Serie (Sekunden).
pub const SERIES_GAP_S: i64 = 2;
/// Größte mittlere Abweichung der Kleinbilder (0–255) innerhalb einer Serie.
pub const SERIES_MAX_DIFF: f32 = 24.0;
/// Um so viele Punkte schlechter als das beste der Serie (gewählt oder gemessen, siehe
/// [`standings`]) gilt als „deutlich schlechter“ – Aussortierhilfe.
pub const SERIES_WORSE: f32 = 20.0;
/// Liegen die besten einer Serie nach Messung weniger Punkte auseinander, gelten sie als
/// gleichauf. Ein Punkt entspricht 0,03 px Kantenbreite bei [`REF_SIDE`]; das liegt unter
/// dem, was Kompression, Bewegung im Motiv und leicht verschobene Messfelder zwischen zwei
/// Aufnahmen derselben Szene ausmachen. In der echten Library liegen bei der Hälfte der Serien
/// die beiden besten weniger als 3 Punkte auseinander, und bei Serien mit eigener Wahl trifft
/// die Messung dort nur etwa jede zweite – ein Rang wäre also Zufall.
pub const SERIES_TIE: f32 = 3.0;
/// Kopfdrehung (Grad), bis zu der ein Gesicht als zugewandt gilt (Schätzung schwankt um
/// etwa ±10°, leichte Drehung wirkt natürlich).
pub const YAW_FREE: f32 = 15.0;
/// Ab dieser Kopfdrehung voller Abzug (Halbprofil: ein Auge verdeckt, kein Blickkontakt).
pub const YAW_FULL: f32 = 35.0;
/// Größter Abzug in der Serien-Rangfolge für ein abgewandtes Hauptgesicht. Mehr als
/// [`SERIES_TIE`], damit bei gleicher Schärfe das zugewandte Foto vorn liegt, aber deutlich
/// weniger als ein echter Schärfeunterschied (8 Punkte ≈ 0,25 px Kantenbreite) – ein
/// unscharfes Gesicht von vorn soll ein scharfes im Profil nicht schlagen.
pub const YAW_PENALTY: f32 = 8.0;
/// Gesamtwert, unter dem ein Bild als mangelhaft gilt (Farbe, Begründung).
pub const SCORE_POOR: f32 = 40.0;
/// Gesamtwert, ab dem ein Bild als gut gilt.
pub const SCORE_GOOD: f32 = 65.0;
/// Kantenlänge des Messfelds am Fokuspunkt relativ zur langen Bildkante (auch fürs Anzeigen).
pub const FOCUS_REGION: f32 = 1.0 / 12.0;
/// Seitenlänge des Kleinbilds für den Serienvergleich.
const TINY: u32 = 24;

/// Wo die Hauptschärfe gemessen wurde.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SharpSource {
    /// Erkanntes Gesicht
    Face,
    /// Fokuspunkt der Kamera
    Focus,
    /// Schärfstes Feld im Bild
    #[default]
    Best,
}

impl SharpSource {
    fn as_str(self) -> &'static str {
        match self {
            SharpSource::Face => "face",
            SharpSource::Focus => "focus",
            SharpSource::Best => "best",
        }
    }
    fn from_str(s: &str) -> SharpSource {
        match s {
            "face" => SharpSource::Face,
            "focus" => SharpSource::Focus,
            _ => SharpSource::Best,
        }
    }
    /// Für Nutzer: „am Gesicht“, „am Fokuspunkt“, „im schärfsten Bereich“ (Oberflächensprache)
    pub fn label(self) -> &'static str {
        match self {
            SharpSource::Face => tr!("am Gesicht"),
            SharpSource::Focus => tr!("am Fokuspunkt"),
            SharpSource::Best => tr!("im schärfsten Bereich"),
        }
    }
}

/// Messwerte eines Fotos.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Measured {
    /// Hauptschärfe 0–100 (Gesicht, sonst Fokuspunkt, sonst schärfstes Feld)
    pub sharp: f32,
    pub sharp_src: SharpSource,
    /// Schärfe 0–100 am Fokuspunkt (`None` = kein Fokuspunkt oder dort keine Struktur)
    pub sharp_focus: Option<f32>,
    /// Schärfe 0–100 am schärfsten Gesicht (`None` = keine messbaren Gesichter)
    pub sharp_face: Option<f32>,
    /// Schärfe 0–100 im schärfsten Feld
    pub sharp_max: f32,
    /// Anteil ausgefressener Pixel 0–1
    pub clip_hi: f32,
    /// Anteil abgesoffener Pixel 0–1
    pub clip_lo: f32,
    /// Mittlere Helligkeit 0–1
    pub brightness: f32,
    /// Rauschen (Standardabweichung in 8-Bit-Stufen)
    pub noise: f32,
    /// Verwacklung 0–1 (0 = keine Richtung auffällig, 1 = stark in eine Richtung verwischt)
    pub shake: f32,
    /// Richtung der Verwacklung in Grad (0 = waagrecht, 90 = senkrecht)
    pub shake_dir: u16,
    /// Gesamtwert 0–100 ohne KI ([`classic_score`])
    pub score: f32,
}

/// Serie, zu der ein Foto gehört (gespeicherter Messrang, ohne Bewertungen).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Series {
    /// Kennung der Serie (gleich für alle Mitglieder)
    pub id: i64,
    /// Messrang nach Serienwert, 1 = bestes
    pub rank: u32,
    /// Zahl der Aufnahmen
    pub size: u32,
    /// Serienwert des besten Fotos der Serie nach Messung
    pub best: u8,
    /// Serienwert dieses Fotos: Gesamtwert ohne KI abzüglich [`yaw_penalty`]
    pub key: f32,
}

/// Wie das beste Foto einer Serie bestimmt ist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lead {
    /// Der Nutzer hat es durch Pick/Sterne/Ablehnen der anderen herausgehoben.
    Chosen,
    /// Die Messung hat es klar vorn gesehen.
    #[default]
    Measured,
    /// Mehrere liegen nach Messung gleichauf ([`SERIES_TIE`]); selbst wählen.
    Tie,
}

/// Stand eines Fotos in seiner Serie unter Berücksichtigung der Bewertungen ([`standings`]).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Standing {
    /// Rang, 1 = bestes (gleichauf beste haben alle Rang 1)
    pub rank: u32,
    pub size: u32,
    /// Wie das Beste der Serie bestimmt ist (gilt für alle Mitglieder gleich)
    pub lead: Lead,
    /// Zählt als bestes der Serie (bei Gleichstand alle gleichauf besten)
    pub best: bool,
    /// Deutlich ([`SERIES_WORSE`]) schlechter gemessen als das beste der Serie
    pub worse: bool,
    /// Zahl der gleichauf besten (1 ohne Gleichstand)
    pub ties: u32,
}

impl Standing {
    /// Kurzform für Kachel und Statuszeile: „≈“ (gleichauf bestes), sonst „2/5“.
    pub fn short(&self) -> String {
        if self.best && self.lead == Lead::Tie { "≈".into() } else { format!("{}/{}", self.rank, self.size) }
    }
    /// Satz für Begründung und Tooltip (Oberflächensprache).
    pub fn describe(&self) -> String {
        let n = self.size;
        let rank = self.rank;
        match (self.best, self.lead) {
            (true, Lead::Chosen) => tr!("von dir gewählt als bestes von {n} in der Serie", n),
            (true, Lead::Measured) => tr!("gemessen bestes von {n} in der Serie", n),
            (true, Lead::Tie) => match self.ties - 1 {
                1 => tr!("etwa gleich gut wie ein weiteres Foto der Serie ({n} Fotos) – selbst wählen", n),
                k => tr!("etwa gleich gut wie {k} weitere Fotos der Serie ({n} Fotos) – selbst wählen", k, n),
            },
            (false, _) if self.worse => tr!("deutlich schlechter als das beste der Serie ({rank}. von {n})", rank, n),
            (false, _) => tr!("{rank}. von {n} in der Serie", rank, n),
        }
    }
}

/// Stufe der eigenen Wahl für die Serien-Rangfolge (höher = weiter vorn): Pick ✓ vor ohne
/// Markierung, abgelehnt oder „zu löschen“ ganz hinten; innerhalb davon mehr Sterne zuerst.
/// Gleiche Formel in SQL: `tier_sql!`.
pub fn choice_tier(l: &crate::xmp::Labels) -> u8 {
    let class = if l.to_delete || l.pick == crate::xmp::Pick::Rejected {
        0
    } else if l.pick == crate::xmp::Pick::Accepted {
        2
    } else {
        1
    };
    class * 10 + l.rating.min(5)
}

/// SQL-Ausdruck für [`choice_tier`] über die `labels`-Zeile mit Alias `$l` (darf fehlen).
macro_rules! tier_sql {
    ($l:literal) => {
        concat!(
            "(CASE WHEN COALESCE(", $l, ".to_delete, 0) != 0 OR ", $l, ".pick = 1 THEN 0 WHEN ", $l, ".pick = 3 THEN 20 ELSE 10 END + MIN(COALESCE(", $l, ".rating, 0), 5))"
        )
    };
}

/// Ränge einer Serie aus (Wahl-Stufe [`choice_tier`], Serienwert) je Mitglied; Ergebnis in
/// derselben Reihenfolge. Ordnung: Stufe, dann Serienwert, dann Reihenfolge der Eingabe.
pub fn standings(members: &[(u8, f32)]) -> Vec<Standing> {
    let n = members.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| members[b].0.cmp(&members[a].0).then(members[b].1.total_cmp(&members[a].1)).then(a.cmp(&b)));
    let Some(&top) = order.first() else { return Vec::new() };
    let (tier, top_key) = members[top];
    let in_tier = order.iter().take_while(|&&i| members[i].0 == tier).count();
    // gleichauf beste: in der obersten Stufe nah am besten Serienwert
    let ties = order.iter().take(in_tier).take_while(|&&i| members[i].1 > top_key - SERIES_TIE).count();
    let lead = if in_tier == 1 && n > 1 {
        Lead::Chosen
    } else if ties > 1 {
        Lead::Tie
    } else {
        Lead::Measured
    };
    let mut out = vec![Standing::default(); n];
    for (pos, &i) in order.iter().enumerate() {
        let best = pos < ties;
        out[i] = Standing {
            rank: if best { 1 } else { pos as u32 + 1 },
            size: n as u32,
            lead,
            best,
            worse: !best && members[i].1 + SERIES_WORSE < top_key,
            ties: ties as u32,
        };
    }
    out
}

/// Gespeicherte Qualität einer Aufnahme (Zeile der Tabelle `quality`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Row {
    /// `None` = Format nicht messbar (z. B. RAW ohne eingebettetes JPEG)
    pub m: Option<Measured>,
    pub series: Option<Series>,
    /// KI-Wert 0–100, falls vorhanden
    pub ki: Option<f32>,
    /// Rang in der Serie mit Bewertungen ([`standings`]); vom Aufrufer gesetzt, weil die
    /// Bewertungen der anderen Mitglieder gebraucht werden. `None` = nur der Messrang.
    pub standing: Option<Standing>,
}

impl Row {
    /// Gesamtwert inkl. KI-Wert (falls vorhanden)
    pub fn score(&self) -> Option<f32> {
        self.m.map(|m| combined_score(m.score, self.ki))
    }
    /// Stand in der Serie: mit Bewertungen, falls gesetzt, sonst aus dem Messrang.
    pub fn series_standing(&self) -> Option<Standing> {
        let s = self.series?;
        Some(self.standing.unwrap_or_else(|| {
            let best = s.rank == 1;
            Standing { rank: s.rank, size: s.size, lead: Lead::Measured, best, worse: !best && s.key + SERIES_WORSE < s.best as f32, ties: 1 }
        }))
    }
    /// Deutlich schlechter als das beste Foto der Serie?
    pub fn worse_than_series(&self) -> bool {
        self.series_standing().is_some_and(|s| s.worse)
    }
    /// Begründung in einer Zeile, z. B. „Gesicht unscharf · 4 % ausgefressen · schärfstes von 5 in der Serie“
    /// (Oberflächensprache; auch im MCP `get_quality`).
    pub fn reasons(&self) -> String {
        let mut v = Vec::new();
        if let Some(m) = self.m {
            // 0 scharf, 1 leicht unscharf, 2 unscharf
            let level = if m.sharp >= SCORE_GOOD {
                0
            } else if m.sharp >= SCORE_POOR {
                1
            } else {
                2
            };
            v.push(
                match (m.sharp_src, level) {
                    (SharpSource::Face, 0) => tr!("Gesicht scharf"),
                    (SharpSource::Face, 1) => tr!("Gesicht leicht unscharf"),
                    (SharpSource::Face, _) => tr!("Gesicht unscharf"),
                    (SharpSource::Focus, 0) => tr!("Fokuspunkt scharf"),
                    (SharpSource::Focus, 1) => tr!("Fokuspunkt leicht unscharf"),
                    (SharpSource::Focus, _) => tr!("Fokuspunkt unscharf"),
                    (SharpSource::Best, 0) => tr!("Bild scharf"),
                    (SharpSource::Best, 1) => tr!("Bild leicht unscharf"),
                    (SharpSource::Best, _) => tr!("Bild unscharf"),
                }
                .to_string(),
            );
            if m.sharp_src != SharpSource::Best && m.sharp + 25.0 < m.sharp_max {
                v.push(tr!("Schärfe liegt woanders").into());
            }
            if m.shake >= SHAKE_FLAG {
                v.push(tr!("verwackelt").into());
            }
            if m.clip_hi >= 0.01 {
                v.push(tr!("{p} ausgefressen", p = percent(m.clip_hi)));
            }
            if m.clip_lo >= 0.03 {
                v.push(tr!("{p} abgesoffen", p = percent(m.clip_lo)));
            }
            if m.noise >= 3.5 {
                v.push(tr!("verrauscht").into());
            }
        }
        if let Some(s) = self.series_standing() {
            v.push(s.describe());
        }
        v.join(" · ")
    }
}

/// Anteil als „4 %“ bzw. „0,5 %“ (Dezimalzeichen der Oberflächensprache).
pub fn percent(x: f32) -> String {
    let p = x * 100.0;
    if p < 1.0 { format!("{} %", crate::i18n::decimal(p as f64, 1)) } else { format!("{p:.0} %") }
}

/// Ab dieser Verwacklung gilt ein Bild als verwackelt.
pub const SHAKE_FLAG: f32 = 0.6;

/// Schärfe 0–100 aus der Kantenbreite.
pub fn width_to_sharp(w: f32) -> f32 {
    (100.0 * (WIDTH_BLURRY - w) / (WIDTH_BLURRY - WIDTH_SHARP)).clamp(0.0, 100.0)
}

/// Gesamtwert ohne KI (Formel siehe Modul-Doku).
pub fn classic_score(m: &Measured) -> f32 {
    let p_hi = ((m.clip_hi - 0.01) * 200.0).clamp(0.0, 25.0);
    let p_lo = ((m.clip_lo - 0.03) * 200.0).clamp(0.0, 20.0);
    let p_noise = ((m.noise - 2.5) * 4.0).clamp(0.0, 15.0);
    let p_shake = if m.shake >= SHAKE_FLAG { 10.0 } else { 0.0 };
    (m.sharp - p_hi - p_lo - p_noise - p_shake).clamp(0.0, 100.0)
}

/// Abzug in der Serien-Rangfolge für die Kopfdrehung des Hauptgesichts (Betrag in Grad,
/// `None` = unbekannt, kein Abzug): bis [`YAW_FREE`] nichts, dann linear bis [`YAW_PENALTY`]
/// bei [`YAW_FULL`]. Nicht im Gesamtwert: ein Profil ist kein Qualitätsmangel des Bilds, nur
/// zwischen fast gleichen Aufnahmen meist die schwächere Wahl.
pub fn yaw_penalty(yaw: Option<f32>) -> f32 {
    match yaw {
        Some(y) if y.is_finite() => (YAW_PENALTY * (y.abs() - YAW_FREE) / (YAW_FULL - YAW_FREE)).clamp(0.0, YAW_PENALTY),
        _ => 0.0,
    }
}

/// Gesamtwert mit KI-Wert: 60 % klassisch, 40 % KI. Ohne KI-Wert der klassische.
pub fn combined_score(classic: f32, ki: Option<f32>) -> f32 {
    match ki {
        Some(k) => (0.6 * classic + 0.4 * k.clamp(0.0, 100.0)).clamp(0.0, 100.0),
        None => classic,
    }
}

// ---------------------------------------------------------------------------
// Messung
// ---------------------------------------------------------------------------

/// Graustufenbild als f32 (0–255).
struct Plane {
    w: usize,
    h: usize,
    d: Vec<f32>,
}

impl Plane {
    fn from_gray(img: &GrayImage) -> Plane {
        Plane { w: img.width() as usize, h: img.height() as usize, d: img.as_raw().iter().map(|&v| v as f32).collect() }
    }
    #[inline]
    fn at(&self, x: usize, y: usize) -> f32 {
        self.d[y * self.w + x]
    }
    /// Binomialfilter 3×3 (leichtes Entrauschen), Ränder wiederholt.
    fn binomial3(&self) -> Plane {
        let (w, h) = (self.w, self.h);
        let mut t = vec![0f32; w * h];
        for y in 0..h {
            let r = &self.d[y * w..(y + 1) * w];
            for x in 0..w {
                let l = r[x.saturating_sub(1)];
                let rr = r[(x + 1).min(w - 1)];
                t[y * w + x] = (l + 2.0 * r[x] + rr) * 0.25;
            }
        }
        let mut o = vec![0f32; w * h];
        for y in 0..h {
            let (u, dn) = (y.saturating_sub(1), (y + 1).min(h - 1));
            for x in 0..w {
                o[y * w + x] = (t[u * w + x] + 2.0 * t[y * w + x] + t[dn * w + x]) * 0.25;
            }
        }
        Plane { w, h, d: o }
    }
}

/// Rechteck in Pixeln (x0, y0, x1, y1), x1/y1 exklusiv.
type Rect = (usize, usize, usize, usize);

/// Richtungen (dx, dy, Grad); Reihenfolge = 0°, 90°, 45°, 135°.
const DIRS: [(isize, isize, u16); 4] = [(1, 0, 0), (0, 1, 90), (1, -1, 45), (1, 1, 135)];

/// Kantenbreite je Richtung in einem Bereich (`None` = zu wenig Struktur in dieser Richtung).
/// `g` ist bereits entrauscht; `t` = Mindestkontrast über das Fenster von `win` Pixeln
/// (7 für Schärfe; breiter für Verwacklung, damit lange Wischer nicht an der Fensterbreite anstoßen).
fn dir_widths(g: &Plane, r: Rect, t: f32, win: usize) -> [Option<f32>; 4] {
    let (lo, hi) = ((win / 2 + 1) as isize, (win / 2) as isize);
    let mut out = [None; 4];
    let (x0, y0, x1, y1) = r;
    let area = ((x1 - x0) * (y1 - y0)) as f32;
    for (k, &(dx, dy, _)) in DIRS.iter().enumerate() {
        let (mut sd, mut sv, mut n) = (0f64, 0f64, 0usize);
        // p − lo·d … p + hi·d müssen im Bild liegen
        let m = (lo as usize).max(2);
        let xs = x0.max(m)..x1.min(g.w.saturating_sub(m));
        let ys = y0.max(m)..y1.min(g.h.saturating_sub(m));
        for y in ys.clone() {
            for x in xs.clone() {
                // nur Kanten, die quer zu dieser Richtung liegen (Gradient in Richtung ±22,5°):
                // so misst jede Richtung nur „ihre“ Kanten, und Verwacklung zeigt sich als
                // breite Kanten in genau einer Richtung
                let gx = g.at(x + 2, y) - g.at(x - 2, y);
                let gy = g.at(x, y + 2) - g.at(x, y - 2);
                let (ax, ay) = (gx.abs(), gy.abs());
                let fits = match k {
                    0 => ay <= 0.414 * ax,
                    1 => ax <= 0.414 * ay,
                    2 => gx * gy < 0.0 && ax.min(ay) > 0.414 * ax.max(ay),
                    _ => gx * gy > 0.0 && ax.min(ay) > 0.414 * ax.max(ay),
                };
                if !fits {
                    continue;
                }
                let p = |s: isize| g.at((x as isize + s * dx) as usize, (y as isize + s * dy) as usize);
                let c = (p(hi) - p(-lo)).abs();
                if c < t {
                    continue;
                }
                let d = (p(0) - p(-1)).abs();
                // Kontrastverlust durch Weichzeichnen über `win` Pixel (Teleskopsumme: |b(p) − b(p−d)| = c/win)
                sd += d as f64;
                sv += (d - c / win as f32).max(0.0) as f64;
                n += 1;
            }
        }
        if n as f32 >= (area * 0.001).max(20.0) && sd > 0.0 {
            let ratio = (sv / sd) as f32;
            // Breite in Schritten der Richtung (Diagonalen nur untereinander vergleichbar)
            out[k] = Some(win as f32 * (1.0 - ratio));
        }
    }
    out
}

/// Kantenbreite eines Bereichs (Mittel aus waagrecht und senkrecht) und Verwacklung (0–1, Richtung).
/// Verwacklung vergleicht nur Richtungen gleicher Geometrie (0° mit 90°, 45° mit 135°).
fn region_width(g: &Plane, r: Rect, t: f32) -> Option<(f32, f32, u16)> {
    let w = dir_widths(g, r, t, 7);
    let avg = match (w[0], w[1]) {
        (Some(a), Some(b)) => (a + b) / 2.0,
        // nur eine Achse messbar (z. B. nur senkrechte Linien): Diagonalen hinzunehmen
        _ => {
            let v: Vec<f32> = w.iter().flatten().copied().collect();
            if v.len() < 2 {
                return None;
            }
            v.iter().sum::<f32>() / v.len() as f32
        }
    };
    Some((avg, 0.0, 0))
}

/// Verwacklung (0–1) und ihre Richtung in Grad über einen Bereich (breites Fenster).
fn shake_of(g: &Plane, r: Rect, t: f32) -> (f32, u16) {
    let w = dir_widths(g, r, t, 15);
    let (mut shake, mut dir) = (0.0, 0u16);
    for (i, j) in [(0, 1), (2, 3)] {
        if let (Some(a), Some(b)) = (w[i], w[j]) {
            let (wide, narrow, k) = if a >= b { (a, b, i) } else { (b, a, j) };
            // erst ab spürbarer Unschärfe in der breiten Richtung
            if wide > WIDTH_SHARP + 1.0 && narrow > 0.0 {
                let s = ((wide / narrow - 1.0) / 1.5).clamp(0.0, 1.0);
                if s > shake {
                    shake = s;
                    dir = DIRS[k].2;
                }
            }
        }
    }
    (shake, dir)
}

/// Schärfstes von 3×3 überlappenden Teilfeldern (halbe Kantenlänge) eines Bereichs: Am
/// Fokuspunkt oder im Gesicht zählt die schärfste Struktur, nicht der Hintergrund daneben.
fn region_best(g: &Plane, r: Rect, t: f32) -> Option<(f32, f32, u16)> {
    let (w, h) = (r.2 - r.0, r.3 - r.1);
    let (sw, sh) = (w / 2, h / 2);
    if sw < 24 || sh < 24 {
        return region_width(g, r, t);
    }
    let mut best: Option<(f32, f32, u16)> = None;
    for j in 0..3 {
        for i in 0..3 {
            let (x0, y0) = (r.0 + i * (w - sw) / 2, r.1 + j * (h - sh) / 2);
            if let Some(v) = region_width(g, (x0, y0, x0 + sw, y0 + sh), t)
                && best.is_none_or(|b| v.0 < b.0)
            {
                best = Some(v);
            }
        }
    }
    best
}

/// Rauschen nach Immerkær (σ in 8-Bit-Stufen), nur in ruhigen Bereichen.
fn noise_sigma(p: &Plane) -> f32 {
    let (w, h) = (p.w, p.h);
    if w < 8 || h < 8 {
        return 0.0;
    }
    let mut vals: Vec<(f32, f32)> = Vec::with_capacity((w / 2) * (h / 2));
    // jedes zweite Pixel genügt
    for y in (1..h - 1).step_by(2) {
        for x in (1..w - 1).step_by(2) {
            let a = |dx: isize, dy: isize| p.at((x as isize + dx) as usize, (y as isize + dy) as usize);
            let n = a(-1, -1) - 2.0 * a(0, -1) + a(1, -1) - 2.0 * a(-1, 0) + 4.0 * a(0, 0) - 2.0 * a(1, 0) + a(-1, 1) - 2.0 * a(0, 1) + a(1, 1);
            let gx = (a(1, -1) + 2.0 * a(1, 0) + a(1, 1)) - (a(-1, -1) + 2.0 * a(-1, 0) + a(-1, 1));
            let gy = (a(-1, 1) + 2.0 * a(0, 1) + a(1, 1)) - (a(-1, -1) + 2.0 * a(0, -1) + a(1, -1));
            // Ausgefressene/abgesoffene Stellen zeigen kein Rauschen
            let c = a(0, 0);
            if c <= 4.0 || c >= 251.0 {
                continue;
            }
            vals.push((gx.abs() + gy.abs(), n.abs()));
        }
    }
    if vals.len() < 100 {
        return 0.0;
    }
    // ruhigste 30 % nach Gradient
    vals.sort_by(|a, b| a.0.total_cmp(&b.0));
    let k = (vals.len() * 3 / 10).max(50);
    let s: f64 = vals[..k].iter().map(|v| v.1 as f64).sum();
    // E|n| = σ · 6 · √(2/π) für weißes Rauschen
    (s / k as f64 * (std::f64::consts::PI / 2.0).sqrt() / 6.0) as f32
}

/// Pixelrechteck um einen relativen Punkt (Seitenlänge `side`).
fn rect_around(w: usize, h: usize, cx: f32, cy: f32, side: usize) -> Rect {
    let side = side.min(w).min(h);
    let x0 = ((cx * w as f32) as isize - side as isize / 2).clamp(0, (w - side) as isize) as usize;
    let y0 = ((cy * h as f32) as isize - side as isize / 2).clamp(0, (h - side) as isize) as usize;
    (x0, y0, x0 + side, y0 + side)
}

/// Misst ein (gedrehtes) Bild. `focus` = relativer Fokuspunkt, `faces` = Gesichter (relativ).
/// Gibt die Messwerte und das Kleinbild für den Serienvergleich zurück.
pub fn measure(img: &DynamicImage, focus: Option<(f32, f32)>, faces: &[FaceBox]) -> (Measured, Vec<u8>) {
    let img = if img.width().max(img.height()) > REF_SIDE { img.resize(REF_SIDE, REF_SIDE, image::imageops::FilterType::Triangle) } else { img.clone() };
    let rgb = img.to_rgb8();
    let gray = DynamicImage::ImageRgb8(rgb.clone()).into_luma8();
    let mut m = Measured::default();
    exposure(&rgb, &mut m);
    let raw = Plane::from_gray(&gray);
    m.noise = noise_sigma(&raw);
    // Entrauschen: bei sichtbarem Rauschen kräftiger, sonst täuscht Rauschen Schärfe vor
    let mut g = raw.binomial3();
    for _ in 0..(m.noise / 2.0).floor().min(3.0) as usize {
        g = g.binomial3();
    }
    let (w, h) = (g.w, g.h);
    // Mindestkontrast über das Fenster: deutlich über dem Rauschen
    let t = (4.0 * m.noise).max(10.0);

    // schärfstes Feld (8×6)
    let (gx, gy) = if w >= h { (8, 6) } else { (6, 8) };
    let mut best: Option<(f32, f32, u16)> = None;
    for j in 0..gy {
        for i in 0..gx {
            let r = (i * w / gx, j * h / gy, (i + 1) * w / gx, (j + 1) * h / gy);
            if let Some(v) = region_width(&g, r, t)
                && best.is_none_or(|b| v.0 < b.0)
            {
                best = Some(v);
            }
        }
    }
    let side = ((w.max(h) as f32 * FOCUS_REGION) as usize).max(48);
    let at_focus = focus.and_then(|(fx, fy)| region_best(&g, rect_around(w, h, fx, fy, side), t));
    // Gesichter: schärfstes unter den großen (mind. halb so groß wie das größte)
    let boxes: Vec<(Rect, f32)> = faces
        .iter()
        .filter_map(|b| {
            let (x0, y0) = ((b.x.max(0.0) * w as f32) as usize, (b.y.max(0.0) * h as f32) as usize);
            let (x1, y1) = (((b.x + b.w).min(1.0) * w as f32) as usize, ((b.y + b.h).min(1.0) * h as f32) as usize);
            (x1 > x0 + 24 && y1 > y0 + 24).then(|| ((x0, y0, x1, y1), ((x1 - x0) * (y1 - y0)) as f32))
        })
        .collect();
    let biggest = boxes.iter().map(|b| b.1).fold(0.0, f32::max);
    let at_face = boxes
        .iter()
        .filter(|b| b.1 >= biggest * 0.5)
        .filter_map(|b| region_best(&g, b.0, (t * 0.6).max(8.0)))
        .min_by(|a, b| a.0.total_cmp(&b.0));

    m.sharp_max = best.map(|b| width_to_sharp(b.0)).unwrap_or(0.0);
    m.sharp_focus = at_focus.map(|v| width_to_sharp(v.0));
    m.sharp_face = at_face.map(|v| width_to_sharp(v.0));
    let main = if let Some(f) = at_face {
        m.sharp_src = SharpSource::Face;
        Some(f)
    } else if let Some(f) = at_focus {
        m.sharp_src = SharpSource::Focus;
        Some(f)
    } else {
        m.sharp_src = SharpSource::Best;
        best
    };
    if let Some((wd, _, _)) = main {
        m.sharp = width_to_sharp(wd);
    }
    // Verwacklung der Kamera betrifft das ganze Bild: über alles messen (im schärfsten Feld
    // liegen oft gerade die Kanten, die in Wackelrichtung verlaufen und scharf bleiben)
    (m.shake, m.shake_dir) = shake_of(&g, (0, 0, w, h), t);
    m.score = classic_score(&m);
    (m, tiny(&gray))
}

fn exposure(rgb: &RgbImage, m: &mut Measured) {
    let (mut hi, mut lo, mut sum, mut n) = (0u64, 0u64, 0u64, 0u64);
    // jedes zweite Pixel in jeder Richtung genügt
    for y in (0..rgb.height()).step_by(2) {
        for x in (0..rgb.width()).step_by(2) {
            let p = rgb.get_pixel(x, y).0;
            let l = (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
            // ausgefressen = fast weiß; ein einzelner voller Kanal ist oft nur kräftige Farbe (Himmel, Blüten)
            if p.iter().all(|&c| c >= 240) && p.iter().any(|&c| c >= 252) {
                hi += 1;
            }
            if l <= 4 {
                lo += 1;
            }
            sum += l as u64;
            n += 1;
        }
    }
    let n = n.max(1) as f32;
    m.clip_hi = hi as f32 / n;
    m.clip_lo = lo as f32 / n;
    m.brightness = sum as f32 / n / 255.0;
}

fn tiny(gray: &GrayImage) -> Vec<u8> {
    image::imageops::resize(gray, TINY, TINY, image::imageops::FilterType::Triangle).into_raw()
}

/// Mittlere Abweichung zweier Kleinbilder nach Angleichen der Helligkeit (0–255).
pub fn tiny_distance(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return f32::MAX;
    }
    let mean = |t: &[u8]| t.iter().map(|&x| x as f32).sum::<f32>() / t.len() as f32;
    let (ma, mb) = (mean(a), mean(b));
    a.iter().zip(b).map(|(&x, &y)| ((x as f32 - ma) - (y as f32 - mb)).abs()).sum::<f32>() / a.len() as f32
}

// ---------------------------------------------------------------------------
// Datei lesen
// ---------------------------------------------------------------------------

/// Fokuspunkt (relativ) und „manuell fokussiert“ aus dem JPEG.
pub fn focus_of(jpeg: &[u8]) -> (Option<(f32, f32)>, bool) {
    let head = &jpeg[..jpeg.len().min(512 * 1024)];
    match crate::focus::from_jpeg(head) {
        Some(f) => (Some(f.relative()), f.is_manual()),
        None => (None, false),
    }
}

/// Lädt ein Foto gedreht und für die Messung verkleinert. `None` = Format nicht messbar.
/// Zusätzlich Fokuspunkt und „manuell“.
pub fn load_for_measure(path: &Path) -> Result<Option<(DynamicImage, Option<(f32, f32)>, bool)>> {
    if let Some(bytes) = crate::preview::source_jpeg(path)? {
        let (focus, manual) = focus_of(&bytes);
        let img = decode_jpeg_scaled(&bytes).or_else(|_| crate::preview::decode_jpeg(&bytes))?;
        return Ok(Some((img, focus, manual)));
    }
    if crate::preview::is_png(path) {
        return Ok(Some((crate::preview::decode_png(path)?, None, false)));
    }
    Ok(None)
}

/// JPEG schon beim Dekodieren verkleinern (mindestens [`REF_SIDE`] an der langen Kante), dann drehen.
fn decode_jpeg_scaled(bytes: &[u8]) -> Result<DynamicImage> {
    let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    dec.read_info().context("JPEG-Kopf lesen")?;
    let info = dec.info().context("JPEG ohne Kopf")?;
    let (w, h) = (info.width, info.height);
    let (rw, rh) = if w >= h { (REF_SIDE.min(w as u32) as u16, (REF_SIDE as u64 * h as u64 / w.max(1) as u64) as u16) } else { ((REF_SIDE as u64 * w as u64 / h.max(1) as u64) as u16, REF_SIDE.min(h as u32) as u16) };
    dec.scale(rw.max(1), rh.max(1)).context("JPEG skalieren")?;
    let data = dec.decode().context("JPEG dekodieren")?;
    let info = dec.info().context("JPEG ohne Kopf")?;
    let (w, h) = (info.width as u32, info.height as u32);
    let img = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, data).context("JPEG-Größe passt nicht")?),
        jpeg_decoder::PixelFormat::L8 => DynamicImage::ImageLuma8(GrayImage::from_raw(w, h, data).context("JPEG-Größe passt nicht")?),
        _ => anyhow::bail!("JPEG-Farbformat nicht unterstützt"),
    };
    let mut img = img;
    if let Some(o) = dec.exif_data().and_then(crate::similar::exif_orientation) {
        img.apply_orientation(o);
    }
    Ok(img)
}

// ---------------------------------------------------------------------------
// Datenbank
// ---------------------------------------------------------------------------

/// Legt die Tabelle an (falls nötig).
pub fn ensure_table(conn: &Connection) -> rusqlite::Result<()> {
    crate::quality_redo::ensure_table(conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS quality (
            folder      TEXT NOT NULL COLLATE NOCASE,
            stem        TEXT NOT NULL COLLATE NOCASE,
            path        TEXT NOT NULL COLLATE NOCASE,   -- gemessene Datei
            mtime       INTEGER NOT NULL,               -- ihre Änderungszeit beim Messen
            version     INTEGER NOT NULL,
            faces       INTEGER NOT NULL DEFAULT 0,     -- Zahl der Gesichter beim Messen
            ok          INTEGER NOT NULL DEFAULT 1,     -- 0 = Format nicht messbar
            sharp       REAL, sharp_src TEXT, sharp_focus REAL, sharp_face REAL, sharp_max REAL,
            clip_hi     REAL, clip_lo REAL, brightness REAL, noise REAL,
            shake       REAL, shake_dir INTEGER,
            score       REAL,                           -- Gesamtwert ohne KI
            taken       TEXT,
            camera      TEXT NOT NULL DEFAULT '',
            tiny        BLOB,                           -- Kleinbild für den Serienvergleich
            series      INTEGER,                        -- Serien-ID (NULL = keine Serie)
            series_rank INTEGER,
            series_size INTEGER,
            series_best REAL,                           -- bester Serienwert (Messung)
            series_key  REAL,                           -- Serienwert: score − Abzug Kopfdrehung
            PRIMARY KEY (folder, stem)
        );
        CREATE INDEX IF NOT EXISTS quality_series ON quality(series);",
    )?;
    // ältere Tabellen: Serienwert nachrüsten (bis zum nächsten update_series gilt score)
    if !has_column(conn, "quality", "series_key")?
        && let Err(e) = conn.execute_batch("ALTER TABLE quality ADD COLUMN series_key REAL")
        && !has_column(conn, "quality", "series_key")?
    {
        // nur ein echter Fehler zählt; ein anderer Prozess kann die Spalte gerade angelegt haben
        return Err(e);
    }
    Ok(())
}

fn has_column(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    conn.query_row("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2", params![table, col], |_| Ok(())).optional().map(|r| r.is_some())
}

/// Tabellen der Qualitätsfelder: Messung der Aufnahme, dazu der KI-Wert (falls vorhanden).
const FROM: &str = "files x JOIN quality q ON q.folder = x.folder AND q.stem = x.stem AND q.ok = 1";
const FROM_AI: &str = "files x JOIN quality q ON q.folder = x.folder AND q.stem = x.stem AND q.ok = 1 LEFT JOIN quality_ai qk ON x.folder = qk.folder AND x.stem = qk.stem";

/// Wie [`FROM`], dazu die Bewertung der Aufnahme (Alias `ql`) für den Rang in der Serie.
const FROM_SERIES: &str = "files x JOIN quality q ON q.folder = x.folder AND q.stem = x.stem AND q.ok = 1 LEFT JOIN labels ql ON ql.folder = x.folder AND ql.stem = x.stem";

// SQL-Bausteine für den Rang in der Serie beim Lesen – dieselbe Ordnung wie `standings`.
/// Serienwert der Zeile `$q` (ältere Zeilen ohne Serienwert: Gesamtwert).
macro_rules! key_sql {
    ($q:literal) => {
        concat!("COALESCE(", $q, ".series_key, ", $q, ".score)")
    };
}
/// Alle Mitglieder der Serie von `q` (Alias `so`, Bewertung `sl`), nur Dateien in der Library.
macro_rules! members_sql {
    () => {
        "FROM quality so LEFT JOIN labels sl ON sl.folder = so.folder AND sl.stem = so.stem \
         WHERE so.series = q.series AND so.ok = 1 AND EXISTS (SELECT 1 FROM files sg WHERE sg.path = so.path)"
    };
}
/// Die anderen Mitglieder der Serie von `q`.
macro_rules! others_sql {
    () => {
        concat!(members_sql!(), " AND NOT (so.folder = q.folder AND so.stem = q.stem)")
    };
}
/// `q` zählt als bestes: kein anderes Mitglied mit höherer Wahl-Stufe oder in gleicher Stufe
/// mindestens [`SERIES_TIE`] Punkte besser (Zahl muss der Konstante entsprechen, Test
/// `sql_matches_standings`).
macro_rules! best_sql {
    () => {
        concat!(
            "NOT EXISTS (SELECT 1 ", others_sql!(), " AND (", tier_sql!("sl"), " > ", tier_sql!("ql"), " OR (", tier_sql!("sl"), " = ", tier_sql!("ql"),
            " AND ", key_sql!("so"), " >= ", key_sql!("q"), " + 3.0)))"
        )
    };
}

const SCORE_FMT: crate::filter::Kind = crate::filter::Kind::Range { format: crate::filter::Format::Number { decimals: 0, unit: "" }, log: false, bounds: Some((0.0, 100.0)) };
const PERCENT_FMT: crate::filter::Kind = crate::filter::Kind::Range { format: crate::filter::Format::Percent, log: false, bounds: Some((0.0, 1.0)) };

/// Filterfelder (Gruppe „Bildqualität“). Schlüssel nie umbenennen (gespeicherte Alben).
pub static FILTERS: crate::filter::Source = crate::filter::Source {
    ensure: ensure_table,
    fields: &[
        crate::filter::Field {
            key: "quality",
            label: tk!("Qualität (gesamt)"),
            group: crate::filter::GROUP_QUALITY,
            help: tk!("Gesamtwert 0–100 aus Schärfe, Belichtung, Rauschen und Verwacklung (mit KI-Wert, falls berechnet)"),
            kind: SCORE_FMT,
            from: FROM_AI,
            // wie combined_score: 60 % klassisch, 40 % KI
            value: "CASE WHEN qk.score IS NULL THEN q.score ELSE 0.6 * q.score + 0.4 * qk.score END",
        },
        crate::filter::Field {
            key: "sharpness",
            label: tk!("Schärfe"),
            group: crate::filter::GROUP_SHARPNESS,
            help: tk!("Schärfe 0–100 an der Hauptstelle: Gesicht, sonst Fokuspunkt, sonst schärfster Bereich"),
            kind: SCORE_FMT,
            from: FROM,
            value: "q.sharp",
        },
        crate::filter::Field {
            key: "sharp_face",
            label: tk!("Schärfe am Gesicht"),
            group: crate::filter::GROUP_SHARPNESS,
            help: tk!("Schärfe 0–100 des schärfsten großen Gesichts (nur Fotos mit erkannten Gesichtern)"),
            kind: SCORE_FMT,
            from: FROM,
            value: "q.sharp_face",
        },
        crate::filter::Field {
            key: "sharp_focus",
            label: tk!("Schärfe am Fokuspunkt"),
            group: crate::filter::GROUP_SHARPNESS,
            help: tk!("Schärfe 0–100 am Fokuspunkt der Kamera (nur Fuji-Fotos mit Fokuspunkt)"),
            kind: SCORE_FMT,
            from: FROM,
            value: "q.sharp_focus",
        },
        crate::filter::Field {
            key: "clip_high",
            label: tk!("Ausgefressen"),
            group: crate::filter::GROUP_EXPOSURE,
            help: tk!("Anteil fast weißer Pixel (überbelichtet, ohne Zeichnung)"),
            kind: PERCENT_FMT,
            from: FROM,
            value: "q.clip_hi",
        },
        crate::filter::Field {
            key: "clip_low",
            label: tk!("Abgesoffen"),
            group: crate::filter::GROUP_EXPOSURE,
            help: tk!("Anteil fast schwarzer Pixel (unterbelichtet, ohne Zeichnung)"),
            kind: PERCENT_FMT,
            from: FROM,
            value: "q.clip_lo",
        },
        crate::filter::Field {
            key: "brightness",
            label: tk!("Helligkeit"),
            group: crate::filter::GROUP_EXPOSURE,
            help: tk!("Mittlere Helligkeit des Bilds (0 % schwarz, 100 % weiß)"),
            kind: PERCENT_FMT,
            from: FROM,
            value: "q.brightness",
        },
        crate::filter::Field {
            key: "noise",
            label: tk!("Rauschen"),
            group: crate::filter::GROUP_EXPOSURE,
            help: tk!("Geschätztes Bildrauschen in Helligkeitsstufen (unter 1 sauber, ab etwa 3,5 sichtbar verrauscht)"),
            kind: crate::filter::Kind::Range { format: crate::filter::Format::Number { decimals: 1, unit: "" }, log: false, bounds: Some((0.0, 10.0)) },
            from: FROM,
            value: "q.noise",
        },
        crate::filter::Field {
            key: "shaken",
            label: tk!("Verwackelt"),
            group: crate::filter::GROUP_SHARPNESS,
            help: tk!("Kanten in einer Richtung deutlich breiter als quer dazu (Kamera bewegt)"),
            kind: crate::filter::Kind::Bool { yes: tk!("verwackelt"), no: tk!("nicht verwackelt") },
            from: FROM,
            value: "(q.shake >= 0.6)",
        },
        crate::filter::Field {
            key: "series_best",
            label: tk!("Bestes der Serie"),
            group: crate::filter::GROUP_SERIES,
            help: tk!("Bestes Foto jeder Serie (gleiche Szene kurz hintereinander): deine Wahl (Pick ✓, mehr Sterne) zuerst, \
                   sonst die Messung; liegen die besten nach Messung gleichauf (≈), zählen alle. Fotos ohne Serie \
                   zählen als bestes, sie sind die einzige Aufnahme ihrer Szene. Nur Serien: zusätzlich „Teil einer Serie“ setzen"),
            kind: crate::filter::Kind::Bool { yes: tk!("bestes der Serie oder einzeln"), no: tk!("nicht das beste") },
            from: FROM_SERIES,
            // Einzelbild = bestes seiner (Ein-Bild-)Serie, damit „nur die besten“ nichts verschluckt;
            // gleichauf beste zählen alle, damit keiner der Kandidaten zum Selbstwählen fehlt
            value: concat!("CASE WHEN q.series IS NULL THEN 1 ELSE ", best_sql!(), " END"),
        },
        crate::filter::Field {
            key: "in_series",
            label: tk!("Teil einer Serie"),
            group: crate::filter::GROUP_SERIES,
            help: tk!("Foto gehört zu einer Serie (gleiche Szene, gleiche Kamera, höchstens 2 s Abstand) bzw. steht allein"),
            kind: crate::filter::Kind::Bool { yes: tk!("in einer Serie"), no: tk!("einzeln") },
            from: FROM,
            value: "(q.series IS NOT NULL)",
        },
        crate::filter::Field {
            key: "series_worse",
            label: tk!("Schlechter als die Serie"),
            group: crate::filter::GROUP_SERIES,
            help: tk!("Nur Fotos aus Serien: gemessen deutlich (20 Punkte) schlechter als das beste Foto derselben Serie – \
                   das von dir gewählte, sonst das gemessen beste. Hilft beim Aussortieren"),
            kind: crate::filter::Kind::Bool { yes: tk!("deutlich schlechter"), no: tk!("nicht deutlich schlechter") },
            from: FROM_SERIES,
            value: concat!(
                "CASE WHEN q.series IS NULL THEN NULL ELSE (NOT ",
                best_sql!(),
                ") AND ",
                key_sql!("q"),
                " + 20 < (SELECT ",
                key_sql!("so"),
                " ",
                members_sql!(),
                " ORDER BY ",
                tier_sql!("sl"),
                " DESC, ",
                key_sql!("so"),
                " DESC LIMIT 1) END"
            ),
        },
        crate::filter::Field {
            key: "series_rank",
            label: tk!("Rang in der Serie"),
            group: crate::filter::GROUP_SERIES,
            help: tk!("Platz innerhalb der Serie (1 = bestes): zuerst deine Wahl (Pick ✓, Sterne; abgelehnt und „zu löschen“ \
                   ganz hinten), dann die Messung; gleichauf beste haben alle Platz 1. Nur Fotos aus Serien"),
            kind: crate::filter::Kind::Range { format: crate::filter::Format::Number { decimals: 0, unit: "" }, log: false, bounds: None },
            from: FROM_SERIES,
            value: concat!(
                "CASE WHEN q.series IS NULL THEN NULL WHEN ",
                best_sql!(),
                " THEN 1 ELSE 1 + (SELECT COUNT(*) ",
                others_sql!(),
                " AND (",
                tier_sql!("sl"),
                " > ",
                tier_sql!("ql"),
                " OR (",
                tier_sql!("sl"),
                " = ",
                tier_sql!("ql"),
                " AND (",
                key_sql!("so"),
                " > ",
                key_sql!("q"),
                " OR (",
                key_sql!("so"),
                " = ",
                key_sql!("q"),
                " AND so.stem < q.stem))))) END"
            ),
        },
        crate::filter::Field {
            key: "series_size",
            label: tk!("Fotos in der Serie"),
            group: crate::filter::GROUP_SERIES,
            help: tk!("Zahl der Aufnahmen der Serie (Fotos ohne Serie haben keinen Wert)"),
            kind: crate::filter::Kind::Range { format: crate::filter::Format::Number { decimals: 0, unit: "" }, log: false, bounds: None },
            from: FROM,
            value: "q.series_size",
        },
    ],
};

/// Gesichter einer Aufnahme aus der Library (alle Zustände außer ignoriert).
pub fn faces_of(conn: &Connection, folder: &str, stem: &str) -> Result<Vec<FaceBox>> {
    let mut st = conn.prepare_cached("SELECT x, y, w, h FROM faces WHERE folder = ?1 AND stem = ?2 AND state != 'ignored'")?;
    let v = st
        .query_map(params![folder, stem], |r| Ok(FaceBox { x: r.get::<_, f64>(0)? as f32, y: r.get::<_, f64>(1)? as f32, w: r.get::<_, f64>(2)? as f32, h: r.get::<_, f64>(3)? as f32 }))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

fn mtime_of(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Ergebnis von [`analyze`]: Messwerte, Fokuspunkt, „manuell“.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Analyzed {
    pub m: Option<Measured>,
    pub focus: Option<(f32, f32)>,
    pub manual: bool,
}

/// Misst eine Aufnahme (Datei `path` der Gruppe `folder`/`stem`) und speichert das Ergebnis.
pub fn analyze(conn: &Connection, folder: &str, stem: &str, path: &Path) -> Result<Analyzed> {
    ensure_table(conn)?;
    let faces = faces_of(conn, folder, stem)?;
    let mtime = mtime_of(path);
    let loaded = load_for_measure(path)?;
    let (taken, camera): (Option<String>, String) = conn
        .query_row("SELECT taken, camera FROM files WHERE path = ?1", [path.to_string_lossy()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((None, String::new()));
    let Some((img, focus, manual)) = loaded else {
        conn.execute(
            "INSERT OR REPLACE INTO quality (folder, stem, path, mtime, version, faces, ok, taken, camera) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8)",
            params![folder, stem, path.to_string_lossy(), mtime, VERSION, faces.len() as i64, taken, camera],
        )?;
        crate::quality_redo::clear(conn, folder, stem, crate::quality_redo::Part::Classic)?;
        return Ok(Analyzed::default());
    };
    let (m, tiny) = measure(&img, focus, &faces);
    store(conn, folder, stem, path, mtime, faces.len(), &m, taken.as_deref(), &camera, &tiny)?;
    crate::quality_redo::clear(conn, folder, stem, crate::quality_redo::Part::Classic)?;
    Ok(Analyzed { m: Some(m), focus, manual })
}

#[allow(clippy::too_many_arguments)]
fn store(conn: &Connection, folder: &str, stem: &str, path: &Path, mtime: i64, faces: usize, m: &Measured, taken: Option<&str>, camera: &str, tiny: &[u8]) -> Result<()> {
    // Serien-Daten der alten Zeile behalten, bis update_series neu rechnet
    conn.execute(
        "INSERT INTO quality (folder, stem, path, mtime, version, faces, ok, sharp, sharp_src, sharp_focus, sharp_face, sharp_max,
                              clip_hi, clip_lo, brightness, noise, shake, shake_dir, score, taken, camera, tiny)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
         ON CONFLICT(folder, stem) DO UPDATE SET path = excluded.path, mtime = excluded.mtime, version = excluded.version,
            faces = excluded.faces, ok = 1, sharp = excluded.sharp, sharp_src = excluded.sharp_src, sharp_focus = excluded.sharp_focus,
            sharp_face = excluded.sharp_face, sharp_max = excluded.sharp_max, clip_hi = excluded.clip_hi, clip_lo = excluded.clip_lo,
            brightness = excluded.brightness, noise = excluded.noise, shake = excluded.shake, shake_dir = excluded.shake_dir,
            score = excluded.score, taken = excluded.taken, camera = excluded.camera, tiny = excluded.tiny",
        params![
            folder,
            stem,
            path.to_string_lossy(),
            mtime,
            VERSION,
            faces as i64,
            m.sharp,
            m.sharp_src.as_str(),
            m.sharp_focus,
            m.sharp_face,
            m.sharp_max,
            m.clip_hi,
            m.clip_lo,
            m.brightness,
            m.noise,
            m.shake,
            m.shake_dir,
            m.score,
            taken,
            camera,
            tiny
        ],
    )?;
    Ok(())
}

/// Spalten für [`row_from`] (Reihenfolge fest).
pub const ROW_COLS: &str = "q.ok, q.sharp, q.sharp_src, q.sharp_focus, q.sharp_face, q.sharp_max, q.clip_hi, q.clip_lo, q.brightness, q.noise, q.shake, q.shake_dir, q.score, q.series, q.series_rank, q.series_size, q.series_best, q.series_key";

/// Liest eine Zeile aus [`ROW_COLS`] ab Spalte `o`.
pub fn row_from(r: &rusqlite::Row, o: usize) -> rusqlite::Result<Row> {
    let f = |i: usize| -> rusqlite::Result<Option<f32>> { Ok(r.get::<_, Option<f64>>(o + i)?.map(|v| v as f32)) };
    let m = if r.get::<_, i64>(o)? != 0 {
        Some(Measured {
            sharp: f(1)?.unwrap_or(0.0),
            sharp_src: SharpSource::from_str(&r.get::<_, Option<String>>(o + 2)?.unwrap_or_default()),
            sharp_focus: f(3)?,
            sharp_face: f(4)?,
            sharp_max: f(5)?.unwrap_or(0.0),
            clip_hi: f(6)?.unwrap_or(0.0),
            clip_lo: f(7)?.unwrap_or(0.0),
            brightness: f(8)?.unwrap_or(0.0),
            noise: f(9)?.unwrap_or(0.0),
            shake: f(10)?.unwrap_or(0.0),
            shake_dir: r.get::<_, Option<i64>>(o + 11)?.unwrap_or(0) as u16,
            score: f(12)?.unwrap_or(0.0),
        })
    } else {
        None
    };
    let series = match (r.get::<_, Option<i64>>(o + 13)?, r.get::<_, Option<i64>>(o + 14)?, r.get::<_, Option<i64>>(o + 15)?) {
        (Some(id), Some(rank), Some(size)) if size > 1 => Some(Series {
            id,
            rank: rank as u32,
            size: size as u32,
            best: f(16)?.unwrap_or(0.0).round().clamp(0.0, 100.0) as u8,
            // ältere Zeilen ohne Serienwert: Gesamtwert ohne KI
            key: f(17)?.or(f(12)?).unwrap_or(0.0),
        }),
        _ => None,
    };
    Ok(Row { m, series, ki: None, standing: None })
}

/// Bedingung „Zeile ist aktuell“ für die Aufnahme `f` (Datei unverändert, gleiche Version und
/// Gesichterzahl, nicht zur Neuberechnung vorgemerkt – [`crate::quality_redo`]).
pub(crate) fn current_sql(f: &str) -> String {
    format!(
        "q.version = {VERSION} AND q.mtime = (SELECT g.mtime FROM files g WHERE g.path = q.path)
         AND q.faces = (SELECT COUNT(*) FROM faces x WHERE x.folder = {f}.folder AND x.stem = {f}.stem AND x.state != 'ignored')
         AND NOT {}",
        crate::quality_redo::queued_sql(f, crate::quality_redo::Part::Classic)
    )
}

/// Aktuelle Qualität einer Aufnahme (`None` = noch nicht oder veraltet gemessen).
pub fn get(conn: &Connection, folder: &str, stem: &str) -> Result<Option<Row>> {
    ensure_table(conn)?;
    let sql = format!(
        "SELECT {ROW_COLS} FROM quality q JOIN (SELECT ?1 AS folder, ?2 AS stem) k ON q.folder = k.folder AND q.stem = k.stem WHERE {}",
        current_sql("k")
    );
    let mut row = conn.query_row(&sql, params![folder, stem], |r| row_from(r, 0)).optional()?;
    if let Some(r) = &mut row {
        r.ki = ki_value(conn, folder, stem)?;
    }
    Ok(row)
}

/// Alle gespeicherten Werte (auch veraltete – zum Anzeigen gut genug, bis neu gemessen ist),
/// Schlüssel = (Ordner, Name) in Kleinbuchstaben. Für große Ansichten in einer Abfrage.
pub fn load_all(conn: &Connection) -> Result<HashMap<(String, String), Row>> {
    ensure_table(conn)?;
    let mut out = HashMap::new();
    let mut st = conn.prepare(&format!("SELECT q.folder, q.stem, {ROW_COLS} FROM quality q"))?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let key = (r.get_ref(0)?.as_str()?.to_lowercase(), r.get_ref(1)?.as_str()?.to_lowercase());
        out.insert(key, row_from(r, 2)?);
    }
    for (k, v) in ki_values(conn)? {
        if let Some(r) = out.get_mut(&k) {
            r.ki = Some(v);
        }
    }
    Ok(out)
}

/// Gespeicherte Werte einer Aufnahme (auch veraltete).
pub fn load_one(conn: &Connection, folder: &str, stem: &str) -> Result<Option<Row>> {
    ensure_table(conn)?;
    let mut row = conn
        .query_row(&format!("SELECT {ROW_COLS} FROM quality q WHERE q.folder = ?1 AND q.stem = ?2"), params![folder, stem], |r| row_from(r, 0))
        .optional()?;
    if let Some(r) = &mut row {
        r.ki = ki_value(conn, folder, stem)?;
    }
    Ok(row)
}

/// Gespeicherte Werte aller Aufnahmen eines Ordners: (Name, Zeile) – z. B. nach
/// [`update_series`], damit eine Ansicht die neuen Serienränge übernehmen kann.
pub fn load_folder(conn: &Connection, folder: &str) -> Result<Vec<(String, Row)>> {
    ensure_table(conn)?;
    let mut st = conn.prepare_cached(&format!("SELECT q.stem, {ROW_COLS} FROM quality q WHERE q.folder = ?1"))?;
    let mut v = st.query_map([folder], |r| Ok((r.get::<_, String>(0)?, row_from(r, 1)?)))?.collect::<Result<Vec<_>, _>>()?;
    for (stem, r) in &mut v {
        r.ki = ki_value(conn, folder, stem)?;
    }
    Ok(v)
}

/// Ist die gespeicherte Zeile aktuell?
pub fn is_current(conn: &Connection, folder: &str, stem: &str) -> Result<bool> {
    ensure_table(conn)?;
    let sql = format!(
        "SELECT 1 FROM quality q JOIN (SELECT ?1 AS folder, ?2 AS stem) k ON q.folder = k.folder AND q.stem = k.stem WHERE {}",
        current_sql("k")
    );
    Ok(conn.query_row(&sql, params![folder, stem], |_| Ok(())).optional()?.is_some())
}

// --- KI-Wert (Sitzung „qualitaet-ki“) -------------------------------------
//
// Hier fließt der KI-Wert ein: Tabelle `quality_ai` mit (folder, stem, score 0–100), falls
// vorhanden. Fehlt die Tabelle, gibt es keinen KI-Wert.

fn ki_table(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'quality_ai'", [], |_| Ok(())).optional()?.is_some())
}

fn ki_value(conn: &Connection, folder: &str, stem: &str) -> Result<Option<f32>> {
    if !ki_table(conn)? {
        return Ok(None);
    }
    Ok(conn
        .query_row("SELECT score FROM quality_ai WHERE folder = ?1 AND stem = ?2", params![folder, stem], |r| r.get::<_, Option<f64>>(0))
        .optional()
        .unwrap_or(None)
        .flatten()
        .map(|v| v as f32))
}

fn ki_values(conn: &Connection) -> Result<Vec<((String, String), f32)>> {
    if !ki_table(conn)? {
        return Ok(Vec::new());
    }
    let Ok(mut st) = conn.prepare("SELECT folder, stem, score FROM quality_ai WHERE score IS NOT NULL") else { return Ok(Vec::new()) };
    let v = st
        .query_map([], |r| Ok(((r.get::<_, String>(0)?.to_lowercase(), r.get::<_, String>(1)?.to_lowercase()), r.get::<_, f64>(2)? as f32)))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(v)
}

// ---------------------------------------------------------------------------
// Serien
// ---------------------------------------------------------------------------

/// Eine Aufnahme für die Serienbildung.
#[derive(Debug, Clone)]
pub struct SeriesItem {
    pub stem: String,
    pub camera: String,
    /// Aufnahmezeit in Sekunden (beliebiger Nullpunkt)
    pub t: i64,
    /// Serienwert: Gesamtwert ohne KI abzüglich [`yaw_penalty`]
    pub key: f32,
    pub tiny: Vec<u8>,
}

/// Bildet Serien aus den Aufnahmen eines Ordners. Ergebnis: je Aufnahme (Index) die Serie.
pub fn find_series(folder: &str, items: &[SeriesItem]) -> Vec<Option<Series>> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].t.cmp(&items[b].t).then_with(|| items[a].stem.cmp(&items[b].stem)));
    let mut out = vec![None; items.len()];
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for &i in &order {
        let joins = chains.last().and_then(|c| c.last()).is_some_and(|&p| {
            let (a, b) = (&items[p], &items[i]);
            a.camera == b.camera && (b.t - a.t).abs() <= SERIES_GAP_S && tiny_distance(&a.tiny, &b.tiny) <= SERIES_MAX_DIFF
        });
        if joins {
            chains.last_mut().unwrap().push(i);
        } else {
            chains.push(vec![i]);
        }
    }
    for c in chains.into_iter().filter(|c| c.len() > 1) {
        let id = series_id(folder, &items[c[0]].stem);
        let mut by: Vec<usize> = c.clone();
        by.sort_by(|&a, &b| items[b].key.total_cmp(&items[a].key));
        let best = items[by[0]].key.round().clamp(0.0, 100.0) as u8;
        for (rank, &i) in by.iter().enumerate() {
            out[i] = Some(Series { id, rank: rank as u32 + 1, size: c.len() as u32, best, key: items[i].key });
        }
    }
    out
}

/// Stabile Serien-ID aus Ordner und erster Aufnahme (FNV-1a, 63 Bit).
fn series_id(folder: &str, stem: &str) -> i64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in folder.to_lowercase().bytes().chain([0u8]).chain(stem.to_lowercase().bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    (h >> 1) as i64
}

fn parse_taken(s: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok().map(|t| t.and_utc().timestamp())
}

/// Kopfdrehung des Hauptgesichts (größtes nicht ignoriertes) je Aufnahme eines Ordners,
/// Schlüssel = Name in Kleinbuchstaben. Leer, solange die Library keine Spalte `faces.yaw`
/// hat (Blickrichtung wird von der Gesichtserkennung nachgetragen).
fn main_face_yaw(conn: &Connection, folder: &str) -> Result<HashMap<String, f32>> {
    let mut out = HashMap::new();
    if !has_column(conn, "faces", "yaw")? {
        return Ok(out);
    }
    let mut st = conn.prepare_cached("SELECT stem, yaw FROM faces WHERE folder = ?1 AND state != 'ignored' ORDER BY stem, w * h DESC")?;
    let mut rows = st.query([folder])?;
    while let Some(r) = rows.next()? {
        let stem = r.get::<_, String>(0)?.to_lowercase();
        if out.contains_key(&stem) {
            continue;
        }
        // Zeile des größten Gesichts entscheidet; ohne Wert dort kein Abzug (NaN = unbekannt)
        out.insert(stem, r.get::<_, Option<f64>>(1)?.map(|v| v as f32).unwrap_or(f32::NAN));
    }
    Ok(out)
}

/// Berechnet die Serien eines Ordners neu und speichert sie (Messrang nach Serienwert).
/// Nach einer neuen Kopfdrehung im Ordner erneut aufrufen, damit der Abzug einfließt.
pub fn update_series(conn: &Connection, folder: &str) -> Result<()> {
    ensure_table(conn)?;
    let yaws = main_face_yaw(conn, folder)?;
    let mut items = Vec::new();
    let mut stems = Vec::new();
    {
        // nur Aufnahmen, deren gemessene Datei noch in der Library ist
        let mut st = conn.prepare_cached("SELECT stem, camera, taken, score, tiny FROM quality q WHERE folder = ?1 AND ok = 1 AND EXISTS (SELECT 1 FROM files g WHERE g.path = q.path)")?;
        let mut rows = st.query([folder])?;
        while let Some(r) = rows.next()? {
            let stem: String = r.get(0)?;
            let t = r.get::<_, Option<String>>(2)?.as_deref().and_then(parse_taken);
            match (t, r.get::<_, Option<Vec<u8>>>(4)?) {
                (Some(t), Some(tiny)) => {
                    let score = r.get::<_, Option<f64>>(3)?.unwrap_or(0.0) as f32;
                    let key = score - yaw_penalty(yaws.get(&stem.to_lowercase()).copied());
                    items.push(SeriesItem { stem, camera: r.get(1)?, t, key, tiny })
                }
                _ => stems.push(stem),
            }
        }
    }
    let series = find_series(folder, &items);
    let tx = conn.unchecked_transaction()?;
    {
        let mut st = tx.prepare_cached("UPDATE quality SET series = ?3, series_rank = ?4, series_size = ?5, series_best = ?6, series_key = ?7 WHERE folder = ?1 AND stem = ?2")?;
        for (it, s) in items.iter().zip(&series) {
            st.execute(params![folder, it.stem, s.map(|s| s.id), s.map(|s| s.rank), s.map(|s| s.size), s.map(|s| s.best as f64), it.key as f64])?;
        }
        for stem in stems {
            st.execute(params![folder, stem, None::<i64>, None::<i64>, None::<i64>, None::<f64>, None::<f64>])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Ein Mitglied einer Serie mit Bewertung und Rang ([`series_ranking`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub folder: String,
    pub stem: String,
    /// Wahl-Stufe ([`choice_tier`])
    pub tier: u8,
    /// Serienwert (Gesamtwert ohne KI abzüglich Kopfdrehung)
    pub key: f32,
    pub standing: Standing,
}

/// Mitglieder einer Serie mit Rang aus Bewertung und Messung, nach Aufnahmezeit – Bewertungen
/// aus der Library (für MCP und andere Leser ohne eigene Bewertungen im Speicher).
pub fn series_ranking(conn: &Connection, id: i64) -> Result<Vec<Ranked>> {
    ensure_table(conn)?;
    let sql = concat!(
        "SELECT q.folder, q.stem, ",
        tier_sql!("l"),
        ", ",
        key_sql!("q"),
        " FROM quality q LEFT JOIN labels l ON l.folder = q.folder AND l.stem = q.stem
         WHERE q.series = ?1 AND q.ok = 1 AND EXISTS (SELECT 1 FROM files g WHERE g.path = q.path) ORDER BY q.taken, q.stem"
    );
    let mut st = conn.prepare(sql)?;
    let mut v = st
        .query_map([id], |r| {
            Ok(Ranked { folder: r.get(0)?, stem: r.get(1)?, tier: r.get::<_, i64>(2)?.clamp(0, 255) as u8, key: r.get::<_, Option<f64>>(3)?.unwrap_or(0.0) as f32, standing: Standing::default() })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // Gleichstand im Serienwert nach Name auflösen (wie der Filter „Rang in der Serie“)
    let mut by_name: Vec<usize> = (0..v.len()).collect();
    by_name.sort_by(|&a, &b| v[a].stem.to_lowercase().cmp(&v[b].stem.to_lowercase()));
    let st = standings(&by_name.iter().map(|&i| (v[i].tier, v[i].key)).collect::<Vec<_>>());
    for (k, &i) in by_name.iter().enumerate() {
        v[i].standing = st[k];
    }
    Ok(v)
}

/// Mitglieder einer Serie (Ordner, Name) nach Aufnahmezeit.
pub fn series_members(conn: &Connection, id: i64) -> Result<Vec<(String, String)>> {
    ensure_table(conn)?;
    let mut st = conn.prepare("SELECT folder, stem FROM quality q WHERE series = ?1 AND EXISTS (SELECT 1 FROM files g WHERE g.path = q.path) ORDER BY taken, stem")?;
    let v = st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

// ---------------------------------------------------------------------------
// Hintergrund
// ---------------------------------------------------------------------------

/// Sperre, damit fotoSync und fotoLib nicht gleichzeitig messen.
pub fn try_lock_background() -> Option<std::fs::File> {
    crate::os::try_lock_file("quality.lock")
}

/// Aufnahmen ohne aktuelle Messung: zuerst die zur Neuberechnung vorgemerkten
/// ([`crate::quality_redo`]), dann die übrigen (neueste zuerst): (Ordner, Name, zu messende Datei).
pub fn pending(conn: &Connection, limit: usize) -> Result<Vec<(String, String, PathBuf)>> {
    let mut out = pending_redo(conn, limit)?;
    if out.len() < limit {
        let have: HashSet<(String, String)> = out.iter().map(|(f, s, _)| (f.to_lowercase(), s.to_lowercase())).collect();
        out.extend(pending_rest(conn, limit)?.into_iter().filter(|(f, s, _)| !have.contains(&(f.to_lowercase(), s.to_lowercase()))).take(limit - out.len()));
    }
    Ok(out)
}

/// Nur die zur Neuberechnung vorgemerkten Aufnahmen (ohne Datei: Merker weg).
pub fn pending_redo(conn: &Connection, limit: usize) -> Result<Vec<(String, String, PathBuf)>> {
    ensure_table(conn)?;
    let mut out = Vec::new();
    for (folder, stem) in crate::quality_redo::queued(conn, crate::quality_redo::Part::Classic, limit)? {
        match photo_of(conn, &folder, &stem)? {
            Some(p) => out.push((folder, stem, p)),
            None => crate::quality_redo::clear(conn, &folder, &stem, crate::quality_redo::Part::Classic)?,
        }
    }
    Ok(out)
}

fn pending_rest(conn: &Connection, limit: usize) -> Result<Vec<(String, String, PathBuf)>> {
    ensure_table(conn)?;
    let sql = format!(
        "SELECT f.folder, f.stem, f.path, f.kind FROM files f
         WHERE f.kind IN ('jpeg', 'png', 'raw')
           AND NOT EXISTS (SELECT 1 FROM quality q WHERE q.folder = f.folder AND q.stem = f.stem AND {})
           AND NOT EXISTS (SELECT 1 FROM files v WHERE v.folder = f.folder AND v.stem = f.stem AND v.kind = 'video')
         ORDER BY f.taken DESC LIMIT ?1",
        current_sql("f")
    );
    let mut st = conn.prepare(&sql)?;
    let mut rows = st.query([limit as i64 * 3])?;
    // je Aufnahme dieselbe Datei wie fotoLib: JPG vor PNG vor RAW
    let mut best: Vec<((String, String), (u8, PathBuf))> = Vec::new();
    let mut idx: HashMap<(String, String), usize> = HashMap::new();
    while let Some(r) = rows.next()? {
        let (folder, stem, path, kind): (String, String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let pr = match kind.as_str() {
            "jpeg" => 0,
            "png" => 1,
            _ => 2,
        };
        let key = (folder.to_lowercase(), stem.to_lowercase());
        match idx.get(&key) {
            Some(&i) => {
                if pr < best[i].1.0 {
                    best[i].1 = (pr, PathBuf::from(path));
                }
            }
            None => {
                idx.insert(key, best.len());
                best.push(((folder, stem), (pr, PathBuf::from(path))));
            }
        }
    }
    // Die bevorzugte Datei könnte außerhalb des Ausschnitts liegen: je Aufnahme nachsehen
    let mut out = Vec::new();
    for ((folder, stem), (_, path)) in best.into_iter().take(limit) {
        let p = photo_of(conn, &folder, &stem)?.unwrap_or(path);
        out.push((folder, stem, p));
    }
    Ok(out)
}

/// Zu messende Datei einer Aufnahme: JPG vor PNG vor RAW (wie `Group::photo` in fotoLib).
pub fn photo_of(conn: &Connection, folder: &str, stem: &str) -> Result<Option<PathBuf>> {
    let mut st = conn.prepare_cached(
        "SELECT path FROM files WHERE folder = ?1 AND stem = ?2 AND kind IN ('jpeg', 'png', 'raw')
         ORDER BY CASE kind WHEN 'jpeg' THEN 0 WHEN 'png' THEN 1 ELSE 2 END LIMIT 1",
    )?;
    Ok(st.query_row(params![folder, stem], |r| r.get::<_, String>(0)).optional()?.map(PathBuf::from))
}

/// Ein Schritt der Hintergrundberechnung: misst bis zu `n` Aufnahmen und aktualisiert die Serien
/// der betroffenen Ordner. Gibt die Zahl der bearbeiteten Aufnahmen zurück.
pub fn step(lib: &Library, n: usize, failed: &mut HashSet<PathBuf>, cancel: &AtomicBool, pause: &dyn Fn() -> bool) -> Result<usize> {
    step_with(lib, n, failed, cancel, pause, false)
}

/// Wie [`step`]; `only_redo`: nur zur Neuberechnung vorgemerkte Aufnahmen (ohne Sperre).
fn step_with(lib: &Library, n: usize, failed: &mut HashSet<PathBuf>, cancel: &AtomicBool, pause: &dyn Fn() -> bool, only_redo: bool) -> Result<usize> {
    let todo = if only_redo {
        pending_redo(&lib.conn, n)?
    } else {
        crate::os::fetch_skipping(n, |k| pending(&lib.conn, k), |t| failed.contains(&t.2))?
    };
    let redo = crate::quality_redo::Part::Classic;
    let mut folders = BTreeSet::new();
    let mut done = 0;
    for (folder, stem, path) in todo {
        if cancel.load(Ordering::Relaxed) || pause() {
            break;
        }
        if !path.is_file() {
            // Vormerkung nicht ewig offen lassen (Laufwerk getrennt …); die normale Messung holt es nach
            crate::quality_redo::clear(&lib.conn, &folder, &stem, redo)?;
            failed.insert(path);
            continue;
        }
        match analyze(&lib.conn, &folder, &stem, &path) {
            Ok(_) => {
                folders.insert(folder);
                done += 1;
            }
            Err(e) => {
                log::warn!("Qualität messen {}: {e:#}", path.display());
                crate::quality_redo::clear(&lib.conn, &folder, &stem, redo)?;
                failed.insert(path);
            }
        }
    }
    for f in folders {
        update_series(&lib.conn, &f)?;
    }
    Ok(done)
}

/// Weckt die Hintergrundberechnung dieses Prozesses (nach [`crate::quality_redo::queue`]).
static WAKE: AtomicBool = AtomicBool::new(false);

/// Hintergrundberechnung sofort weiterlaufen lassen (statt bis zu zwei Minuten zu warten),
/// z. B. nachdem Aufnahmen zur Neuberechnung vorgemerkt wurden.
pub fn wake() {
    WAKE.store(true, Ordering::SeqCst);
}

/// Schläft `d`, wacht aber bei [`wake`] früher auf. Gibt `true` zurück, wenn geweckt.
fn sleep_or_wake(d: std::time::Duration) -> bool {
    let end = std::time::Instant::now() + d;
    loop {
        if WAKE.swap(false, Ordering::SeqCst) {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= end {
            return false;
        }
        std::thread::sleep((end - now).min(std::time::Duration::from_millis(250)));
    }
}

/// Startet die Hintergrundberechnung auf einem eigenen Thread mit niedriger Priorität.
/// `pause`: solange `true`, wird nicht gerechnet (z. B. während Sync oder Backup).
/// `hold_lock`: die Sperre nach dem ersten Erwerb behalten (fotoSync – so rechnet fotoLib nicht
/// gerade dann, wenn fotoSync wegen eines Syncs pausiert; fotoLib weiß davon nichts).
/// Ohne Sperre werden nur die zur Neuberechnung vorgemerkten Aufnahmen gemessen
/// ([`crate::quality_redo`]) – so wirkt „Bildqualität neu berechnen“ in fotoLib sofort, auch
/// wenn fotoSync die Sperre hält (doppelt messen schadet nicht, es ist dasselbe Ergebnis).
pub fn spawn_background(pause: impl Fn() -> bool + Send + 'static, hold_lock: bool) {
    let _ = std::thread::Builder::new().name("quality".into()).spawn(move || {
        crate::os::background_thread();
        // Programmstart nicht ausbremsen
        std::thread::sleep(std::time::Duration::from_secs(30));
        let mut held: Option<std::fs::File> = None;
        let mut failed = HashSet::new();
        let mut failed_since = std::time::Instant::now();
        let mut lib: Option<Library> = None;
        let cancel = AtomicBool::new(false);
        let (mut total, mut started) = (0usize, std::time::Instant::now());
        loop {
            let mut wait = std::time::Duration::from_secs(120);
            if !pause() {
                let mut lock = if held.is_some() { None } else { try_lock_background() };
                if hold_lock && lock.is_some() {
                    held = lock.take();
                }
                let have = held.is_some() || lock.is_some();
                if lib.is_none() {
                    lib = Library::open_default().map_err(|e| log::warn!("Qualität: Library: {e:#}")).ok();
                }
                if failed_since.elapsed() > crate::os::FAILED_RETRY {
                    failed.clear();
                    failed_since = std::time::Instant::now();
                }
                if let Some(l) = &lib {
                    match step_with(l, 20, &mut failed, &cancel, &pause, !have) {
                        Ok(0) => {
                            if total > 0 {
                                log::info!("Qualität: {total} Aufnahmen in {:.0} s gemessen", started.elapsed().as_secs_f32());
                                total = 0;
                            }
                        }
                        Ok(k) => {
                            if total == 0 {
                                started = std::time::Instant::now();
                            }
                            total += k;
                            wait = std::time::Duration::from_millis(200);
                        }
                        Err(e) => log::warn!("Qualität: {e:#}"),
                    }
                }
            }
            if sleep_or_wake(wait) {
                // ausdrücklich angestoßen: auch zuvor fehlgeschlagene Dateien erneut versuchen
                failed.clear();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, Luma, Rgb};

    /// Zufallszahlen ohne Abhängigkeit (LCG)
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f32) / (1u64 << 31) as f32
        }
        fn gauss(&mut self) -> f32 {
            let (u, v) = (self.next().max(1e-6), self.next());
            (-2.0 * u.ln()).sqrt() * (2.0 * std::f32::consts::PI * v).cos()
        }
    }

    /// „Tote Blätter“: übereinanderliegende Kreise mit zufälliger Helligkeit – übliches
    /// Prüfmuster für Schärfe mit Kanten aller Richtungen und Größen.
    fn dead_leaves(w: u32, h: u32, seed: u64, contrast: f32) -> GrayImage {
        let mut rng = Rng(seed);
        let mut img = GrayImage::from_pixel(w, h, Luma([128]));
        for _ in 0..600 {
            let (cx, cy) = (rng.next() * w as f32, rng.next() * h as f32);
            let r = 4.0 + rng.next().powi(3) * 80.0;
            let v = (128.0 + (rng.next() - 0.5) * 220.0 * contrast).clamp(0.0, 255.0) as u8;
            let (x0, x1) = ((cx - r).max(0.0) as u32, ((cx + r) as u32).min(w - 1));
            let (y0, y1) = ((cy - r).max(0.0) as u32, ((cy + r) as u32).min(h - 1));
            for y in y0..=y1 {
                for x in x0..=x1 {
                    if (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2) <= r * r {
                        img.put_pixel(x, y, Luma([v]));
                    }
                }
            }
        }
        img
    }

    fn add_noise(img: &GrayImage, sigma: f32, seed: u64) -> GrayImage {
        let mut rng = Rng(seed);
        let mut o = img.clone();
        for p in o.pixels_mut() {
            p.0[0] = (p.0[0] as f32 + rng.gauss() * sigma).round().clamp(0.0, 255.0) as u8;
        }
        o
    }

    /// Waagrechte Bewegungsunschärfe (Mittel über `k` Pixel).
    fn motion_h(img: &GrayImage, k: u32) -> GrayImage {
        let (w, h) = img.dimensions();
        let mut o = img.clone();
        for y in 0..h {
            for x in 0..w {
                let mut s = 0u32;
                for i in 0..k {
                    s += img.get_pixel((x + i).saturating_sub(k / 2).min(w - 1), y).0[0] as u32;
                }
                o.put_pixel(x, y, Luma([(s / k) as u8]));
            }
        }
        o
    }

    fn m(img: GrayImage) -> Measured {
        measure(&DynamicImage::ImageLuma8(img), None, &[]).0
    }

    #[test]
    fn sharp_vs_blurry() {
        let base = dead_leaves(900, 600, 1, 1.0);
        let sharp = m(base.clone());
        let soft = m(image::imageops::blur(&base, 1.5));
        let blurry = m(image::imageops::blur(&base, 4.0));
        eprintln!("scharf {sharp:?}\nweich {soft:?}\nunscharf {blurry:?}");
        assert!(sharp.sharp >= 85.0, "scharf: {}", sharp.sharp);
        assert!(soft.sharp < sharp.sharp - 15.0, "weich: {}", soft.sharp);
        assert!(blurry.sharp < 25.0, "unscharf: {}", blurry.sharp);
        assert!(sharp.score > soft.score && soft.score > blurry.score);
    }

    #[test]
    fn contrast_does_not_matter() {
        let hi = m(image::imageops::blur(&dead_leaves(900, 600, 2, 1.0), 1.2));
        let lo = m(image::imageops::blur(&dead_leaves(900, 600, 2, 0.4), 1.2));
        assert!((hi.sharp - lo.sharp).abs() < 15.0, "{} vs {}", hi.sharp, lo.sharp);
    }

    #[test]
    fn noise_is_not_sharpness() {
        let soft = image::imageops::blur(&dead_leaves(900, 600, 3, 1.0), 2.5);
        let clean = m(soft.clone());
        let noisy = m(add_noise(&soft, 6.0, 7));
        eprintln!("sauber {clean:?}\nverrauscht {noisy:?}");
        assert!(noisy.sharp < clean.sharp + 15.0, "{} vs {}", noisy.sharp, clean.sharp);
        assert!(noisy.noise > 3.5 && clean.noise < 1.5, "{} / {}", noisy.noise, clean.noise);
        assert!(noisy.score < clean.score + 5.0);
    }

    #[test]
    fn noise_estimate() {
        let flat = GrayImage::from_pixel(600, 400, Luma([120]));
        let n = noise_sigma(&Plane::from_gray(&add_noise(&flat, 5.0, 9)));
        assert!((n - 5.0).abs() < 1.0, "{n}");
        assert!(noise_sigma(&Plane::from_gray(&flat)) < 0.2);
    }

    #[test]
    fn motion_blur_detected() {
        let base = dead_leaves(900, 600, 4, 1.0);
        let shaken = m(motion_h(&base, 13));
        let round = m(image::imageops::blur(&base, 2.0));
        eprintln!("verwackelt {shaken:?}\nrund {round:?}");
        assert!(shaken.shake >= SHAKE_FLAG, "{}", shaken.shake);
        assert_eq!(shaken.shake_dir, 0);
        assert!(round.shake < SHAKE_FLAG, "{}", round.shake);
        assert!(m(base).shake < SHAKE_FLAG);
    }

    #[test]
    fn exposure_clipping() {
        let base = dead_leaves(600, 400, 5, 1.0);
        let over = DynamicImage::ImageRgb8(RgbImage::from_fn(600, 400, |x, y| {
            let v = (base.get_pixel(x, y).0[0] as u32 * 2).min(255) as u8;
            Rgb([v, v, v])
        }));
        let under = DynamicImage::ImageRgb8(RgbImage::from_fn(600, 400, |x, y| {
            let v = (base.get_pixel(x, y).0[0] as f32 * 0.03) as u8;
            Rgb([v, v, v])
        }));
        let (o, _) = measure(&over, None, &[]);
        let (u, _) = measure(&under, None, &[]);
        let (n, _) = measure(&DynamicImage::ImageLuma8(base.clone()), None, &[]);
        assert!(o.clip_hi > 0.3 && n.clip_hi < 0.05, "{} / {}", o.clip_hi, n.clip_hi);
        assert!(u.clip_lo > 0.5 && n.clip_lo < 0.05, "{} / {}", u.clip_lo, n.clip_lo);
        assert!(o.score < n.score - 20.0);
        assert!(u.brightness < 0.05);
        let row = Row { m: Some(o), ..Default::default() };
        assert!(row.reasons().contains("ausgefressen"), "{}", row.reasons());
    }

    #[test]
    fn focus_and_face_take_precedence() {
        // links scharf, rechts unscharf
        let base = dead_leaves(900, 600, 6, 1.0);
        let blurred = image::imageops::blur(&base, 4.0);
        let img = GrayImage::from_fn(900, 600, |x, y| if x < 450 { *base.get_pixel(x, y) } else { *blurred.get_pixel(x, y) });
        let img = DynamicImage::ImageLuma8(img);
        let (on, _) = measure(&img, Some((0.25, 0.5)), &[]);
        let (off, _) = measure(&img, Some((0.75, 0.5)), &[]);
        assert_eq!(on.sharp_src, SharpSource::Focus);
        assert!(on.sharp > 80.0 && off.sharp < 30.0, "{} / {}", on.sharp, off.sharp);
        assert!(off.sharp_max > 80.0);
        // Gesicht rechts (unscharf) hat Vorrang vor dem Fokuspunkt links
        let face = FaceBox { x: 0.6, y: 0.3, w: 0.2, h: 0.3 };
        let (f, _) = measure(&img, Some((0.25, 0.5)), &[face]);
        assert_eq!(f.sharp_src, SharpSource::Face);
        assert!(f.sharp < 30.0, "{}", f.sharp);
        assert!(Row { m: Some(f), ..Default::default() }.reasons().starts_with("Gesicht unscharf"));
    }

    #[test]
    fn scale_independent() {
        // dasselbe Motiv in doppelter Auflösung wird auf REF_SIDE gebracht
        let small = dead_leaves(1500, 1000, 8, 1.0);
        let big = image::imageops::resize(&small, 4500, 3000, image::imageops::FilterType::Triangle);
        let (a, b) = (m(image::imageops::resize(&small, 3000, 2000, image::imageops::FilterType::Triangle)), m(big));
        assert!((a.sharp - b.sharp).abs() < 15.0, "{} vs {}", a.sharp, b.sharp);
        assert_eq!(DynamicImage::ImageLuma8(small).dimensions(), (1500, 1000));
    }

    #[test]
    fn series_grouping() {
        let a = dead_leaves(300, 200, 10, 1.0);
        let b = dead_leaves(300, 200, 11, 1.0);
        let ta = tiny(&a);
        let ta2 = tiny(&add_noise(&a, 3.0, 1));
        let tb = tiny(&b);
        assert!(tiny_distance(&ta, &ta2) < 5.0);
        assert!(tiny_distance(&ta, &tb) > SERIES_MAX_DIFF, "{}", tiny_distance(&ta, &tb));
        let it = |stem: &str, t: i64, score: f32, tiny: &Vec<u8>, cam: &str| SeriesItem { stem: stem.into(), camera: cam.into(), t, key: score, tiny: tiny.clone() };
        let items = vec![
            it("A1", 100, 50.0, &ta, "X"),
            it("A2", 101, 80.0, &ta2, "X"),
            it("A3", 101, 30.0, &ta, "X"),
            it("B1", 102, 90.0, &tb, "X"), // anderes Motiv
            it("A4", 200, 70.0, &ta, "X"), // zu spät
            it("A5", 201, 60.0, &ta, "Y"), // andere Kamera
        ];
        let s = find_series("W:\\x", &items);
        let a2 = s[1].unwrap();
        assert_eq!((a2.rank, a2.size, a2.best), (1, 3, 80));
        assert_eq!(s[0].unwrap().rank, 2);
        assert_eq!(s[2].unwrap().rank, 3);
        assert_eq!(s[0].unwrap().id, a2.id);
        assert!(s[3].is_none() && s[4].is_none() && s[5].is_none());
        let worst = Row { m: Some(Measured { score: 30.0, ..Default::default() }), series: s[2], ..Default::default() };
        assert!(worst.worse_than_series());
        assert!(worst.reasons().contains("deutlich schlechter"), "{}", worst.reasons());
    }

    fn labels(rating: u8, pick: crate::xmp::Pick, to_delete: bool) -> crate::xmp::Labels {
        crate::xmp::Labels { rating, pick, to_delete }
    }

    #[test]
    fn standings_choice_before_measurement() {
        use crate::xmp::Pick;
        let open = choice_tier(&labels(0, Pick::Pending, false));
        assert_eq!(open, choice_tier(&labels(0, Pick::None, false)), "„offen“ zählt wie keine Markierung");
        assert!(choice_tier(&labels(0, Pick::Accepted, false)) > choice_tier(&labels(5, Pick::None, false)), "Pick vor Sternen");
        assert!(choice_tier(&labels(5, Pick::Rejected, false)) < choice_tier(&labels(0, Pick::None, false)));
        assert!(choice_tier(&labels(5, Pick::Accepted, true)) < choice_tier(&labels(0, Pick::None, false)), "„zu löschen“ ganz hinten");

        // Beispiel aus der Library: DSCF3181/3182/3183 mit 43,9 / 43,0 / 45,0
        let keys = [43.93, 42.98, 45.0];
        // ohne eigene Wahl: alle drei innerhalb von SERIES_TIE → gleichauf, keiner ist „das“ beste
        let s = standings(&keys.map(|k| (open, k)));
        assert!(s.iter().all(|x| x.best && x.rank == 1 && x.lead == Lead::Tie && x.ties == 3), "{s:?}");
        assert_eq!(s[2].short(), "≈");
        assert!(s[0].describe().contains("etwa gleich gut wie 2 weitere"), "{}", s[0].describe());
        // DSCF3182 mit 5 Sternen und Pick ✓ gewinnt, kein ≈
        let picked = choice_tier(&labels(5, Pick::Accepted, false));
        let s = standings(&[(open, keys[0]), (picked, keys[1]), (open, keys[2])]);
        assert_eq!(s.iter().map(|x| x.rank).collect::<Vec<_>>(), vec![3, 1, 2]);
        assert!(s.iter().all(|x| x.lead == Lead::Chosen));
        assert!(s[1].best && !s[0].best && !s[2].best);
        assert_eq!(s[1].short(), "1/3");
        assert!(s[1].describe().starts_with("von dir gewählt"), "{}", s[1].describe());
        assert!(!s[0].worse && !s[2].worse);

        // klar gemessen: 80 vor 70; 50 ist deutlich schlechter
        let s = standings(&[(open, 70.0), (open, 80.0), (open, 50.0)]);
        assert_eq!(s.iter().map(|x| (x.rank, x.best, x.worse)).collect::<Vec<_>>(), vec![(2, false, false), (1, true, false), (3, false, true)]);
        assert!(s.iter().all(|x| x.lead == Lead::Measured));
        // abgelehnt rutscht trotz bestem Wert nach hinten; der verbliebene ist gewählt
        let rejected = choice_tier(&labels(0, Pick::Rejected, false));
        let s = standings(&[(rejected, 90.0), (open, 60.0)]);
        assert_eq!((s[0].rank, s[1].rank, s[1].lead), (2, 1, Lead::Chosen));
        assert!(!s[0].worse, "besser gemessen als das gewählte – nicht „deutlich schlechter“");
        // zwei gleich bewertete: Messung entscheidet zwischen ihnen, gleichauf möglich
        let five = choice_tier(&labels(5, Pick::None, false));
        let s = standings(&[(five, 60.0), (five, 61.0), (open, 99.0)]);
        assert_eq!(s.iter().map(|x| (x.rank, x.best)).collect::<Vec<_>>(), vec![(1, true), (1, true), (3, false)]);
        assert_eq!(s[0].lead, Lead::Tie);
        // gespeicherter Messrang ohne Bewertungen bleibt nutzbar
        let r = Row { m: Some(Measured::default()), series: Some(Series { id: 1, rank: 2, size: 3, best: 80, key: 50.0 }), ..Default::default() };
        assert_eq!(r.series_standing().map(|s| (s.rank, s.best, s.worse)), Some((2, false, true)));
    }

    #[test]
    fn yaw_penalty_ramp() {
        assert_eq!(yaw_penalty(None), 0.0);
        assert_eq!(yaw_penalty(Some(f32::NAN)), 0.0);
        assert_eq!(yaw_penalty(Some(10.0)), 0.0);
        assert!((yaw_penalty(Some(25.0)) - YAW_PENALTY / 2.0).abs() < 1e-4);
        assert_eq!(yaw_penalty(Some(-90.0)), YAW_PENALTY);
        assert_eq!(yaw_penalty(Some(35.0)), YAW_PENALTY);
    }

    /// Legt eine Aufnahme (Datei + Messung) in einer Test-Library an; alle gleichen sich im
    /// Kleinbild, `t` = Sekunde der Aufnahme.
    fn put(lib: &Library, folder: &str, stem: &str, t: u32, score: f32) {
        let path = format!("{folder}\\{stem}.JPG");
        let taken = format!("2026-07-27T14:35:{t:02}");
        lib.conn
            .execute(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera) VALUES (?1, ?2, ?3, 'jpg', 'jpeg', 1, 1, ?4, 'X-T5')",
                params![path, folder, stem, taken],
            )
            .unwrap();
        lib.conn
            .execute(
                "INSERT INTO quality (folder, stem, path, mtime, version, ok, score, taken, camera, tiny) VALUES (?1, ?2, ?3, 1, ?4, 1, ?5, ?6, 'X-T5', ?7)",
                params![folder, stem, path, VERSION, score as f64, taken, vec![100u8; (TINY * TINY) as usize]],
            )
            .unwrap();
    }

    fn set_labels(lib: &Library, folder: &str, stem: &str, rating: u8, pick: i64, to_delete: bool) {
        lib.conn
            .execute(
                "INSERT INTO labels (folder, stem, rating, pick, to_delete) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(folder, stem) DO UPDATE SET rating = excluded.rating, pick = excluded.pick, to_delete = excluded.to_delete",
                params![folder, stem, rating, pick, to_delete],
            )
            .unwrap();
    }

    /// Wert eines Filterfelds für eine Aufnahme.
    fn field_value(lib: &Library, key: &str, stem: &str) -> Option<f64> {
        let f = FILTERS.fields.iter().find(|f| f.key == key).unwrap();
        lib.conn.query_row(&format!("SELECT {} FROM {} WHERE x.stem = ?1", f.value, f.from), [stem], |r| r.get::<_, Option<f64>>(0)).unwrap()
    }

    /// Kopfdrehung wirkt nur auf den Messrang: das abgewandte Gesicht fällt zurück.
    #[test]
    fn yaw_lowers_series_rank() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        ensure_table(&lib.conn).unwrap();
        // Spalte wie bei der Gesichtserkennung (idempotent)
        if !has_column(&lib.conn, "faces", "yaw").unwrap() {
            lib.conn.execute_batch("ALTER TABLE faces ADD COLUMN yaw REAL").unwrap();
        }
        let folder = "T:\\yaw";
        put(&lib, folder, "P1", 1, 50.0); // Profil
        put(&lib, folder, "P2", 2, 46.0); // von vorn
        put(&lib, folder, "P3", 3, 47.0); // Blickrichtung unbekannt
        let face = |stem: &str, w: f64, yaw: Option<f64>, state: &str| {
            lib.conn
                .execute("INSERT INTO faces (path, folder, stem, x, y, w, h, state, yaw) VALUES ('', ?1, ?2, 0.1, 0.1, ?3, ?3, ?4, ?5)", params![folder, stem, w, state, yaw])
                .unwrap();
        };
        face("P1", 0.3, Some(80.0), "new");
        face("P1", 0.1, Some(0.0), "new"); // kleines Gesicht zählt nicht
        face("P2", 0.3, Some(5.0), "confirmed");
        face("P2", 0.5, Some(90.0), "ignored"); // ignoriert zählt nicht
        face("P3", 0.3, None, "new");
        update_series(&lib.conn, folder).unwrap();
        let r = |stem: &str| load_one(&lib.conn, folder, stem).unwrap().unwrap().series.unwrap();
        assert_eq!((r("P3").rank, r("P2").rank, r("P1").rank), (1, 2, 3));
        assert!((r("P1").key - 42.0).abs() < 1e-3, "{}", r("P1").key);
        assert_eq!(r("P2").key, 46.0);
        // der Gesamtwert bleibt unverändert
        assert_eq!(load_one(&lib.conn, folder, "P1").unwrap().unwrap().m.unwrap().score, 50.0);
        // ohne Spalte faces.yaw (ältere Library) kein Abzug, kein Fehler
        let fresh = Library::open(Path::new(":memory:")).unwrap();
        assert!(main_face_yaw(&fresh.conn, folder).unwrap().is_empty());
    }

    /// Filterfelder (SQL beim Lesen) und `series_ranking` (Rust) ordnen gleich – auch nach einer
    /// Bewertungsänderung ohne neues `update_series`.
    #[test]
    fn sql_matches_standings() {
        let lib = Library::open(Path::new(":memory:")).unwrap();
        ensure_table(&lib.conn).unwrap();
        let folder = "D:\\Fotos\\2026\\Serie";
        let (a, b, c) = ("DSCF3181", "DSCF3182", "DSCF3183");
        put(&lib, folder, a, 51, 43.93);
        put(&lib, folder, b, 52, 42.98);
        put(&lib, folder, c, 52, 45.0);
        put(&lib, folder, "EINZEL", 59, 20.0);
        update_series(&lib.conn, folder).unwrap();
        let id = load_one(&lib.conn, folder, a).unwrap().unwrap().series.unwrap().id;
        let check = |what: &str| {
            let ranked = series_ranking(&lib.conn, id).unwrap();
            assert_eq!(ranked.len(), 3);
            for m in &ranked {
                let s = m.standing;
                assert_eq!(field_value(&lib, "series_best", &m.stem), Some(s.best as i64 as f64), "{what}: {} {s:?}", m.stem);
                assert_eq!(field_value(&lib, "series_rank", &m.stem), Some(s.rank as f64), "{what}: {} {s:?}", m.stem);
                assert_eq!(field_value(&lib, "series_worse", &m.stem), Some(s.worse as i64 as f64), "{what}: {} {s:?}", m.stem);
            }
            ranked.into_iter().map(|m| (m.standing.rank, m.standing.lead)).collect::<Vec<_>>()
        };
        // nur gemessen: alle drei gleichauf
        assert_eq!(check("gemessen"), vec![(1, Lead::Tie); 3]);
        assert_eq!(field_value(&lib, "series_best", "EINZEL"), Some(1.0));
        assert_eq!(field_value(&lib, "series_rank", "EINZEL"), None);
        // eigene Wahl: DSCF3182 mit 5 Sternen und Pick ✓ (die anderen „offen“)
        set_labels(&lib, folder, a, 0, 2, false);
        set_labels(&lib, folder, b, 5, 3, false);
        set_labels(&lib, folder, c, 0, 2, false);
        assert_eq!(check("gewählt"), vec![(3, Lead::Chosen), (1, Lead::Chosen), (2, Lead::Chosen)]);
        // Wahl zurückgenommen, DSCF3183 abgelehnt: 3181 und 3182 gleichauf vorn
        set_labels(&lib, folder, b, 0, 0, false);
        set_labels(&lib, folder, c, 0, 1, false);
        assert_eq!(check("abgelehnt"), vec![(1, Lead::Tie), (1, Lead::Tie), (3, Lead::Tie)]);
        // deutlich schlechter gegenüber dem gewählten
        lib.conn.execute("UPDATE quality SET score = 80, series_key = 80 WHERE stem = ?1", [a]).unwrap();
        set_labels(&lib, folder, a, 3, 0, false);
        set_labels(&lib, folder, c, 0, 0, false);
        let v = check("klar");
        assert_eq!(v[0], (1, Lead::Chosen));
        assert_eq!(field_value(&lib, "series_worse", b), Some(1.0));
    }

    #[test]
    fn db_roundtrip_and_series() {
        let d = std::env::temp_dir().join(format!("fotocore-quality-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let base = dead_leaves(600, 400, 12, 1.0);
        let folder = d.to_string_lossy().to_string();
        for (i, sigma) in [(1, 0.0f32), (2, 3.0), (3, 0.0)] {
            let img = if sigma > 0.0 { image::imageops::blur(&base, sigma) } else { base.clone() };
            let p = d.join(format!("IMG{i}.png"));
            img.save(&p).unwrap();
            let taken = format!("2026-05-01T10:00:0{}", if i == 3 { 9 } else { i });
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera) VALUES (?1, ?2, ?3, 'png', 'png', 1, ?4, ?5, 'Cam')",
                    params![p.to_string_lossy(), folder, format!("IMG{i}"), mtime_of(&p), taken],
                )
                .unwrap();
        }
        assert_eq!(pending(&lib.conn, 10).unwrap().len(), 3);
        let cancel = AtomicBool::new(false);
        assert_eq!(step(&lib, 10, &mut HashSet::new(), &cancel, &|| false).unwrap(), 3);
        assert!(pending(&lib.conn, 10).unwrap().is_empty());
        let r1 = get(&lib.conn, &folder, "IMG1").unwrap().unwrap();
        let r2 = get(&lib.conn, &folder, "IMG2").unwrap().unwrap();
        let r3 = get(&lib.conn, &folder, "img3").unwrap().unwrap();
        assert!(r1.score().unwrap() > r2.score().unwrap());
        assert_eq!(r1.series.unwrap().rank, 1);
        assert_eq!(r2.series.unwrap().rank, 2);
        assert!(r3.series.is_none(), "IMG3 liegt 7 s später");
        assert_eq!(series_members(&lib.conn, r1.series.unwrap().id).unwrap().len(), 2);
        assert_eq!(load_all(&lib.conn).unwrap().len(), 3);
        // gezielt neu berechnen: IMG1 vormerken – nicht mehr aktuell, Wert bleibt sichtbar
        crate::quality_redo::queue(&lib.conn, &[(folder.clone(), "IMG1".into())], true, false).unwrap();
        assert!(!is_current(&lib.conn, &folder, "IMG1").unwrap());
        assert!(load_one(&lib.conn, &folder, "IMG1").unwrap().is_some_and(|r| r.m.is_some()));
        assert_eq!(pending(&lib.conn, 10).unwrap().iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), vec!["IMG1"]);
        // ohne Sperre nur die vorgemerkten; danach ist der Merker weg
        assert_eq!(step_with(&lib, 10, &mut HashSet::new(), &cancel, &|| false, true).unwrap(), 1);
        assert!(is_current(&lib.conn, &folder, "IMG1").unwrap());
        assert_eq!(crate::quality_redo::open_counts(&lib.conn).unwrap(), (0, 0));
        assert_eq!(step_with(&lib, 10, &mut HashSet::new(), &cancel, &|| false, true).unwrap(), 0);
        // ein neues Gesicht macht die Messung ungültig
        lib.conn.execute("INSERT INTO faces (path, folder, stem, x, y, w, h) VALUES ('', ?1, 'IMG1', 0.1, 0.1, 0.3, 0.3)", [&folder]).unwrap();
        assert!(!is_current(&lib.conn, &folder, "IMG1").unwrap());
        assert_eq!(pending(&lib.conn, 10).unwrap().len(), 1);
        // KI-Wert fließt ein, sobald die Tabelle existiert
        lib.conn.execute_batch("CREATE TABLE IF NOT EXISTS quality_ai (folder TEXT, stem TEXT, score REAL)").unwrap();
        lib.conn.execute("INSERT INTO quality_ai (folder, stem, score) VALUES (?1, 'IMG2', 100)", [&folder]).unwrap();
        let r2k = load_one(&lib.conn, &folder, "IMG2").unwrap().unwrap();
        assert_eq!(r2k.ki, Some(100.0));
        assert!(r2k.score().unwrap() > r2.score().unwrap());
        // Filterfelder: Bedingungen über die Registry
        let n = |sql: &str| lib.conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        for f in FILTERS.fields {
            n(&format!("SELECT COUNT(*) FROM {} WHERE {} IS NOT NULL", f.from, f.value));
        }
        let field = |k: &str| FILTERS.fields.iter().find(|f| f.key == k).unwrap();
        let count = |k: &str, cond: &str| n(&format!("SELECT COUNT(*) FROM {} WHERE ({}) {cond}", field(k).from, field(k).value));
        // bestes der Serie: IMG1 (Rang 1) und das Einzelbild IMG3; nicht das beste: IMG2
        assert_eq!(count("series_best", "= 1"), 2);
        assert_eq!(count("series_best", "= 0"), 1);
        // nur echte Serien: zusätzlich „Teil einer Serie“
        assert_eq!(count("in_series", "= 1"), 2);
        assert_eq!(count("in_series", "= 0"), 1);
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Viele neuere, nicht erreichbare Fotos (getrenntes Laufwerk) dürfen ältere nicht blockieren:
    /// früher füllten sie den Abfrage-Ausschnitt und die Messung galt als fertig.
    #[test]
    fn unreachable_files_do_not_block_the_rest() {
        let d = std::env::temp_dir().join(format!("fotocore-quality-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let lib = Library::open(Path::new(":memory:")).unwrap();
        let folder = d.to_string_lossy().to_string();
        let p = d.join("ALT.png");
        dead_leaves(300, 200, 12, 1.0).save(&p).unwrap();
        lib.conn
            .execute(
                "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera) VALUES (?1, ?2, 'ALT', 'png', 'png', 1, ?3, '2020-01-01T00:00:00', 'Cam')",
                params![p.to_string_lossy(), folder, mtime_of(&p)],
            )
            .unwrap();
        for i in 0..60 {
            lib.conn
                .execute(
                    "INSERT INTO files (path, folder, stem, ext, kind, size, mtime, taken, camera) VALUES (?1, 'Q:\\weg', ?2, 'jpg', 'jpeg', 1, 1, '2026-01-01T00:00:00', 'Cam')",
                    params![format!("Q:\\weg\\F{i:03}.jpg"), format!("F{i:03}")],
                )
                .unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut failed = HashSet::new();
        let mut measured = 0;
        for _ in 0..20 {
            measured += step(&lib, 5, &mut failed, &cancel, &|| false).unwrap();
        }
        assert_eq!(measured, 1, "das erreichbare ältere Foto wird gemessen");
        assert_eq!(failed.len(), 60);
        assert!(get(&lib.conn, &folder, "ALT").unwrap().is_some());
        drop(lib);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Testbilder für den Screenshot-Hook `FOTORATING_QUALITY_SHOTS`:
    /// `QUALITY_TEST_IMAGES=<ordner> cargo test -p fotocore make_test_images -- --ignored`.
    /// Drei Aufnahmen einer Serie (scharf, unscharf, verrauscht, je 1 s auseinander) und
    /// einzelne mit Über-/Unterbelichtung, Verwacklung, scharf und unscharf (Dateidatum = Aufnahmezeit).
    #[test]
    #[ignore]
    fn make_test_images() {
        let Some(dir) = std::env::var_os("QUALITY_TEST_IMAGES") else { return };
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let rgb = |g: &GrayImage, tint: [f32; 3]| RgbImage::from_fn(g.width(), g.height(), |x, y| {
            let v = g.get_pixel(x, y).0[0] as f32;
            Rgb(tint.map(|t| (v * t).clamp(0.0, 255.0) as u8))
        });
        let a = dead_leaves(1800, 1200, 21, 1.0);
        let b = dead_leaves(1800, 1200, 22, 1.0);
        let c = dead_leaves(1800, 1200, 23, 1.0);
        let d = dead_leaves(1800, 1200, 24, 1.0);
        let warm = [1.05, 0.95, 0.8];
        let cool = [0.8, 0.95, 1.1];
        let imgs: Vec<(&str, RgbImage, u64)> = vec![
            ("Serie_1_scharf", rgb(&a, warm), 0),
            ("Serie_2_unscharf", rgb(&image::imageops::blur(&a, 2.5), warm), 1),
            ("Serie_3_verrauscht", rgb(&add_noise(&a, 7.0, 3), warm), 2),
            ("Hell_ueberbelichtet", rgb(&b, [1.9, 1.9, 1.9]), 60),
            ("Dunkel_unterbelichtet", rgb(&b, [0.05, 0.05, 0.05]), 120),
            ("Verwackelt", rgb(&motion_h(&c, 15), cool), 180),
            ("Scharf", rgb(&c, cool), 240),
            ("Unscharf", rgb(&image::imageops::blur(&c, 4.0), cool), 300),
            // fast gleich: Serie mit „≈“
            ("Gleich_1", rgb(&image::imageops::blur(&d, 0.8), [1.0, 1.0, 1.0]), 400),
            ("Gleich_2", rgb(&add_noise(&image::imageops::blur(&d, 0.8), 0.6, 5), [1.0, 1.0, 1.0]), 401),
        ];
        for (name, img, dt) in imgs {
            let p = dir.join(format!("{name}.png"));
            img.save(&p).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(dt)).unwrap();
        }
        // eigene Wahl: das unscharfe Serienfoto mit 5 Sternen und Pick ✓ (gewinnt trotzdem)
        let chosen = crate::xmp::Labels { rating: 5, pick: crate::xmp::Pick::Accepted, to_delete: false };
        crate::xmp::write_sidecar(&crate::xmp::sidecar_path(&dir, "Serie_2_unscharf"), &chosen).unwrap();
    }

    /// Kalibrierung an echten Fotos (nur lesend): `QUALITY_PROBE=<Ordner> cargo test -p fotocore probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe() {
        let Some(dir) = std::env::var_os("QUALITY_PROBE") else { return };
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg"))).collect();
        files.sort();
        for p in files.iter().take(40) {
            let t = std::time::Instant::now();
            if let Ok(Some((img, focus, _))) = load_for_measure(p) {
                let (m, _) = measure(&img, focus, &[]);
                if let Some((fx, fy)) = focus {
                    let r = img.resize(REF_SIDE, REF_SIDE, image::imageops::FilterType::Triangle).into_luma8();
                    let g = Plane::from_gray(&r).binomial3();
                    let (w, h) = (g.w, g.h);
                    let rc = rect_around(w, h, fx, fy, (w.max(h) / 12).max(48));
                    eprintln!("   Fokus roh {:?} bestes Teilfeld {:?} ganz15 {:?}", dir_widths(&g, rc, 10.0, 7), region_best(&g, rc, 10.0), dir_widths(&g, (0, 0, w, h), 10.0, 15));
                }
                // Ausschnitt am Fokuspunkt (1:1 bei REF_SIDE) zum Ansehen
                if let (Some(out), Some((fx, fy))) = (std::env::var_os("QUALITY_PROBE_OUT"), focus) {
                    let r = img.resize(REF_SIDE, REF_SIDE, image::imageops::FilterType::Triangle);
                    let (w, h) = (r.width() as usize, r.height() as usize);
                    let (x0, y0, x1, y1) = rect_around(w, h, fx, fy, (w.max(h) / 12).max(48));
                    let c = r.crop_imm(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
                    let _ = c.save(Path::new(&out).join(format!("{}-fokus.png", p.file_stem().unwrap().to_string_lossy())));
                    let _ = r.thumbnail(800, 800).save(Path::new(&out).join(format!("{}.jpg", p.file_stem().unwrap().to_string_lossy())));
                }
                eprintln!(
                    "{:<20} {:>5.0} ms  Schärfe {:>3.0} ({:?}) Fokus {:?} max {:>3.0} hi {} lo {} Rauschen {:.1} wackel {:.2}/{}° → {:.0}",
                    p.file_name().unwrap().to_string_lossy(),
                    t.elapsed().as_millis(),
                    m.sharp,
                    m.sharp_src,
                    m.sharp_focus.map(|v| v.round()),
                    m.sharp_max,
                    percent(m.clip_hi),
                    percent(m.clip_lo),
                    m.noise,
                    m.shake,
                    m.shake_dir,
                    m.score
                );
            }
        }
    }
}
