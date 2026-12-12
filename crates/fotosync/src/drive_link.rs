//! Wie ist eine Platte angebunden? Bus (USB, NVMe, SATA …) und bei USB die
//! tatsächliche Verbindungsgeschwindigkeit im Vergleich zu dem, was Platte und
//! Anschluss können. So lässt sich ein zu langsames Kabel oder ein USB-2-Anschluss
//! erkennen, ohne erst zu messen.
//!
//! Weg: Laufwerksbuchstabe → Datenträgernummer → Datenträger-Geräteknoten →
//! übergeordnetes USB-Gerät (Port-Nummer) → Hub → `IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX(_V2)`.

use fotocore::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum UsbSpeed {
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

impl UsbSpeed {
    pub fn name(self) -> &'static str {
        match self {
            UsbSpeed::Low => fotocore::tr!("USB 1.0 (1,5 Mbit/s)"),
            UsbSpeed::Full => "USB 1.1 (12 Mbit/s)",
            UsbSpeed::High => "USB 2.0 (480 Mbit/s)",
            UsbSpeed::Super => "USB 3 (5 Gbit/s)",
            UsbSpeed::SuperPlus => "USB 3.2 Gen 2 (10 Gbit/s)",
        }
    }

    /// Realistisch erreichbare Datenrate in MB/s.
    pub fn practical_mb_s(self) -> f64 {
        match self {
            UsbSpeed::Low => 0.15,
            UsbSpeed::Full => 1.0,
            UsbSpeed::High => 40.0,
            UsbSpeed::Super => 400.0,
            UsbSpeed::SuperPlus => 900.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsbLink {
    /// Aktuelle Verbindung.
    pub speed: UsbSpeed,
    /// Was die Platte selbst kann.
    pub capable: UsbSpeed,
    /// Kann der Anschluss USB 3? (None = unbekannt)
    pub port_usb3: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    /// „USB“, „NVMe“, „SATA“ …
    pub bus: String,
    /// Produktname laut Platte, z. B. „PSSD T7“.
    pub product: String,
    pub usb: Option<UsbLink>,
}

impl Link {
    /// „USB 3.2 Gen 2 (10 Gbit/s)“, „NVMe“ …
    pub fn text(&self) -> String {
        match &self.usb {
            Some(u) => u.speed.name().to_string(),
            None => self.bus.clone(),
        }
    }

    /// Verbindung langsamer als Platte (und Anschluss) können? Erklärung für den Benutzer.
    pub fn problem(&self) -> Option<String> {
        let u = self.usb?;
        if u.speed >= u.capable {
            return None;
        }
        if u.speed <= UsbSpeed::High {
            let cause = match u.port_usb3 {
                Some(true) => tr!(
                    "Platte und Anschluss können USB 3, aber die USB-3-Leitungen haben keinen Kontakt. Meist liegt es am Kabel \
                     (USB-2-Kabel, Adapter, Verlängerung oder Hub) oder der Stecker sitzt nicht ganz – Stecker abziehen, \
                     zügig ganz einstecken und das mitgelieferte Kabel verwenden."
                ),
                Some(false) => tr!(
                    "Windows meldet für diesen Anschluss nur USB 2.0 – an einen USB-3-Anschluss stecken (meist blau, rot, \
                     „SS“ oder USB-C) und das mitgelieferte Kabel verwenden."
                ),
                None => tr!("Kabel und Anschluss prüfen (USB-2-Kabel, Hub oder USB-2-Anschluss)."),
            };
            return Some(tr!(
                "Die Platte läuft nur mit {speed} (max. ca. {mb} MB/s), kann aber {capable}. {cause}",
                speed = u.speed.name(),
                mb = format!("{:.0}", u.speed.practical_mb_s()),
                capable = u.capable.name(),
                cause
            ));
        }
        Some(tr!(
            "Die Platte kann {capable}, ist aber nur mit {speed} verbunden (max. ca. {mb} MB/s). Anschluss oder Kabel unterstützen \
             nicht die volle Geschwindigkeit – für volles Tempo einen 10-Gbit/s-Anschluss und das mitgelieferte Kabel verwenden.",
            capable = u.capable.name(),
            speed = u.speed.name(),
            mb = format!("{:.0}", u.speed.practical_mb_s())
        ))
    }
}

/// Unterhalb dieser Menge ist eine gemessene Datenrate nicht aussagekräftig.
pub const MIN_BYTES_FOR_RATE: u64 = 1_000_000_000;

/// Bewertet die gemessene Schreibrate (MB/s) gegen die Verbindung.
pub fn assess_rate(link: Option<&Link>, write_mb_s: f64, bytes: u64) -> Option<String> {
    if bytes < MIN_BYTES_FOR_RATE || write_mb_s <= 0.0 {
        return None;
    }
    if let Some(l) = link
        && let Some(p) = l.problem()
    {
        return Some(p);
    }
    match link.and_then(|l| l.usb) {
        Some(u) if u.speed >= UsbSpeed::Super && write_mb_s < 60.0 => Some(tr!(
            "Schreiben nur {write} MB/s – {speed} schafft ca. {mb} MB/s. Mögliche Ursachen: Wackelkontakt oder schlechtes Kabel, \
             Platte überhitzt oder fast voll.",
            write = format!("{write_mb_s:.0}"),
            speed = u.speed.name(),
            mb = format!("{:.0}", u.speed.practical_mb_s())
        )),
        None if link.is_none_or(|l| l.bus == "USB") && write_mb_s < 45.0 => Some(tr!(
            "Schreiben nur {write} MB/s – das entspricht etwa USB 2.0. Kabel und Anschluss prüfen.",
            write = format!("{write_mb_s:.0}")
        )),
        _ => None,
    }
}

/// Anbindung des Datenträgers hinter `root` – unter macOS/Linux nicht ermittelt.
#[cfg(not(windows))]
pub fn query(_root: &str) -> Option<Link> {
    None
}

#[cfg(windows)]
pub use win::query;

/// Windows: Setup-API und IOCTLs.
#[cfg(windows)]
mod win {
    use super::*;

    use std::ptr::{null, null_mut};

    use windows_sys::core::GUID;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_Get_Device_IDW, CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
        CM_Get_Device_Interface_PropertyW, CM_Get_Parent, CM_Locate_DevNodeW,
    };
    use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_Address, DEVPKEY_Device_InstanceId};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const GUID_DEVINTERFACE_DISK: GUID = GUID::from_u128(0x53f56307_b6bf_11d0_94f2_00a0c91efb8b);
    const GUID_DEVINTERFACE_USB_HUB: GUID = GUID::from_u128(0xf18a0e88_c30c_11d0_8815_00a0c906bed8);
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x002D_1080;
    const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX: u32 = 0x0022_0448;
    const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX_V2: u32 = 0x0022_045C;
    const IOCTL_USB_GET_PORT_CONNECTOR_PROPERTIES: u32 = 0x0022_0458;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CR_SUCCESS: u32 = 0;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn from_wide(b: &[u16]) -> String {
        let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf16_lossy(&b[..n])
    }

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(path: &str, access: u32) -> Option<Handle> {
        let h = unsafe {
            CreateFileW(wide(path).as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() { None } else { Some(Handle(h)) }
    }

    fn ioctl(h: &Handle, code: u32, input: &[u8], out: &mut [u8]) -> Option<usize> {
        let mut n = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                code,
                input.as_ptr() as *const _,
                input.len() as u32,
                out.as_mut_ptr() as *mut _,
                out.len() as u32,
                &mut n,
                null_mut(),
            )
        };
        (ok != 0).then_some(n as usize)
    }

    fn u32_at(b: &[u8], off: usize) -> u32 {
        b.get(off..off + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).unwrap_or(0)
    }

    fn device_number(h: &Handle) -> Option<u32> {
        let mut out = [0u8; 12];
        ioctl(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], &mut out)?;
        Some(u32_at(&out, 4))
    }

    /// Bus-Typ und Produktname (STORAGE_DEVICE_DESCRIPTOR).
    fn storage_descriptor(h: &Handle) -> Option<(String, String)> {
        let query = [0u8; 12]; // StorageDeviceProperty, PropertyStandardQuery
        let mut out = vec![0u8; 1024];
        let n = ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut out)?;
        let out = &out[..n];
        let text = |off: u32| -> String {
            let off = off as usize;
            if off == 0 || off >= out.len() {
                return String::new();
            }
            let end = out[off..].iter().position(|&c| c == 0).map(|p| off + p).unwrap_or(out.len());
            String::from_utf8_lossy(&out[off..end]).trim().to_string()
        };
        let bus = match u32_at(out, 28) {
            1 => "SCSI",
            3 => "ATA",
            4 => "FireWire",
            7 => "USB",
            8 => "RAID",
            10 => "SAS",
            11 => "SATA",
            12 => fotocore::tr!("SD-Karte"),
            13 => "MMC",
            14 | 15 => fotocore::tr!("virtuell"),
            16 => fotocore::tr!("Speicherplätze"),
            17 => "NVMe",
            _ => "",
        };
        let vendor = text(u32_at(out, 12));
        let product = text(u32_at(out, 16));
        let name = if vendor.is_empty() { product } else { format!("{vendor} {product}") };
        Some((bus.to_string(), name))
    }

    fn interfaces(guid: &GUID, device: Option<&str>) -> Vec<String> {
        let dev = device.map(wide);
        let dev_ptr = dev.as_ref().map(|d| d.as_ptr()).unwrap_or(null());
        let mut len = 0u32;
        if unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, guid, dev_ptr, 0) } != CR_SUCCESS || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        if unsafe { CM_Get_Device_Interface_ListW(guid, dev_ptr, buf.as_mut_ptr(), len, 0) } != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }

    fn interface_instance(path: &str) -> Option<String> {
        let mut ty = 0u32;
        let mut buf = vec![0u16; 512];
        let mut size = (buf.len() * 2) as u32;
        let r = unsafe {
            CM_Get_Device_Interface_PropertyW(
                wide(path).as_ptr(),
                &DEVPKEY_Device_InstanceId,
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut size,
                0,
            )
        };
        (r == CR_SUCCESS).then(|| from_wide(&buf))
    }

    fn device_id(node: u32) -> String {
        let mut buf = [0u16; 400];
        if unsafe { CM_Get_Device_IDW(node, buf.as_mut_ptr(), buf.len() as u32, 0) } != CR_SUCCESS {
            return String::new();
        }
        from_wide(&buf)
    }

    fn parent(node: u32) -> Option<u32> {
        let mut p = 0u32;
        (unsafe { CM_Get_Parent(&mut p, node, 0) } == CR_SUCCESS).then_some(p)
    }

    /// USB_NODE_CONNECTION_INFORMATION_EX_V2: (unterstützte Protokolle des Ports, Flags).
    fn connection_v2(hub: &Handle, port: u32) -> Option<(u32, u32)> {
        // ConnectionIndex, Length, SupportedUsbProtocols (Eingabe: alle), Flags
        let mut v2 = [0u8; 16];
        v2[..4].copy_from_slice(&port.to_le_bytes());
        v2[4..8].copy_from_slice(&16u32.to_le_bytes());
        v2[8..12].copy_from_slice(&7u32.to_le_bytes());
        let inp = v2;
        ioctl(hub, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX_V2, &inp, &mut v2)?;
        Some((u32_at(&v2, 8), u32_at(&v2, 12)))
    }

    /// Hat der Port einen Partner-Port (gleiche Buchse), der USB 3 kann?
    fn companion_is_usb3(hub: &Handle, port: u32) -> bool {
        // USB_PORT_CONNECTOR_PROPERTIES (gepackt): ConnectionIndex(4) ActualLength(4) Properties(4)
        // CompanionIndex(2) CompanionPortNumber(2) CompanionHubSymbolicLinkName(UTF-16 …)
        let mut buf = vec![0u8; 1024];
        buf[..4].copy_from_slice(&port.to_le_bytes());
        let inp = buf.clone();
        if ioctl(hub, IOCTL_USB_GET_PORT_CONNECTOR_PROPERTIES, &inp, &mut buf).is_none() {
            return false;
        }
        let companion_port = u16::from_le_bytes([buf[14], buf[15]]) as u32;
        if companion_port == 0 {
            return false;
        }
        let name: Vec<u16> = buf[16..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let name = from_wide(&name);
        if name.is_empty() {
            return false;
        }
        let path = if name.starts_with("\\\\") { name } else { format!("\\\\.\\{name}") };
        let Some(h) = open(&path, GENERIC_WRITE).or_else(|| open(&path, 0)) else { return false };
        connection_v2(&h, companion_port).is_some_and(|(protocols, _)| protocols & 4 != 0)
    }

    fn usb_link(disk_instance: &str) -> Option<UsbLink> {
        let mut node = 0u32;
        if unsafe { CM_Locate_DevNodeW(&mut node, wide(disk_instance).as_ptr(), 0) } != CR_SUCCESS {
            return None;
        }
        // Nächstes USB-Gerät oberhalb des Datenträgers (keine Schnittstelle eines Verbundgeräts)
        let mut usb = None;
        let mut cur = node;
        for _ in 0..10 {
            cur = parent(cur)?;
            let id = device_id(cur).to_ascii_uppercase();
            if id.starts_with("USB\\ROOT_HUB") {
                return None;
            }
            if id.starts_with("USB\\") && !id.contains("&MI_") {
                usb = Some(cur);
                break;
            }
        }
        let usb = usb?;
        let mut ty = 0u32;
        let mut port = 0u32;
        let mut size = 4u32;
        let r = unsafe { CM_Get_DevNode_PropertyW(usb, &DEVPKEY_Device_Address, &mut ty, &mut port as *mut u32 as *mut u8, &mut size, 0) };
        if r != CR_SUCCESS || port == 0 {
            return None;
        }
        let hub = parent(usb)?;
        let hub_path = interfaces(&GUID_DEVINTERFACE_USB_HUB, Some(&device_id(hub))).into_iter().next()?;
        let h = open(&hub_path, GENERIC_WRITE).or_else(|| open(&hub_path, 0))?;

        // USB_NODE_CONNECTION_INFORMATION_EX (gepackt): ConnectionIndex(4) DeviceDescriptor(18) CurrentConfig(1) Speed(1) …
        let mut ex = vec![0u8; 512];
        ex[..4].copy_from_slice(&port.to_le_bytes());
        let inp = ex.clone();
        ioctl(&h, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX, &inp, &mut ex)?;
        let mut speed = match ex[23] {
            0 => UsbSpeed::Low,
            1 => UsbSpeed::Full,
            2 => UsbSpeed::High,
            _ => UsbSpeed::Super,
        };
        let mut capable = speed;
        let mut port_usb3 = None;

        if let Some((protocols, flags)) = connection_v2(&h, port) {
            port_usb3 = Some(protocols & 4 != 0);
            // Windows führt jeden USB-3-Anschluss als zwei Ports (USB-2- und USB-3-Teil).
            // Hängt die Platte am USB-2-Teil, entscheidet der Partner-Port, ob die Buchse USB 3 kann.
            if protocols & 4 == 0 && companion_is_usb3(&h, port) {
                port_usb3 = Some(true);
            }
            if flags & 4 != 0 {
                speed = UsbSpeed::SuperPlus;
            } else if flags & 1 != 0 {
                speed = speed.max(UsbSpeed::Super);
            }
            capable = if flags & 8 != 0 {
                UsbSpeed::SuperPlus
            } else if flags & 2 != 0 {
                UsbSpeed::Super
            } else {
                speed
            };
        }
        Some(UsbLink { speed, capable: capable.max(speed), port_usb3 })
    }

    /// Anbindung des Datenträgers hinter `root` (z. B. „E:\\“). None, wenn nicht ermittelbar.
    pub fn query(root: &str) -> Option<Link> {
        let letter = root.trim_end_matches('\\');
        let vol = open(&format!("\\\\.\\{letter}"), 0)?;
        let (bus, product) = storage_descriptor(&vol).unwrap_or_default();
        let number = device_number(&vol);
        drop(vol);
        let mut link = Link { bus, product, usb: None };
        if let Some(number) = number {
            for path in interfaces(&GUID_DEVINTERFACE_DISK, None) {
                let Some(h) = open(&path, 0) else { continue };
                if device_number(&h) != Some(number) {
                    continue;
                }
                if let Some(inst) = interface_instance(&path) {
                    link.usb = usb_link(&inst);
                }
                break;
            }
        }
        if link.usb.is_some() {
            link.bus = "USB".into();
        }
        if link.bus.is_empty() && link.usb.is_none() {
            return None;
        }
        Some(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(speed: UsbSpeed, capable: UsbSpeed, port_usb3: Option<bool>) -> Link {
        Link { bus: "USB".into(), product: "T7".into(), usb: Some(UsbLink { speed, capable, port_usb3 }) }
    }

    #[test]
    fn degraded_links_are_explained() {
        assert!(usb(UsbSpeed::SuperPlus, UsbSpeed::SuperPlus, Some(true)).problem().is_none());
        let p = usb(UsbSpeed::High, UsbSpeed::SuperPlus, Some(true)).problem().unwrap();
        assert!(p.contains("Kabel") && p.contains("USB 2.0"), "{p}");
        let p = usb(UsbSpeed::High, UsbSpeed::Super, Some(false)).problem().unwrap();
        assert!(p.contains("nur USB 2.0"), "{p}");
        assert!(usb(UsbSpeed::Super, UsbSpeed::SuperPlus, Some(true)).problem().unwrap().contains("10 Gbit/s"));
    }

    #[test]
    fn rates_are_judged_against_the_link() {
        let ok = usb(UsbSpeed::SuperPlus, UsbSpeed::SuperPlus, Some(true));
        assert!(assess_rate(Some(&ok), 400.0, 5_000_000_000).is_none());
        assert!(assess_rate(Some(&ok), 30.0, 5_000_000_000).is_some());
        assert!(assess_rate(Some(&ok), 30.0, 10_000_000).is_none(), "zu wenig Daten");
        assert!(assess_rate(None, 35.0, 5_000_000_000).unwrap().contains("USB 2.0"));
        let nvme = Link { bus: "NVMe".into(), ..Default::default() };
        assert!(assess_rate(Some(&nvme), 35.0, 5_000_000_000).is_none());
    }

    /// Ausgabe für die angeschlossenen Platten (manuell: `cargo test -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn show_connected_drives() {
        for d in crate::backup::list_drives() {
            println!("{} {:?} → {:?}", d.root, d.label, query(&d.root));
        }
    }
}
