//! Videowiedergabe über libvlc (VLC 3.x), zur Laufzeit geladen.
//!
//! fotoViewer und fotoLib haben keine Build-Abhängigkeit von VLC: `libvlc.dll` wird erst beim
//! ersten Abspielen aus der VLC-Installation geladen (Registry `InstallDir`,
//! sonst `Programme\VideoLAN\VLC`, oder `FOTOVIEWER_VLC_DIR`). Fehlt VLC, gibt es
//! eine Fehlermeldung statt eines Absturzes.
//!
//! Die Bilder kommen über die Video-Callbacks (`libvlc_video_set_callbacks`,
//! Format RV32) in einen Ringpuffer und von dort in eine egui-Textur; der Ton
//! läuft direkt über VLC.

use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, bail, Result};
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};

type Ptr = *mut c_void;
type LockCb = unsafe extern "C" fn(Ptr, *mut Ptr) -> Ptr;
type UnlockCb = unsafe extern "C" fn(Ptr, Ptr, *const Ptr);
type DisplayCb = unsafe extern "C" fn(Ptr, Ptr);
type SetupCb = unsafe extern "C" fn(*mut Ptr, *mut c_char, *mut c_uint, *mut c_uint, *mut c_uint, *mut c_uint) -> c_uint;
type CleanupCb = unsafe extern "C" fn(Ptr);

/// Die benötigten libvlc-Funktionen.
struct Api {
    _lib: Lib,
    new: unsafe extern "C" fn(c_int, *const *const c_char) -> Ptr,
    media_new_path: unsafe extern "C" fn(Ptr, *const c_char) -> Ptr,
    media_release: unsafe extern "C" fn(Ptr),
    mp_new_from_media: unsafe extern "C" fn(Ptr) -> Ptr,
    mp_release: unsafe extern "C" fn(Ptr),
    mp_play: unsafe extern "C" fn(Ptr) -> c_int,
    mp_set_pause: unsafe extern "C" fn(Ptr, c_int),
    mp_stop: unsafe extern "C" fn(Ptr),
    mp_get_state: unsafe extern "C" fn(Ptr) -> c_int,
    mp_get_time: unsafe extern "C" fn(Ptr) -> i64,
    mp_set_time: unsafe extern "C" fn(Ptr, i64),
    mp_get_length: unsafe extern "C" fn(Ptr) -> i64,
    mp_next_frame: unsafe extern "C" fn(Ptr),
    take_snapshot: unsafe extern "C" fn(Ptr, c_uint, *const c_char, c_uint, c_uint) -> c_int,
    audio_get_volume: unsafe extern "C" fn(Ptr) -> c_int,
    audio_set_volume: unsafe extern "C" fn(Ptr, c_int) -> c_int,
    audio_get_mute: unsafe extern "C" fn(Ptr) -> c_int,
    audio_set_mute: unsafe extern "C" fn(Ptr, c_int),
    video_set_callbacks: unsafe extern "C" fn(Ptr, Option<LockCb>, Option<UnlockCb>, Option<DisplayCb>, Ptr),
    video_set_format_callbacks: unsafe extern "C" fn(Ptr, Option<SetupCb>, Option<CleanupCb>),
}

struct Vlc {
    api: Api,
    instance: Ptr,
    #[allow(dead_code)]
    version: String,
}

// libvlc-Instanzen sind threadsicher.
unsafe impl Send for Vlc {}
unsafe impl Sync for Vlc {}

static VLC: OnceLock<Result<Vlc, String>> = OnceLock::new();

#[cfg(windows)]
type Lib = libloading::os::windows::Library;
#[cfg(not(windows))]
type Lib = libloading::Library;

/// Dateiname der libvlc-Bibliothek.
const LIB_NAME: &str = if cfg!(windows) {
    "libvlc.dll"
} else if cfg!(target_os = "macos") {
    "libvlc.dylib"
} else {
    "libvlc.so.5"
};

