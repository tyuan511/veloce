//! Asynchronous, cancellable directory size calculation with an in-memory cache.
//!
//! Inspired by `dust` / DaisyDisk: computing recursive folder sizes runs off
//! the UI thread, respects a cancellation flag when the user navigates away,
//! and caches results keyed by `(PathBuf, mtime)` so revisiting a folder is
//! instant.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

/// Result of scanning a single directory tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirSizeStats {
    pub bytes: u64,
    pub files: u64,
}

/// Recursively compute total bytes and file count under `root`, aborting early
/// and returning `None` if `cancel` is flipped to `true`.
///
/// Symlinks are never followed so circular links cannot loop forever.
pub fn compute_dir_size(root: &Path, cancel: &AtomicBool) -> Option<DirSizeStats> {
    let mut stack = vec![root.to_path_buf()];
    let mut total_bytes = 0u64;
    let mut total_files = 0u64;

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total_bytes = total_bytes.saturating_add(meta.len());
                total_files = total_files.saturating_add(1);
            }
        }
    }

    Some(DirSizeStats {
        bytes: total_bytes,
        files: total_files,
    })
}

/// Share (0.0..=1.0) of one folder's bytes relative to the largest sibling in
/// the current listing, used to draw subtle proportional bars behind list rows.
pub fn size_bar_ratio(bytes: u64, max_bytes: u64) -> f32 {
    if max_bytes == 0 || bytes == 0 {
        return 0.0;
    }
    ((bytes as f64) / (max_bytes as f64)).clamp(0.0, 1.0) as f32
}

#[derive(Debug, Clone, Copy)]
struct CachedSize {
    mtime: Option<SystemTime>,
    stats: DirSizeStats,
}

/// Thread-safe directory size cache validated against the folder's mtime.
#[derive(Default)]
pub struct DirSizeCache {
    entries: Mutex<HashMap<PathBuf, CachedSize>>,
}

impl DirSizeCache {
    pub fn get(&self, path: &Path, mtime: Option<SystemTime>) -> Option<DirSizeStats> {
        let guard = self.entries.lock().ok()?;
        let cached = guard.get(path)?;
        if cached.mtime == mtime {
            Some(cached.stats)
        } else {
            None
        }
    }

    pub fn insert(&self, path: PathBuf, mtime: Option<SystemTime>, stats: DirSizeStats) {
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() > 2048 {
                guard.clear();
            }
            guard.insert(path, CachedSize { mtime, stats });
        }
    }

    pub fn invalidate(&self, path: &Path) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_nested_files_and_supports_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.path().join("a.bin"), vec![0u8; 120]).unwrap();
        std::fs::write(sub.join("b.bin"), vec![0u8; 80]).unwrap();

        let cancel = AtomicBool::new(false);
        let stats = compute_dir_size(dir.path(), &cancel).unwrap();
        assert_eq!(stats.bytes, 200);
        assert_eq!(stats.files, 2);

        let cancelled = AtomicBool::new(true);
        assert!(compute_dir_size(dir.path(), &cancelled).is_none());
    }

    #[test]
    fn ratio_clamps_and_handles_zero() {
        assert_eq!(size_bar_ratio(0, 100), 0.0);
        assert_eq!(size_bar_ratio(50, 0), 0.0);
        assert!((size_bar_ratio(25, 100) - 0.25).abs() < 1e-6);
        assert_eq!(size_bar_ratio(500, 100), 1.0);
    }

    #[test]
    fn cache_validates_mtime() {
        let cache = DirSizeCache::default();
        let p = PathBuf::from("/tmp/demo");
        let t1 = Some(SystemTime::UNIX_EPOCH);
        let t2 = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5));
        cache.insert(p.clone(), t1, DirSizeStats { bytes: 42, files: 1 });
        assert_eq!(cache.get(&p, t1).unwrap().bytes, 42);
        assert!(cache.get(&p, t2).is_none());
    }
}
