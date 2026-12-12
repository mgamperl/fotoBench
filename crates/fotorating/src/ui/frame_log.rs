//! Frame-Zeit-Protokoll `FOTORATING_FRAME_LOG=1` (nur zum Messen): misst die Abschnitte der
//! Hauptschleife (Laden/`poll`, Leisten, Galerie bzw. Einzelbild, Dialoge, Ladeplanung) und
//! schreibt alle zwei Sekunden Mittel- und Höchstwerte samt Zahl der Textur-Uploads ins Log.
//! Ohne die Variable kostet es nur eine Abfrage je Abschnitt.

use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct FrameLog {
    on: bool,
    /// Beginn des Frames und Zeitpunkt der letzten Marke
    start: Option<Instant>,
    last: Option<Instant>,
    /// Abschnitte des laufenden Fensters: (Name, Summe, Höchstwert)
    sums: Vec<(&'static str, Duration, Duration)>,
    frames: u32,
    window: Option<Instant>,
    total_sum: Duration,
    total_max: Duration,
    /// Textur-Uploads im laufenden Fenster und im höchsten Frame
    pub uploads: u32,
    uploads_frame: u32,
    uploads_max: u32,
    /// Dauer des zuletzt fertigen Frames (für Hooks)
    pub last_total: Duration,
    /// CPU-Zeit des vorigen Frames laut eframe (mit Tessellieren und Zeichnen)
    cpu_sum: f32,
    cpu_max: f32,
    renderer_logged: bool,
}

impl FrameLog {
    pub(super) fn from_env() -> FrameLog {
        FrameLog { on: std::env::var_os("FOTORATING_FRAME_LOG").is_some(), ..Default::default() }
    }

    /// Einmal: welcher OpenGL-Treiber zeichnet (Hardware oder Software-GL)?
    pub(super) fn log_renderer(&mut self, frame: &eframe::Frame) {
        if !self.on || self.renderer_logged {
            return;
        }
        self.renderer_logged = true;
        if let Some(gl) = frame.gl() {
            use eframe::glow::HasContext as _;
            // SAFETY: nur Abfragen von Zeichenketten im Kontext des UI-Threads
            let (vendor, renderer, version) = unsafe { (gl.get_parameter_string(eframe::glow::VENDOR), gl.get_parameter_string(eframe::glow::RENDERER), gl.get_parameter_string(eframe::glow::VERSION)) };
            log::info!("OpenGL: {vendor} / {renderer} / {version}");
        }
    }

    pub(super) fn begin(&mut self, cpu: Option<f32>) {
        let cpu = cpu.unwrap_or(0.0);
        self.cpu_sum += cpu;
        self.cpu_max = self.cpu_max.max(cpu);
        let now = Instant::now();
        self.start = Some(now);
        self.last = Some(now);
        self.window.get_or_insert(now);
    }

    /// Schließt den Abschnitt `name` ab (Zeit seit der letzten Marke).
    pub(super) fn mark(&mut self, name: &'static str) {
        if !self.on {
            return;
        }
        let now = Instant::now();
        let d = self.last.map(|l| now - l).unwrap_or_default();
        self.last = Some(now);
        match self.sums.iter_mut().find(|(n, _, _)| *n == name) {
            Some(s) => {
                s.1 += d;
                s.2 = s.2.max(d);
            }
            None => self.sums.push((name, d, d)),
        }
    }

    /// Ein Textur-Upload (neue Vorschau im UI-Thread).
    pub(super) fn upload(&mut self) {
        self.uploads += 1;
        self.uploads_frame += 1;
    }

    pub(super) fn end(&mut self) {
        let Some(start) = self.start.take() else { return };
        let total = start.elapsed();
        self.last_total = total;
        self.uploads_max = self.uploads_max.max(self.uploads_frame);
        self.uploads_frame = 0;
        if !self.on {
            return;
        }
        self.frames += 1;
        self.total_sum += total;
        self.total_max = self.total_max.max(total);
        let Some(w) = self.window else { return };
        let span = w.elapsed();
        if span < Duration::from_secs(2) {
            return;
        }
        let n = self.frames.max(1);
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let parts: Vec<String> = self.sums.iter().map(|(name, s, m)| format!("{name} {:.1}/{:.1}", ms(*s) / n as f64, ms(*m))).collect();
        log::info!(
            "Frames: {} in {:.1} s ({:.0}/s), App::ui {:.1} ms Mittel / {:.1} ms max, CPU je Frame (eframe) {:.1}/{:.1} ms; Abschnitte Mittel/max ms: {}; Textur-Uploads {} (max {} je Frame)",
            self.frames,
            span.as_secs_f64(),
            self.frames as f64 / span.as_secs_f64(),
            ms(self.total_sum) / n as f64,
            ms(self.total_max),
            self.cpu_sum * 1000.0 / n as f32,
            self.cpu_max * 1000.0,
            parts.join(", "),
            self.uploads,
            self.uploads_max
        );
        *self = FrameLog { on: true, renderer_logged: true, ..Default::default() };
    }
}