/// VLC-Installationsordner bzw. Ordner mit der libvlc-Bibliothek (Windows `libvlc.dll`,
/// macOS `VLC.app/Contents/MacOS/lib/libvlc.dylib`, Linux `libvlc.so.5` vom Paket `libvlc5`).
pub fn vlc_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("FOTOVIEWER_VLC_DIR") {
        candidates.push(d.into());
    }
    #[cfg(target_os = "macos")]
    candidates.push(PathBuf::from("/Applications/VLC.app/Contents/MacOS/lib"));
    #[cfg(all(unix, not(target_os = "macos")))]
    for d in ["/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/lib64", "/usr/lib", "/usr/local/lib"] {
        candidates.push(PathBuf::from(d));
    }
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
        for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
            if let Ok(k) = winreg::RegKey::predef(root).open_subkey_with_flags(r"SOFTWARE\VideoLAN\VLC", KEY_READ | KEY_WOW64_64KEY) {
                if let Ok(dir) = k.get_value::<String, _>("InstallDir") {
                    candidates.push(dir.into());
                }
            }
        }
    }
    #[cfg(windows)]
    for var in ["ProgramW6432", "ProgramFiles"] {
        if let Some(pf) = std::env::var_os(var) {
            candidates.push(PathBuf::from(pf).join(r"VideoLAN\VLC"));
        }
    }
    candidates.into_iter().find(|d| d.join(LIB_NAME).is_file())
}

/// VLC-Programm zum Öffnen im externen Player.
pub fn vlc_exe() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        vlc_dir().map(|d| d.join("vlc.exe")).filter(|p| p.is_file())
    }
    #[cfg(target_os = "macos")]
    {
        Some(PathBuf::from("/Applications/VLC.app/Contents/MacOS/VLC")).filter(|p| p.is_file())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("vlc")).find(|p| p.is_file()))
    }
}

fn load() -> Result<Vlc> {
    // häufigster Fall, steht so in der Oberfläche (die übrigen technischen Meldungen bleiben deutsch)
    let dir = vlc_dir().ok_or_else(|| anyhow!("{}", fotocore::tr!("VLC ist nicht installiert ({lib} nicht gefunden).", lib = LIB_NAME)))?;
    let dll = dir.join(LIB_NAME);
    // libvlccore.dll und die Plugins liegen neben libvlc.dll
    #[cfg(windows)]
    let lib = unsafe { libloading::os::windows::Library::load_with_flags(&dll, libloading::os::windows::LOAD_WITH_ALTERED_SEARCH_PATH) }
        .map_err(|e| anyhow!("{} lässt sich nicht laden (32-Bit-VLC?): {e}", dll.display()))?;
    #[cfg(not(windows))]
    let lib = {
        // macOS: libvlc findet seine Plugins nur über VLC_PLUGIN_PATH
        #[cfg(target_os = "macos")]
        if std::env::var_os("VLC_PLUGIN_PATH").is_none() {
            // SAFETY: einmalig beim ersten Laden von libvlc, bevor libvlc Threads startet
            unsafe { std::env::set_var("VLC_PLUGIN_PATH", dir.join("../plugins")) };
        }
        unsafe { libloading::Library::new(&dll) }.map_err(|e| anyhow!("{} lässt sich nicht laden: {e}", dll.display()))?
    };
    macro_rules! sym {
        ($name:literal) => {
            unsafe { *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| anyhow!("libvlc: {} fehlt: {e}", $name))? }
        };
    }
    let get_version: unsafe extern "C" fn() -> *const c_char = sym!("libvlc_get_version");
    let api = Api {
        new: sym!("libvlc_new"),
        media_new_path: sym!("libvlc_media_new_path"),
        media_release: sym!("libvlc_media_release"),
        mp_new_from_media: sym!("libvlc_media_player_new_from_media"),
        mp_release: sym!("libvlc_media_player_release"),
        mp_play: sym!("libvlc_media_player_play"),
        mp_set_pause: sym!("libvlc_media_player_set_pause"),
        mp_stop: sym!("libvlc_media_player_stop"),
        mp_get_state: sym!("libvlc_media_player_get_state"),
        mp_get_time: sym!("libvlc_media_player_get_time"),
        mp_set_time: sym!("libvlc_media_player_set_time"),
        mp_get_length: sym!("libvlc_media_player_get_length"),
        mp_next_frame: sym!("libvlc_media_player_next_frame"),
        take_snapshot: sym!("libvlc_video_take_snapshot"),
        audio_get_volume: sym!("libvlc_audio_get_volume"),
        audio_set_volume: sym!("libvlc_audio_set_volume"),
        audio_get_mute: sym!("libvlc_audio_get_mute"),
        audio_set_mute: sym!("libvlc_audio_set_mute"),
        video_set_callbacks: sym!("libvlc_video_set_callbacks"),
        video_set_format_callbacks: sym!("libvlc_video_set_format_callbacks"),
        _lib: lib,
    };
    let version = unsafe {
        let v = get_version();
        if v.is_null() { String::new() } else { std::ffi::CStr::from_ptr(v).to_string_lossy().to_string() }
    };
    if !version.starts_with('3') {
        bail!("VLC {version} wird nicht unterstützt (benötigt VLC 3.x).");
    }
    let args: Vec<CString> = ["--quiet", "--no-video-title-show", "--no-osd", "--no-snapshot-preview", "--snapshot-format=jpg", "--swscale-mode=0"]
        .iter()
        .map(|a| CString::new(*a).unwrap())
        .collect();
    let argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let instance = unsafe { (api.new)(argv.len() as c_int, argv.as_ptr()) };
    if instance.is_null() {
        bail!("libvlc konnte nicht gestartet werden.");
    }
    // Instanz und Bibliothek bleiben bis zum Programmende geladen.
    Ok(Vlc { api, instance, version })
}

