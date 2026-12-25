//! External volume discovery (`/Volumes`), disk-space accounting (`statvfs`),
//! and safe ejection helpers for the sidebar.
//!
//! Pure filtering and ratio arithmetic are unit-tested on temporary directories.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// One mounted external volume or disk image shown under sidebar Locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    pub name: String,
    pub path: PathBuf,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub ejectable: bool,
}

impl VolumeInfo {
    pub fn used_ratio(&self) -> f32 {
        used_ratio(self.total_bytes, self.available_bytes)
    }
}

/// Used space share in `0.0..=1.0`, safe against zero or inverted totals.
pub fn used_ratio(total_bytes: u64, available_bytes: u64) -> f32 {
    if total_bytes == 0 {
        return 0.0;
    }
    let used = total_bytes.saturating_sub(available_bytes);
    ((used as f64) / (total_bytes as f64)).clamp(0.0, 1.0) as f32
}

/// Scan mounted volumes under `/Volumes` on macOS.
pub fn discover_volumes() -> Vec<VolumeInfo> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    scan_volumes(Path::new("/Volumes"))
}

/// Scan `volumes_root`, skipping dot-entries and symlinks that point to `/`.
pub fn scan_volumes(volumes_root: &Path) -> Vec<VolumeInfo> {
    let Ok(entries) = std::fs::read_dir(volumes_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && meta.file_type().is_symlink()
            && std::fs::read_link(&path).is_ok_and(|target| target == Path::new("/"))
        {
            // Skip macOS's root volume symlink (e.g. `Macintosh HD -> /`).
            continue;
        }
        if !path.is_dir() {
            continue;
        }
        let (total_bytes, available_bytes) = disk_space(&path).unwrap_or((0, 0));
        out.push(VolumeInfo {
            name,
            path,
            total_bytes,
            available_bytes,
            ejectable: true,
        });
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Return `(total_bytes, available_bytes)` for the filesystem containing `path`.
#[cfg(unix)]
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::ffi::CString;

    let cpath = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = stat.f_frsize as u64;
    let total = (stat.f_blocks as u64).saturating_mul(frsize);
    let avail = (stat.f_bavail as u64).saturating_mul(frsize);
    Some((total, avail))
}

#[cfg(not(unix))]
pub fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

/// Eject a mounted macOS volume using `diskutil eject`. Runs synchronously; call
/// from a background executor.
pub fn eject_volume(path: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("Eject is only supported on macOS".into());
    }
    let output = Command::new("diskutil")
        .arg("eject")
        .arg(path)
        .output()
        .map_err(|err| format!("Failed to run diskutil: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        Err(if detail.is_empty() {
            format!("Could not eject {}", path.display())
        } else {
            detail
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_volumes_skipping_root_symlink_and_hidden_entries() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("BackupSSD")).unwrap();
        std::fs::create_dir(dir.path().join("alpha-usb")).unwrap();
        std::fs::create_dir(dir.path().join(".timemachine")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/", dir.path().join("Macintosh HD")).unwrap();

        let vols = scan_volumes(dir.path());
        let names: Vec<&str> = vols.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["alpha-usb", "BackupSSD"]);
    }

    #[test]
    fn used_ratio_handles_normal_zero_and_overflow() {
        assert_eq!(used_ratio(0, 0), 0.0);
        assert!((used_ratio(100, 25) - 0.75).abs() < 1e-6);
        assert_eq!(used_ratio(100, 200), 0.0);
        assert_eq!(used_ratio(100, 0), 1.0);
    }
}
