//! 设备指纹。分量和 KeyForge 约定一致：先 SHA-256，再 `did = sha256(smb|bb|mg|vol|iid)`。
//! 采集失败的项直接省略，不编造占位值。

use std::collections::BTreeMap;
use std::path::Path;

use super::codec::{b64url_encode, sha256_text};
use super::random_bytes;

pub const PART_KEYS: [&str; 5] = ["smb", "bb", "mg", "vol", "iid"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub parts: BTreeMap<String, String>,
    pub os: String,
}

pub fn fingerprint(raw_parts: &BTreeMap<String, String>) -> Device {
    let mut parts = BTreeMap::new();
    for key in PART_KEYS {
        let raw = raw_parts.get(key).map(|text| text.trim()).unwrap_or("");
        if raw.is_empty() {
            continue;
        }
        parts.insert(key.to_string(), sha256_text(&raw.to_lowercase()));
    }
    let joined = PART_KEYS
        .iter()
        .filter_map(|key| parts.get(*key))
        .cloned()
        .collect::<Vec<_>>()
        .join("|");
    Device {
        id: sha256_text(&joined),
        parts,
        os: crate::host::os_label().to_string(),
    }
}

pub fn collect(data_dir: &Path) -> Device {
    let mut raw = BTreeMap::new();
    for (key, value) in collect_raw() {
        if !value.trim().is_empty() {
            raw.insert(key, value);
        }
    }
    if let Some(install) = install_id(data_dir) {
        raw.insert("iid".to_string(), install);
    }
    fingerprint(&raw)
}

fn install_id(data_dir: &Path) -> Option<String> {
    let path = data_dir.join("install_id");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let text = text.trim().to_string();
        if !text.is_empty() {
            return Some(text);
        }
    }
    let mut bytes = [0u8; 32];
    random_bytes(&mut bytes);
    let text = hex_id(&bytes);
    std::fs::create_dir_all(data_dir).ok()?;
    std::fs::write(path, &text).ok()?;
    Some(text)
}

fn hex_id(bytes: &[u8]) -> String {
    super::codec::hex_encode(bytes)
}

fn collect_raw() -> BTreeMap<String, String> {
    let mut raw = BTreeMap::new();
    #[cfg(windows)]
    {
        if let Some((uuid, board)) = windows_firmware() {
            if !uuid.is_empty() {
                raw.insert("smb".to_string(), uuid);
            }
            if !board.is_empty() {
                raw.insert("bb".to_string(), board);
            }
        }
        if let Some(guid) = machine_guid() {
            raw.insert("mg".to_string(), guid);
        }
        if let Some(serial) = volume_serial() {
            raw.insert("vol".to_string(), serial);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(uuid) = crate::host::read_platform_uuid() {
        raw.insert("mg".to_string(), uuid);
    }
    raw
}

#[cfg(windows)]
fn windows_firmware() -> Option<(String, String)> {
    let script = "(Get-CimInstance Win32_ComputerSystemProduct).UUID; (Get-CimInstance Win32_BaseBoard).SerialNumber";
    let mut command = std::process::Command::new("powershell");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines().map(|line| line.trim().to_string());
    Some((
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    ))
}

#[cfg(windows)]
fn machine_guid() -> Option<String> {
    let mut command = std::process::Command::new("reg");
    command
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains("machineguid") {
            continue;
        }
        let guid = line.split_whitespace().last()?.trim().to_string();
        if !guid.is_empty() && !guid.eq_ignore_ascii_case("machineguid") {
            return Some(guid);
        }
    }
    None
}

#[cfg(windows)]
fn volume_serial() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetVolumeInformationW(
            root: *const u16,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
    }
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let root = format!("{drive}\\\0");
    let wide: Vec<u16> = root.encode_utf16().collect();
    let mut serial = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(format!("{serial:08X}"))
}

pub fn new_sid() -> String {
    let mut bytes = [0u8; 16];
    random_bytes(&mut bytes);
    hex_id(&bytes)
}

pub fn new_nonce() -> String {
    let mut bytes = [0u8; 16];
    random_bytes(&mut bytes);
    b64url_encode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_skips_blank_parts_and_lowercases_before_hashing() {
        let mut raw = BTreeMap::new();
        raw.insert("smb".to_string(), "ABC".to_string());
        raw.insert("bb".to_string(), "  ".to_string());
        raw.insert("mg".to_string(), "Gg".to_string());
        let device = fingerprint(&raw);
        assert_eq!(device.parts.len(), 2);
        assert_eq!(device.parts["smb"], sha256_text("abc"));
        assert!(!device.parts.contains_key("bb"));
        let joined = format!("{}|{}", device.parts["smb"], device.parts["mg"]);
        assert_eq!(device.id, sha256_text(&joined));
        assert_eq!(device.os, crate::host::os_label());
        #[cfg(windows)]
        assert_eq!(device.os, "windows");
    }
}