fn vlc() -> Result<&'static Vlc, String> {
    VLC.get_or_init(|| load().map_err(|e| format!("{e:#}"))).as_ref().map_err(Clone::clone)
}

/// Lädt libvlc im Hintergrund vor (das erste Laden dauert etwas).
pub fn prewarm() {
    if VLC.get().is_none() {
        std::thread::spawn(|| {
            let _ = vlc();
        });
    }
}

/// VLC-Version, falls schon geladen.
#[allow(dead_code)]
pub fn loaded_version() -> Option<&'static str> {
    VLC.get()?.as_ref().ok().map(|v| v.version.as_str())
}

// ---------------------------------------------------------------------------
// Bildübergabe
// ---------------------------------------------------------------------------

/// Anzahl Puffer im Ring (gegen Zerreißen, wenn VLC schon das nächste Bild dekodiert).
const BUFFERS: usize = 4;

/// Mit VLC geteilter Zustand (`opaque` der Callbacks).
struct Shared {
    ctx: egui::Context,
    /// längste Kante, auf die VLC herunterskaliert
    max_edge: u32,
    size: Mutex<[usize; 2]>,
    bufs: Mutex<Vec<Box<[u8]>>>,
    next: AtomicUsize,
    frame: Mutex<Option<ColorImage>>,
    frames: AtomicU32,
}

/// Zielgröße: höchstens `max_edge`, gerade Werte.
fn scaled_size(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w, h);
    }
    let f = (max_edge as f64 / w.max(h) as f64).min(1.0);
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(w as f64 * f), even(h as f64 * f))
}

unsafe extern "C" fn cb_setup(opaque: *mut Ptr, chroma: *mut c_char, width: *mut c_uint, height: *mut c_uint, pitches: *mut c_uint, lines: *mut c_uint) -> c_uint {
    unsafe {
        let shared = &*(*opaque as *const Shared);
        let (w, h) = scaled_size(*width, *height, shared.max_edge);
        if w == 0 || h == 0 {
            return 0;
        }
        std::ptr::copy_nonoverlapping(b"RV32".as_ptr().cast::<c_char>(), chroma, 4);
        *width = w;
        *height = h;
        *pitches = w * 4;
        *lines = h;
        let len = w as usize * h as usize * 4;
        *shared.bufs.lock().unwrap() = (0..BUFFERS).map(|_| vec![0u8; len].into_boxed_slice()).collect();
        *shared.size.lock().unwrap() = [w as usize, h as usize];
        BUFFERS as c_uint
    }
}

unsafe extern "C" fn cb_cleanup(opaque: Ptr) {
    let shared = unsafe { &*(opaque as *const Shared) };
    shared.bufs.lock().unwrap().clear();
}

