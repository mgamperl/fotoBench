//! USB-Verbindung zur Kamera über Windows Portable Devices: Windows hat die Kamera schon als
//! MTP-Gerät offen, also gehen die PTP-Befehle durch dessen Erweiterungs-Schnittstelle
//! (`WPD_COMMAND_MTP_EXT_…`). So braucht es keinen eigenen Treiber.
//!
//! [`open`] und die Verbindung gehören in denselben Hintergrund-Thread (COM).

use anyhow::{Context, Result, bail};
use fotocore::tr;
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::Variant::VT_UI4;
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::camera::{Link, LinkError};

const GET_DEVICE_PROP_VALUE: u32 = 0x1015;
const SET_DEVICE_PROP_VALUE: u32 = 0x1016;
const RESPONSE_OK: u32 = 0x2001;
/// Längste Antwort, die eine der Eigenschaften haben kann (PTP-Zeichenkette: 511 Byte)
const MAX_DATA: usize = 4096;

/// COM für die Dauer der Verbindung (als letztes Feld zuletzt freigegeben).
struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

pub struct Camera {
    device: IPortableDevice,
    model: String,
    _com: Com,
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.Close();
        }
    }
}

/// Erste angeschlossene Fujifilm-Kamera öffnen.
pub fn open() -> Result<Camera> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().context("COM starten")?;
        let com = Com;
        let manager: IPortableDeviceManager = CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER).context("Windows Portable Devices")?;
        let Some(id) = fuji_device(&manager)? else {
            bail!("{}", tr!("Keine Fujifilm-Kamera gefunden. Kamera einschalten, mit einem USB-Datenkabel anschließen und im Kameramenü den Verbindungsmodus „USB RAW-KONV./BACKUP-WIEDERH.“ wählen."));
        };
        let id = HSTRING::from(id);
        let model = friendly_name(&manager, &id);
        let info = values()?;
        info.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("fujiSims"))?;
        info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)?;
        info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)?;
        info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)?;
        // SECURITY_IMPERSONATION, wie es die Treiber erwarten
        info.SetUnsignedIntegerValue(&WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, 2 << 16)?;
        let device: IPortableDevice = CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)?;
        device.Open(&id, &info).context(tr!("Die Kamera lässt sich nicht öffnen. Benutzt sie gerade ein anderes Programm (z. B. X RAW Studio)?"))?;
        log::info!("Kamera „{model}“ geöffnet");
        Ok(Camera { device, model, _com: com })
    }
}

fn values() -> windows::core::Result<IPortableDeviceValues> {
    unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
}

/// Text übernehmen und den von COM angelegten Speicher freigeben.
unsafe fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

unsafe fn fuji_device(m: &IPortableDeviceManager) -> Result<Option<String>> {
    unsafe {
        let _ = m.RefreshDeviceList();
        let mut n = 0u32;
        m.GetDevices(std::ptr::null_mut(), &mut n)?;
        if n == 0 {
            return Ok(None);
        }
        let mut ids = vec![PWSTR::null(); n as usize];
        m.GetDevices(ids.as_mut_ptr(), &mut n)?;
        let ids: Vec<String> = ids.into_iter().map(|p| take(p)).collect();
        // USB-Herstellerkennung von Fujifilm
        Ok(ids.into_iter().find(|i| i.to_ascii_lowercase().contains("vid_04cb")))
    }
}

unsafe fn friendly_name(m: &IPortableDeviceManager, id: &HSTRING) -> String {
    let read = |description: bool| -> Option<String> {
        let mut buf = [0u16; 256];
        let mut n = buf.len() as u32;
        let p = PWSTR(buf.as_mut_ptr());
        let id = PCWSTR(id.as_ptr());
        unsafe { if description { m.GetDeviceDescription(id, p, &mut n) } else { m.GetDeviceFriendlyName(id, p, &mut n) } }.ok()?;
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]).trim().to_string()).filter(|s| !s.is_empty())
    };
    read(false).or_else(|| read(true)).unwrap_or_else(|| "Fujifilm".into())
}

fn uint(v: u32) -> PROPVARIANT {
    PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 { vt: VT_UI4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: PROPVARIANT_0_0_0 { ulVal: v } }),
        },
    }
}

impl Camera {
    fn send(&self, command: &PROPERTYKEY, fill: impl FnOnce(&IPortableDeviceValues) -> windows::core::Result<()>) -> Result<IPortableDeviceValues> {
        unsafe {
            let p = values()?;
            p.SetGuidValue(&WPD_PROPERTY_COMMON_COMMAND_CATEGORY, &command.fmtid)?;
            p.SetUnsignedIntegerValue(&WPD_PROPERTY_COMMON_COMMAND_ID, command.pid)?;
            fill(&p)?;
            let r = self.device.SendCommand(0, &p).context(tr!("Verbindung zur Kamera gestört"))?;
            // Das Ergebnis des Treibers steht getrennt vom Aufruf in der Antwort
            r.GetErrorValue(&WPD_PROPERTY_COMMON_HRESULT)?.ok().context(tr!("Verbindung zur Kamera gestört"))?;
            Ok(r)
        }
    }

