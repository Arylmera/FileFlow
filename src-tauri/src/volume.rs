//! Volume helpers — listing mounted drives and resolving a volume UUID, per platform.
//!
//! UUID resolution matters: it's the key that decides which card rule fires (and thus
//! where files go and whether the card is wiped). Both platforms therefore parse
//! *structured* output — `diskutil`'s plist on macOS, `Win32_Volume` JSON on Windows —
//! so an OS format tweak can't silently mis-match a card.

pub use imp::{find_volume_by_uuid, is_boot_volume, mounted_volumes, mounted_with_uuids, name, volume_uuid};

/// A volume that is mounted as a folder has the name of that folder.
#[cfg(not(target_os = "windows"))]
fn folder_name(path: &std::path::Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Top-level entries under `/Volumes` that are directories (mounted volumes).
    pub fn mounted_volumes() -> HashSet<PathBuf> {
        let mut out = HashSet::new();
        if let Ok(rd) = std::fs::read_dir("/Volumes") {
            for e in rd.flatten() {
                let p = e.path();
                // `/Volumes` entries are mount points (incl. a symlink to the boot volume).
                if p.is_dir() {
                    out.insert(p);
                }
            }
        }
        out
    }

    /// The name that Finder shows.
    pub fn name(path: &Path) -> String {
        super::folder_name(path)
    }

    /// True if `path` resolves to the boot volume (`/`). The boot disk surfaces in
    /// `/Volumes` as a symlink, so we canonicalize before comparing. Never eject it.
    pub fn is_boot_volume(path: &Path) -> bool {
        std::fs::canonicalize(path).map(|p| p == Path::new("/")).unwrap_or(false)
    }

    /// Find a currently-mounted volume whose UUID matches `uuid` (case-insensitive).
    pub fn find_volume_by_uuid(uuid: &str) -> Option<PathBuf> {
        mounted_volumes()
            .into_iter()
            .find(|p| volume_uuid(p).map(|u| u.eq_ignore_ascii_case(uuid)).unwrap_or(false))
    }

    /// Every mounted volume with its UUID.
    pub fn mounted_with_uuids() -> Vec<(PathBuf, Option<String>)> {
        mounted_volumes().into_iter().map(|p| (p.clone(), volume_uuid(&p))).collect()
    }

    /// Resolve the volume UUID for a mount path via `diskutil info -plist`.
    pub fn volume_uuid(path: &Path) -> Option<String> {
        let out = Command::new("diskutil")
            .arg("info")
            .arg("-plist")
            .arg(path)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let value: plist::Value = plist::from_bytes(&out.stdout).ok()?;
        value
            .as_dictionary()?
            .get("VolumeUUID")?
            .as_string()
            .map(|s| s.to_string())
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use fileflow_core::windows::{parse_win32_volumes, WinVolume, LIST_VOLUMES_COMMAND};
    use std::collections::HashSet;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};

    /// `GetDriveTypeW` returns: 2 = removable (SD/USB), 3 = fixed. Declared here because
    /// windows-sys 0.59 doesn't re-export them; the values are Win32 ABI, frozen forever.
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

    /// Don't flash a console window when a GUI app spawns PowerShell.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// All lettered volumes from `Win32_Volume`, with their GUIDs. Only the UUID
    /// lookups below use this — they run once per volume arrival, not on the poll — so
    /// the PowerShell spawn stays off the hot path. The parsing itself is pure and
    /// unit-tested in `fileflow-core`.
    fn list_volumes() -> Vec<WinVolume> {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", LIST_VOLUMES_COMMAND])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let Ok(out) = out else { return Vec::new() };
        if !out.status.success() {
            return Vec::new();
        }
        parse_win32_volumes(&String::from_utf8_lossy(&out.stdout)).unwrap_or_default()
    }

    /// Mount roots (`E:\`) of every local lettered volume — the Windows analogue of
    /// `/Volumes`. This is the *polled* path (every 5s while the app runs), so it uses
    /// `GetLogicalDrives` + `GetDriveTypeW` — two syscalls — instead of shelling out to
    /// PowerShell, which cost a process + conhost per poll (~17k/day) and made the app a
    /// reliable way to catch a window-station teardown mid-spawn (STATUS_DLL_INIT_FAILED
    /// popups at logoff). Kind filtering keeps parity with `Win32_Volume`, which lists
    /// local volumes only — a mapped network drive must not read as a card arrival.
    pub fn mounted_volumes() -> HashSet<PathBuf> {
        // SAFETY: no arguments, no pointers; returns a plain bitmask.
        let mask = unsafe { GetLogicalDrives() };
        fileflow_core::windows::drives_from_bitmask(mask)
            .into_iter()
            .filter(|&letter| {
                let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
                // SAFETY: `root` is a nul-terminated UTF-16 buffer alive for the call.
                let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
                kind == DRIVE_REMOVABLE || kind == DRIVE_FIXED
            })
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .collect()
    }

    /// The label of the drive, or its letter when it has none or can't be read.
    pub fn name(path: &Path) -> String {
        let root = path.to_string_lossy();
        let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
        let mut label = [0u16; 261]; // MAX_PATH + 1, the size that the call asks for
        // SAFETY: `wide` is nul-terminated, `label` has the length that is passed, and the call
        // allows null for each answer that is not wanted.
        let ok = unsafe {
            GetVolumeInformationW(wide.as_ptr(), label.as_mut_ptr(), label.len() as u32, null_mut(), null_mut(), null_mut(), null_mut(), 0)
        };
        let len = if ok == 0 { 0 } else { label.iter().position(|c| *c == 0).unwrap_or(0) };
        fileflow_core::windows::drive_name(&String::from_utf16_lossy(&label[..len]), &root)
    }

    /// True for the Windows system drive (`%SystemDrive%`, normally `C:`). Never eject it.
    pub fn is_boot_volume(path: &Path) -> bool {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let p = path.to_string_lossy();
        p.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(&sys)
    }

    /// Find a currently-mounted volume whose GUID matches `uuid` (case-insensitive).
    pub fn find_volume_by_uuid(uuid: &str) -> Option<PathBuf> {
        list_volumes()
            .iter()
            .find(|v| v.uuid.as_deref().is_some_and(|u| u.eq_ignore_ascii_case(uuid)))
            .and_then(WinVolume::mount_root)
    }

    /// The volume GUID for a mount path (`E:\` → the `\\?\Volume{GUID}\` GUID).
    pub fn volume_uuid(path: &Path) -> Option<String> {
        uuid_in(&list_volumes(), path)
    }

    /// Every mounted volume with its UUID, from *one* query: [`list_volumes`] starts a
    /// PowerShell (about 0.4 s) and already answers for all of them.
    pub fn mounted_with_uuids() -> Vec<(PathBuf, Option<String>)> {
        let mounted = mounted_volumes(); // first: a drive that arrives now must not show without its UUID
        let volumes = list_volumes();
        mounted.into_iter().map(|p| (p.clone(), uuid_in(&volumes, &p))).collect()
    }

    fn uuid_in(volumes: &[WinVolume], path: &Path) -> Option<String> {
        let want = path.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_uppercase();
        volumes
            .iter()
            .find(|v| v.drive_letter.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(&want)))
            .and_then(|v| v.uuid.clone())
    }
}

// Stubs so dev builds on other platforms (e.g. Linux) still compile; no drives surface.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod imp {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    pub fn mounted_volumes() -> HashSet<PathBuf> {
        HashSet::new()
    }
    pub fn name(path: &Path) -> String {
        super::folder_name(path)
    }
    pub fn is_boot_volume(_path: &Path) -> bool {
        false
    }
    pub fn find_volume_by_uuid(_uuid: &str) -> Option<PathBuf> {
        None
    }
    pub fn volume_uuid(_path: &Path) -> Option<String> {
        None
    }
    pub fn mounted_with_uuids() -> Vec<(PathBuf, Option<String>)> {
        Vec::new()
    }
}

/// Is the volume at `path` the drive with this ID? The drives at one path can change.
pub fn is_volume(path: &std::path::Path, uuid: &str) -> bool {
    volume_uuid(path).is_some_and(|u| u.eq_ignore_ascii_case(uuid))
}