unsafe extern "C" fn cb_lock(opaque: Ptr, planes: *mut Ptr) -> Ptr {
    unsafe {
        let shared = &*(opaque as *const Shared);
        let i = shared.next.fetch_add(1, Ordering::Relaxed) % BUFFERS;
        let mut bufs = shared.bufs.lock().unwrap();
        // Die Puffer werden nur in setup/cleanup ersetzt – der Zeiger bleibt gültig.
        *planes = bufs.get_mut(i).map(|b| b.as_mut_ptr().cast()).unwrap_or(std::ptr::null_mut());
        (i + 1) as Ptr
    }
}

unsafe extern "C" fn cb_unlock(_opaque: Ptr, _picture: Ptr, _planes: *const Ptr) {}

unsafe extern "C" fn cb_display(opaque: Ptr, picture: Ptr) {
    let shared = unsafe { &*(opaque as *const Shared) };
    let i = (picture as usize).wrapping_sub(1);
    let size = *shared.size.lock().unwrap();
    let img = {
        let bufs = shared.bufs.lock().unwrap();
        let Some(buf) = bufs.get(i) else { return };
        if buf.len() != size[0] * size[1] * 4 {
            return;
        }
        // RV32 = B, G, R, X
        let pixels: Vec<Color32> = buf.chunks_exact(4).map(|p| Color32::from_rgb(p[2], p[1], p[0])).collect();
        ColorImage::new(size, pixels)
    };
    *shared.frame.lock().unwrap() = Some(img);
    shared.frames.fetch_add(1, Ordering::Relaxed);
    shared.ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Player
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Opening,
    Playing,
    Paused,
    Stopped,
    Ended,
    Error,
}

pub struct Player {
    pub path: PathBuf,
    mp: Ptr,
    shared: *const Shared,
    tex: Option<TextureHandle>,
    /// Sprungziel, bis die Wiedergabe läuft (vorher ignoriert VLC set_time)
    pending_seek: Option<i64>,
    volume: c_int,
    muted: bool,
    /// beim Freigeben nicht auf das Stoppen warten
    background_drop: bool,
}

impl Player {
    /// Öffnet ein Video und startet die Wiedergabe.
    pub fn open(path: &Path, ctx: &egui::Context, max_edge: u32, volume: u32, muted: bool) -> Result<Player, String> {
        let vlc = vlc()?;
        let api = &vlc.api;
        let cpath = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        unsafe {
            let media = (api.media_new_path)(vlc.instance, cpath.as_ptr());
            if media.is_null() {
                return Err(fotocore::tr!("VLC kann die Datei nicht öffnen.").into());
            }
            let mp = (api.mp_new_from_media)(media);
            (api.media_release)(media);
            if mp.is_null() {
                return Err(fotocore::tr!("VLC: Player konnte nicht erzeugt werden.").into());
            }
            let shared = Arc::into_raw(Arc::new(Shared {
                ctx: ctx.clone(),
                max_edge: max_edge.clamp(320, 4096),
                size: Mutex::new([0, 0]),
                bufs: Mutex::new(Vec::new()),
                next: AtomicUsize::new(0),
                frame: Mutex::new(None),
                frames: AtomicU32::new(0),
            }));
            (api.video_set_callbacks)(mp, Some(cb_lock), Some(cb_unlock), Some(cb_display), shared as Ptr);
            (api.video_set_format_callbacks)(mp, Some(cb_setup), Some(cb_cleanup));
            let mut p = Player { path: path.to_path_buf(), mp, shared, tex: None, pending_seek: None, volume: volume as c_int, muted, background_drop: true };
            if (api.mp_play)(mp) != 0 {
                return Err(fotocore::tr!("VLC: Wiedergabe konnte nicht gestartet werden.").into());
            }
            p.apply_audio();
            Ok(p)
        }
    }

