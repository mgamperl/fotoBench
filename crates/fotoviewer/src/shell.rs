//! Windows-Shell: Papierkorb, Drucken, Explorer, Registrierung als Bildbetrachter.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fotocore::tr;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Verschiebt Dateien in den Papierkorb (ohne Rückfrage, rückgängig machbar).
pub fn trash(files: &[PathBuf]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    // doppelt nullterminierte Liste
    let mut from: Vec<u16> = Vec::new();
    for f in files {
        let abs = std::path::absolute(f).unwrap_or_else(|_| f.clone());
        from.extend(abs.as_os_str().encode_wide_vec());
        from.push(0);
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        bail!("Papierkorb: Fehler 0x{rc:X}");
    }
    if op.fAnyOperationsAborted.as_bool() {
        bail!("Löschen abgebrochen");
    }
    Ok(())
}

trait EncodeWide {
    fn encode_wide_vec(&self) -> Vec<u16>;
}
impl EncodeWide for std::ffi::OsStr {
    fn encode_wide_vec(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

fn shell_execute(verb: &str, file: &str, params: Option<&str>) -> Result<()> {
    let verb = HSTRING::from(verb);
    let file = HSTRING::from(file);
    let params = params.map(HSTRING::from);
    let r = unsafe {
        ShellExecuteW(
            None,
            &verb,
            &file,
            params.as_ref().map(|p| PCWSTR(p.as_ptr())).unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = r.0 as isize;
    if code <= 32 {
        bail!("ShellExecute „{verb}“ fehlgeschlagen (Code {code})");
    }
    Ok(())
}

/// Öffnet den Windows-Druckassistenten für die Datei (Shell-Verb `print`).
pub fn print(path: &Path) -> Result<()> {
    shell_execute("print", &path.to_string_lossy(), None)
}

/// Öffnet die Datei mit dem Standardprogramm von Windows.
pub fn open_default(path: &Path) -> Result<()> {
    shell_execute("open", &path.to_string_lossy(), None)
}

/// Zeigt die Datei markiert im Explorer.
pub fn reveal(path: &Path) {
    let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", path.display())).spawn();
}

// ---------------------------------------------------------------------------
// Registrierung
// ---------------------------------------------------------------------------

pub const APP_NAME: &str = "fotoViewer";
const PROGID: &str = "fotoViewer.Bild";
/// Shell-Erweiterungspunkte (IThumbnailProvider / IPreviewHandler) …
const THUMBNAIL_HANDLER: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
const PREVIEW_HANDLER: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
/// … und Windows' Foto-Handler dafür (wie bei `SystemFileAssociations\image`).
const PHOTO_THUMBNAIL_PROVIDER: &str = "{C7657C4A-9F68-40fa-A4DF-96BC08EB3551}";
const PHOTO_PREVIEW_HANDLER: &str = "{FFE2A43C-56B9-4bf5-9A79-CC6D4285608A}";

/// Trägt fotoViewer unter HKCU als Bildbetrachter ein (ProgID, Capabilities,
/// RegisteredApplications, „Öffnen mit“). Das Standardprogramm selbst kann
/// unter Windows 11 nur der Nutzer in den Einstellungen festlegen.
pub fn register() -> Result<()> {
    let exe = std::env::current_exe().context("Programmpfad")?;
    register_at("Software", &exe.display().to_string())?;
    notify_assoc_changed();
    Ok(())
}

pub fn unregister() -> Result<()> {
    unregister_at("Software");
    notify_assoc_changed();
    Ok(())
}

/// `root` ist normalerweise `Software` (unter HKCU); Tests nutzen einen eigenen Zweig.
fn register_at(root: &str, exe: &str) -> Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let open_cmd = format!("\"{exe}\" \"%1\"");
    let icon = format!("\"{exe}\",0");
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    let (prog, _) = hkcu.create_subkey(format!(r"{root}\Classes\{PROGID}"))?;
    // Anzeigenamen in der Sprache zum Zeitpunkt der Registrierung (Schlüssel/ProgID bleiben fest)
    let type_name = tr!("Bild (fotoViewer)");
    prog.set_value("", &type_name)?;
    prog.set_value("FriendlyTypeName", &type_name)?;
    prog.create_subkey("DefaultIcon")?.0.set_value("", &icon)?;
    // Vorschaubilder und Vorschaufenster im Explorer: Ohne diese Einträge an der ProgID
    // zeigt der Explorer für Dateien, deren Standard-App fotoViewer ist, nur das
    // Programmsymbol. Genutzt werden Windows' eigene Foto-Handler (WIC-Codecs).
    prog.create_subkey(format!(r"ShellEx\{THUMBNAIL_HANDLER}"))?.0.set_value("", &PHOTO_THUMBNAIL_PROVIDER)?;
    prog.create_subkey(format!(r"ShellEx\{PREVIEW_HANDLER}"))?.0.set_value("", &PHOTO_PREVIEW_HANDLER)?;
    prog.create_subkey(r"shell\open")?.0.set_value("FriendlyAppName", &APP_NAME)?;
    prog.create_subkey(r"shell\open\command")?.0.set_value("", &open_cmd)?;

    let (app, _) = hkcu.create_subkey(format!(r"{root}\Classes\Applications\fotoviewer.exe"))?;
    app.set_value("FriendlyAppName", &APP_NAME)?;
    app.create_subkey(r"shell\open\command")?.0.set_value("", &open_cmd)?;
    let (types, _) = app.create_subkey("SupportedTypes")?;

    let caps_path = format!(r"{root}\fotoViewer\Capabilities");
    let (caps, _) = hkcu.create_subkey(&caps_path)?;
    caps.set_value("ApplicationName", &APP_NAME)?;
    caps.set_value("ApplicationDescription", &tr!("Schneller Bildbetrachter mit RAW+JPG-Gruppierung"))?;
    caps.set_value("ApplicationIcon", &icon)?;
    let (assoc, _) = caps.create_subkey("FileAssociations")?;

    for ext in fotocore::group::all_extensions() {
        let dot = format!(".{ext}");
        assoc.set_value(&dot, &PROGID)?;
        types.set_value(&dot, &"")?;
        hkcu.create_subkey(format!(r"{root}\Classes\{dot}\OpenWithProgids"))?.0.set_value(PROGID, &"")?;
    }
    hkcu.create_subkey(format!(r"{root}\RegisteredApplications"))?.0.set_value(APP_NAME, &caps_path)?;
    Ok(())
}

fn unregister_at(root: &str) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_ALL_ACCESS};
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let _ = hkcu.delete_subkey_all(format!(r"{root}\Classes\{PROGID}"));
    let _ = hkcu.delete_subkey_all(format!(r"{root}\Classes\Applications\fotoviewer.exe"));
    let _ = hkcu.delete_subkey_all(format!(r"{root}\fotoViewer"));
    if let Ok(k) = hkcu.open_subkey_with_flags(format!(r"{root}\RegisteredApplications"), KEY_ALL_ACCESS) {
        let _ = k.delete_value(APP_NAME);
    }
    for ext in fotocore::group::all_extensions() {
        if let Ok(k) = hkcu.open_subkey_with_flags(format!(r"{root}\Classes\.{ext}\OpenWithProgids"), KEY_ALL_ACCESS) {
            let _ = k.delete_value(PROGID);
        }
    }
}

fn notify_assoc_changed() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// Öffnet Einstellungen → Standard-Apps direkt bei fotoViewer.
pub fn open_default_apps_settings() {
    let uri = format!("ms-settings:defaultapps?registeredAppUser={APP_NAME}");
    if shell_execute("open", &uri, None).is_err() {
        let _ = shell_execute("open", "ms-settings:defaultapps", None);
    }
}

/// Meldungsfenster (für --register ohne Konsole).
pub fn message_box(title: &str, text: &str, error: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};
    let flags = MB_OK | if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), flags) };
}

