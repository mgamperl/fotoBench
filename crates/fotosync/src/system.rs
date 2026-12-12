//! Betriebssystem-Hilfsfunktionen: Benachrichtigungen, Autostart, Einzelinstanz.
//! Windows über WinRT/Registry/Win32, macOS und Linux über Bordmittel
//! (`osascript`/`notify-send`, LaunchAgent/XDG-Autostart, Sperrdatei).

use anyhow::Result;

use crate::config::APP_NAME;

#[cfg(not(windows))]
pub fn notify(title: &str, text: &str) {
    let title = format!("{APP_NAME}: {title}");
    #[cfg(target_os = "macos")]
    let res = {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        std::process::Command::new("osascript")
            .arg("-e")
            .arg(format!("display notification \"{}\" with title \"{}\"", esc(text), esc(&title)))
            .spawn()
    };
    #[cfg(not(target_os = "macos"))]
    let res = std::process::Command::new("notify-send").arg(&title).arg(text).spawn();
    if let Err(e) = res {
        log::warn!("Benachrichtigung fehlgeschlagen: {e}");
    }
}

#[cfg(windows)]
pub fn notify(title: &str, text: &str) {
    use tauri_winrt_notification::Toast;
    let res = Toast::new(Toast::POWERSHELL_APP_ID).title(&format!("{APP_NAME}: {title}")).text1(text).show();
    if let Err(e) = res {
        log::warn!("Benachrichtigung fehlgeschlagen: {e}");
    }
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Autostart-Datei: macOS LaunchAgent, Linux XDG-Autostart.
#[cfg(not(windows))]
fn autostart_file() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).ok_or_else(|| anyhow::anyhow!("HOME nicht gesetzt"))?;
    #[cfg(target_os = "macos")]
    return Ok(home.join("Library/LaunchAgents/de.fotosync.plist"));
    #[cfg(not(target_os = "macos"))]
    {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".config"));
        Ok(config.join("autostart/fotosync.desktop"))
    }
}

/// Trägt das Programm in den Autostart ein oder entfernt es.
#[cfg(not(windows))]
pub fn set_autostart(enabled: bool) -> Result<()> {
    let file = autostart_file()?;
    if !enabled {
        match std::fs::remove_file(&file) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    let exe = std::env::current_exe()?.display().to_string();
    #[cfg(target_os = "macos")]
    let text = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n<key>Label</key><string>de.fotosync</string>\n\
         <key>ProgramArguments</key><array><string>{exe}</string></array>\n<key>RunAtLoad</key><true/>\n</dict></plist>\n"
    );
    #[cfg(not(target_os = "macos"))]
    let text = format!("[Desktop Entry]\nType=Application\nName={APP_NAME}\nExec=\"{exe}\"\nX-GNOME-Autostart-enabled=true\n");
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, text)?;
    Ok(())
}

/// Trägt das Programm in den Autostart ein oder entfernt es.
#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    let (key, _) = winreg::RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    if enabled {
        let exe = std::env::current_exe()?;
        key.set_value(APP_NAME, &format!("\"{}\"", exe.display()))?;
    } else {
        match key.delete_value(APP_NAME) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Gibt `false` zurück, wenn bereits eine Instanz läuft. Die Sperre (Datei
/// `fotosync.lock` im Konfigurationsordner) bleibt bis zum Prozessende bestehen.
#[cfg(not(windows))]
pub fn single_instance() -> bool {
    let path = crate::config::app_dir().join("fotosync.lock");
    let _ = std::fs::create_dir_all(crate::config::app_dir());
    match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path) {
        Ok(f) => match f.try_lock() {
            Ok(()) => {
                std::mem::forget(f);
                true
            }
            Err(_) => false,
        },
        // Sperrdatei nicht anlegbar: lieber starten als gar nicht
        Err(_) => true,
    }
}

/// Gibt `false` zurück, wenn bereits eine Instanz läuft. Der Mutex bleibt bis
/// zum Prozessende bestehen.
#[cfg(windows)]
pub fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    // Testmodus: eigene Sperre, damit er neben dem echten Dienst laufen kann
    let name = if fotocore::testmode::active() { "Local\\fotoSync.single-instance.test" } else { "Local\\fotoSync.single-instance" };
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            return false;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Griff schließen, sonst bliebe der Mutex auch nach dem Ende der anderen
            // Instanz bestehen (wichtig für den Neustart nach einem Update)
            CloseHandle(h);
            return false;
        }
        true
    }
}

/// Arbeitsbereich des Hauptbildschirms – unter macOS/Linux nicht ermittelt (Annahme Full HD).
#[cfg(not(windows))]
pub fn work_area() -> (i32, i32, i32, i32) {
    (0, 0, 1920, 1040)
}

/// Arbeitsbereich des Hauptbildschirms (ohne Taskleiste): (links, oben, rechts, unten).
#[cfg(windows)]
pub fn work_area() -> (i32, i32, i32, i32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA};
    let mut r = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut _ as *mut _, 0) };
    (r.left, r.top, r.right, r.bottom)
}

pub fn open_path(path: &std::path::Path) {
    if let Err(e) = fotocore::os::open(path) {
        log::warn!("{e:#}");
    }
}

pub use fotocore::backup_state::format_bytes;

/// Holt ein bereits offenes Fenster nach vorne – unter macOS/Linux nicht möglich.
#[cfg(not(windows))]
pub fn focus_existing(_title: &str) -> bool {
    false
}

/// Holt ein bereits offenes Fenster mit diesem Titel nach vorne. `true`, wenn gefunden.
#[cfg(windows)]
pub fn focus_existing(title: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), wide.as_ptr());
        if hwnd.is_null() {
            return false;
        }
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
        true
    }
}