    fn api(&self) -> &'static Api {
        &VLC.get().unwrap().as_ref().unwrap().api
    }

    fn shared(&self) -> &Shared {
        unsafe { &*self.shared }
    }

    pub fn state(&self) -> State {
        match unsafe { (self.api().mp_get_state)(self.mp) } {
            1 | 2 => State::Opening,
            3 => State::Playing,
            4 => State::Paused,
            5 => State::Stopped,
            6 => State::Ended,
            7 => State::Error,
            _ => State::Idle,
        }
    }

    pub fn is_playing(&self) -> bool {
        matches!(self.state(), State::Playing | State::Opening)
    }

    /// Abspielen/Pause; am Ende von vorn.
    pub fn toggle(&mut self) {
        match self.state() {
            State::Ended | State::Stopped | State::Error => self.restart(None),
            State::Paused => unsafe { (self.api().mp_set_pause)(self.mp, 0) },
            _ => unsafe { (self.api().mp_set_pause)(self.mp, 1) },
        }
    }

    pub fn pause(&mut self) {
        if self.is_playing() {
            unsafe { (self.api().mp_set_pause)(self.mp, 1) };
        }
    }

    fn restart(&mut self, at: Option<i64>) {
        unsafe {
            (self.api().mp_stop)(self.mp);
            (self.api().mp_play)(self.mp);
        }
        self.pending_seek = at.filter(|&t| t > 0);
    }

    /// Aktuelle Position in Sekunden.
    pub fn time(&self) -> f64 {
        if let Some(t) = self.pending_seek {
            return t as f64 / 1000.0;
        }
        (unsafe { (self.api().mp_get_time)(self.mp) }).max(0) as f64 / 1000.0
    }

    /// Länge in Sekunden (bekannt, sobald die Datei geöffnet ist).
    pub fn length(&self) -> Option<f64> {
        let l = unsafe { (self.api().mp_get_length)(self.mp) };
        (l > 0).then(|| l as f64 / 1000.0)
    }

    pub fn seek(&mut self, secs: f64) {
        let ms = (secs.max(0.0) * 1000.0) as i64;
        match self.state() {
            State::Playing | State::Paused => unsafe { (self.api().mp_set_time)(self.mp, ms) },
            State::Ended | State::Stopped | State::Error => self.restart(Some(ms)),
            _ => self.pending_seek = Some(ms),
        }
    }

    /// Ein Bild weiter (hält an; VLC kann nur vorwärts in Einzelbildern).
    pub fn next_frame(&mut self) {
        if matches!(self.state(), State::Playing | State::Paused) {
            unsafe { (self.api().mp_next_frame)(self.mp) };
        }
    }

    /// Speichert das aktuelle Bild in Originalgröße nach `target` – über libvlc immer als PNG,
    /// gleich welche Endung (VLC nimmt dafür das Originalbild, nicht das verkleinerte).
    pub fn snapshot(&self, target: &Path) -> Result<(), String> {
        if !matches!(self.state(), State::Playing | State::Paused) {
            return Err(fotocore::tr!("Das Video läuft nicht – erst abspielen oder anhalten.").to_string());
        }
        let c = CString::new(target.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let rc = unsafe { (self.api().take_snapshot)(self.mp, 0, c.as_ptr(), 0, 0) };
        if rc != 0 || !target.is_file() {
            return Err(fotocore::tr!("VLC konnte das Bild nicht speichern.").to_string());
        }
        Ok(())
    }

    pub fn set_volume(&mut self, volume: u32, muted: bool) {
        self.volume = volume.min(100) as c_int;
        self.muted = muted;
        self.apply_audio();
    }

    /// Lautstärke erst setzen, wenn die Tonausgabe existiert (vorher ignoriert VLC sie).
    fn apply_audio(&mut self) {
        let api = self.api();
        unsafe {
            if (api.audio_get_volume)(self.mp) != self.volume {
                (api.audio_set_volume)(self.mp, self.volume);
            }
            if ((api.audio_get_mute)(self.mp) == 1) != self.muted {
                (api.audio_set_mute)(self.mp, self.muted as c_int);
            }
        }
    }

    /// Pro Frame aufrufen: neues Bild in die Textur, verzögerte Sprünge, Ton.
    pub fn update(&mut self, ctx: &egui::Context) {
        let img = self.shared().frame.lock().unwrap().take();
        if let Some(img) = img {
            match &mut self.tex {
                Some(t) if t.resolution() == img.resolution() => t.set(img, TextureOptions::LINEAR),
                _ => self.tex = Some(ctx.load_texture("video", img, TextureOptions::LINEAR)),
            }
        }
        if self.state() == State::Playing {
            if let Some(ms) = self.pending_seek.take() {
                unsafe { (self.api().mp_set_time)(self.mp, ms) };
            }
            self.apply_audio();
        }
    }

    /// Aktuelles Videobild (fehlt bis zum ersten dekodierten Bild).
    pub fn texture(&self) -> Option<&TextureHandle> {
        self.tex.as_ref()
    }

    /// Stoppt sofort und gibt die Datei frei (z. B. vor dem Löschen).
    pub fn close(mut self) {
        self.background_drop = false;
    }

    /// Anzahl angezeigter Bilder (für Tests/Diagnose).
    #[allow(dead_code)]
    pub fn frames(&self) -> u32 {
        self.shared().frames.load(Ordering::Relaxed)
    }
}