    fn operation(p: &IPortableDeviceValues, code: u32, prop: u16) -> windows::core::Result<()> {
        unsafe {
            let params: IPortableDevicePropVariantCollection = CoCreateInstance(&PortableDevicePropVariantCollection, None, CLSCTX_INPROC_SERVER)?;
            params.Add(&uint(prop.into()))?;
            p.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPERATION_CODE, code)?;
            p.SetIPortableDevicePropVariantCollectionValue(&WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS, &params)
        }
    }

    /// Übertragung abschließen und den Antwortcode der Kamera holen. Muss nach jedem Beginn
    /// laufen, sonst nimmt der Treiber keinen weiteren Befehl an.
    fn finish(&self, context: &HSTRING) -> Result<u32> {
        let r = self.send(&WPD_COMMAND_MTP_EXT_END_DATA_TRANSFER, |p| unsafe { p.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, context) })?;
        Ok(unsafe { r.GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_CODE)? })
    }

    fn read(&self, prop: u16) -> Result<(u32, Vec<u8>)> {
        let r = self.send(&WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_READ, |p| Self::operation(p, GET_DEVICE_PROP_VALUE, prop))?;
        let context = HSTRING::from(unsafe { take(r.GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)?) });
        // Je nach Treiber 32 oder 64 Bit
        let total = unsafe {
            r.GetUnsignedLargeIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE)
                .or_else(|_| r.GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE).map(u64::from))
                .unwrap_or(0)
        };
        let data = if total == 0 { Ok(Vec::new()) } else { self.read_data(&context, (total as usize).min(MAX_DATA)) };
        let code = self.finish(&context)?;
        Ok((code, data?))
    }

    fn read_data(&self, context: &HSTRING, total: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while out.len() < total {
            let want = total - out.len();
            let r = self.send(&WPD_COMMAND_MTP_EXT_READ_DATA, |p| unsafe {
                p.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, context)?;
                p.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_READ, want as u32)?;
                p.SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &vec![0u8; want])
            })?;
            unsafe {
                let read = r.GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_READ)? as usize;
                let (mut p, mut n) = (std::ptr::null_mut::<u8>(), 0u32);
                r.GetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &mut p, &mut n)?;
                let n = (n as usize).min(read);
                if !p.is_null() {
                    out.extend_from_slice(std::slice::from_raw_parts(p, n));
                    CoTaskMemFree(Some(p as *const _));
                }
                if n == 0 {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn write(&self, prop: u16, data: &[u8]) -> Result<u32> {
        let r = self.send(&WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_WRITE, |p| {
            Self::operation(p, SET_DEVICE_PROP_VALUE, prop)?;
            unsafe { p.SetUnsignedLargeIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE, data.len() as u64) }
        })?;
        let context = HSTRING::from(unsafe { take(r.GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)?) });
        let sent = self.send(&WPD_COMMAND_MTP_EXT_WRITE_DATA, |p| unsafe {
            p.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &context)?;
            p.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_WRITE, data.len() as u32)?;
            p.SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, data)
        });
        let code = self.finish(&context)?;
        sent?;
        Ok(code)
    }
}

impl Link for Camera {
    fn model(&self) -> String {
        self.model.clone()
    }

    fn get(&mut self, prop: u16) -> Result<Vec<u8>, LinkError> {
        match self.read(prop) {
            Ok((RESPONSE_OK, v)) => Ok(v),
            Ok((code, _)) => Err(LinkError::Refused(code as u16)),
            Err(e) => Err(LinkError::Broken(e.context(format!("Eigenschaft {prop:04X} lesen")))),
        }
    }

    fn set(&mut self, prop: u16, data: &[u8]) -> Result<(), LinkError> {
        match self.write(prop, data) {
            Ok(RESPONSE_OK) => Ok(()),
            Ok(code) => Err(LinkError::Refused(code as u16)),
            Err(e) => Err(LinkError::Broken(e.context(format!("Eigenschaft {prop:04X} schreiben")))),
        }
    }
}

#[cfg(test)]
mod tests {
    /// Verbindung zur angeschlossenen Kamera (ändert nichts, liest nur den USB-Modus):
    /// `cargo test -p fujisims real_camera -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_camera() {
        use crate::camera::Link;
        match super::open() {
            Ok(mut c) => println!("{}: Modus {:?}", c.model(), c.get(0xD16E)),
            Err(e) => println!("{e:#}"),
        }
    }
}