#[cfg(test)]
mod tests {
    /// Legt Testdateien in den echten Papierkorb – daher nur auf Wunsch:
    /// `cargo test -p fotoviewer trash -- --ignored`
    #[test]
    #[ignore]
    fn trash_moves_files() {
        let dir = std::env::temp_dir().join(format!("fotoviewer_trash_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files: Vec<_> = ["T1.RAF", "T1.JPG", "T1.xmp"].iter().map(|f| dir.join(f)).collect();
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        super::trash(&files).unwrap();
        assert!(files.iter().all(|f| !f.exists()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn register_writes_capabilities() {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let root = format!(r"Software\fotoViewerTest{}", std::process::id());
        super::register_at(&root, r"C:\x\fotoviewer.exe").unwrap();
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let caps: String = hkcu.open_subkey(format!(r"{root}\RegisteredApplications")).unwrap().get_value("fotoViewer").unwrap();
        assert_eq!(caps, format!(r"{root}\fotoViewer\Capabilities"));
        let raf: String = hkcu.open_subkey(format!(r"{caps}\FileAssociations")).unwrap().get_value(".raf").unwrap();
        assert_eq!(raf, "fotoViewer.Bild");
        let cmd: String = hkcu.open_subkey(format!(r"{root}\Classes\fotoViewer.Bild\shell\open\command")).unwrap().get_value("").unwrap();
        assert_eq!(cmd, r#""C:\x\fotoviewer.exe" "%1""#);
        let thumb: String = hkcu
            .open_subkey(format!(r"{root}\Classes\fotoViewer.Bild\ShellEx\{}", super::THUMBNAIL_HANDLER))
            .unwrap()
            .get_value("")
            .unwrap();
        assert_eq!(thumb, super::PHOTO_THUMBNAIL_PROVIDER);
        super::unregister_at(&root);
        assert!(hkcu.open_subkey(format!(r"{root}\fotoViewer")).is_err());
        hkcu.delete_subkey_all(&root).unwrap();
    }
}