struct SendPtr(Ptr, *const Shared);
unsafe impl Send for SendPtr {}

impl Drop for Player {
    fn drop(&mut self) {
        // Stoppen kann kurz blockieren – im Hintergrund, damit das Blättern flüssig bleibt.
        let p = SendPtr(self.mp, self.shared);
        let api = self.api();
        let release = move || {
            let p = p;
            unsafe {
                (api.mp_stop)(p.0);
                (api.mp_release)(p.0);
                // erst nach dem Freigeben des Players ruft VLC keine Callbacks mehr auf
                drop(Arc::from_raw(p.1));
            }
        };
        if self.background_drop {
            std::thread::spawn(release);
        } else {
            release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_keeps_aspect_and_even_sizes() {
        assert_eq!(scaled_size(1920, 1080, 2560), (1920, 1080));
        assert_eq!(scaled_size(3840, 2160, 1920), (1920, 1080));
        assert_eq!(scaled_size(6240, 4160, 2560), (2560, 1706));
        let (w, h) = scaled_size(1081, 1921, 1000);
        assert!(w % 2 == 0 && h % 2 == 0 && h <= 1000);
    }

    #[test]
    fn missing_vlc_dir_is_no_crash() {
        // darf nie panisch werden, auch wenn VLC fehlt
        let _ = vlc_dir();
        let _ = vlc_exe();
    }

    /// Spielt ein Video ein paar Sekunden ohne Fenster ab und prüft, dass Bilder ankommen:
    /// `FOTOVIEWER_TEST_VIDEO=<datei.mov> cargo test -p fotovideo vlc_plays -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn vlc_plays() {
        let Some(p) = std::env::var_os("FOTOVIEWER_TEST_VIDEO") else { return };
        let ctx = egui::Context::default();
        let mut player = Player::open(Path::new(&p), &ctx, 1280, 0, true).expect("VLC");
        std::thread::sleep(std::time::Duration::from_secs(3));
        player.update(&ctx);
        println!("VLC {:?}, Zustand {:?}, {} Bilder, Zeit {:.1}/{:?}", loaded_version(), player.state(), player.frames(), player.time(), player.length());
        assert!(player.frames() > 10);
        let size = player.texture().unwrap().resolution();
        assert!(size[0].max(size[1]) <= 1280);
        player.toggle();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(player.state(), State::Paused);
        // Einzelbild weiter und Schnappschuss in Originalgröße
        // In der Pause zeigt VLC dasselbe Bild immer wieder an: am Inhalt prüfen
        let shown = |p: &Player| -> u64 {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            p.shared().frame.lock().unwrap().as_ref().map(|i| i.pixels().iter().map(|c| c.to_array()).collect::<Vec<_>>()).hash(&mut h);
            h.finish()
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        let still = shown(&player);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(shown(&player), still, "Pause: Bild bleibt");
        let mut seen = vec![still];
        for _ in 0..3 {
            player.next_frame();
            std::thread::sleep(std::time::Duration::from_millis(300));
            let h = shown(&player);
            assert!(!seen.contains(&h), "Einzelbild zeigt ein neues Bild");
            seen.push(h);
            assert_eq!(player.state(), State::Paused);
        }
        assert_eq!(player.state(), State::Paused);
        // VLC schreibt über libvlc immer PNG, in Originalgröße (nicht die verkleinerte Anzeige)
        let shot = std::env::temp_dir().join("fotovideo-snapshot-test.png");
        let _ = std::fs::remove_file(&shot);
        player.snapshot(&shot).expect("Schnappschuss");
        let (w, h) = image::image_dimensions(&shot).expect("PNG");
        println!("Schnappschuss {w} × {h}");
        assert!(w.max(h) > 1280, "Originalgröße");
        let _ = std::fs::remove_file(&shot);
    }
}
