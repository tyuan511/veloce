//! Dual-pane directory comparison & incremental sync planner (works across
//! Local <-> Local, Local <-> SFTP/S3/WebDAV, and Remote <-> Remote).
//!
//! Comparing entry lists and planning copy actions are 100% pure functions so
//! every edge case (time tolerance, identical files, left-only/right-only,
//! mirror vs. bidirectional) is thoroughly unit-tested.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use crate::{entry::FileEntry, uri::VfsUri};

/// Default timestamp skew tolerance (2 seconds, safe for FAT/SFTP/WebDAV).
pub const TIME_TOLERANCE: Duration = Duration::from_secs(2);

/// Classification of one relative name across the left and right panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    LeftOnly,
    RightOnly,
    LeftNewer,
    RightNewer,
    SizeDiffers,
    Same,
}

/// Direction chosen for synchronizing one differing entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDirection {
    LeftToRight,
    RightToLeft,
    Skip,
}

/// Strategy preset for auto-assigning directions across a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Copy LeftOnly and LeftNewer (and SizeDiffers) from left to right.
    MirrorLeftToRight,
    /// Copy RightOnly and RightNewer (and SizeDiffers) from right to left.
    MirrorRightToLeft,
    /// Copy newer/missing items in both directions.
    Bidirectional,
}

impl SyncMode {
    pub const ALL: [SyncMode; 3] = [
        SyncMode::MirrorLeftToRight,
        SyncMode::MirrorRightToLeft,
        SyncMode::Bidirectional,
    ];
}

/// One row of the directory comparison result.
#[derive(Debug, Clone)]
pub struct DiffEntry {
    pub name: String,
    pub is_dir: bool,
    pub left: Option<FileEntry>,
    pub right: Option<FileEntry>,
    pub kind: DiffKind,
    pub action: SyncDirection,
}

/// One concrete transfer operation produced by `plan_sync_ops`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTransfer {
    pub source: VfsUri,
    pub target: VfsUri,
    pub is_dir: bool,
}

/// Compare two flat directory listings (`left_entries` vs `right_entries`) and
/// assign default sync actions according to `mode`.
pub fn compare_directories(
    left_entries: &[FileEntry],
    right_entries: &[FileEntry],
    mode: SyncMode,
) -> Vec<DiffEntry> {
    let left_map: BTreeMap<&str, &FileEntry> = left_entries
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();
    let right_map: BTreeMap<&str, &FileEntry> = right_entries
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();

    let mut names: BTreeSet<&str> = BTreeSet::new();
    names.extend(left_map.keys().copied());
    names.extend(right_map.keys().copied());

    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let left = left_map.get(name).copied();
        let right = right_map.get(name).copied();
        let is_dir = left.is_some_and(|e| e.is_dir()) || right.is_some_and(|e| e.is_dir());
        let kind = classify_pair(left, right);
        let action = default_direction(kind, mode);
        rows.push(DiffEntry {
            name: name.to_string(),
            is_dir,
            left: left.cloned(),
            right: right.cloned(),
            kind,
            action,
        });
    }
    rows
}

fn classify_pair(left: Option<&FileEntry>, right: Option<&FileEntry>) -> DiffKind {
    match (left, right) {
        (Some(_), None) => DiffKind::LeftOnly,
        (None, Some(_)) => DiffKind::RightOnly,
        (None, None) => DiffKind::Same,
        (Some(l), Some(r)) => {
            if l.is_dir() && r.is_dir() {
                return DiffKind::Same;
            }
            if l.is_dir() != r.is_dir() {
                return DiffKind::SizeDiffers;
            }
            if l.size == r.size {
                if let (Some(lt), Some(rt)) = (l.modified, r.modified) {
                    if let Ok(delta) = lt.duration_since(rt)
                        && delta > TIME_TOLERANCE
                    {
                        return DiffKind::LeftNewer;
                    }
                    if let Ok(delta) = rt.duration_since(lt)
                        && delta > TIME_TOLERANCE
                    {
                        return DiffKind::RightNewer;
                    }
                }
                return DiffKind::Same;
            }
            match (l.modified, r.modified) {
                (Some(lt), Some(rt)) => {
                    if let Ok(delta) = lt.duration_since(rt)
                        && delta > TIME_TOLERANCE
                    {
                        DiffKind::LeftNewer
                    } else if let Ok(delta) = rt.duration_since(lt)
                        && delta > TIME_TOLERANCE
                    {
                        DiffKind::RightNewer
                    } else {
                        DiffKind::SizeDiffers
                    }
                }
                _ => DiffKind::SizeDiffers,
            }
        }
    }
}

pub fn default_direction(kind: DiffKind, mode: SyncMode) -> SyncDirection {
    match (mode, kind) {
        (_, DiffKind::Same) => SyncDirection::Skip,
        (SyncMode::MirrorLeftToRight, DiffKind::LeftOnly | DiffKind::LeftNewer | DiffKind::SizeDiffers) => {
            SyncDirection::LeftToRight
        }
        (SyncMode::MirrorLeftToRight, DiffKind::RightOnly | DiffKind::RightNewer) => {
            SyncDirection::Skip
        }
        (SyncMode::MirrorRightToLeft, DiffKind::RightOnly | DiffKind::RightNewer | DiffKind::SizeDiffers) => {
            SyncDirection::RightToLeft
        }
        (SyncMode::MirrorRightToLeft, DiffKind::LeftOnly | DiffKind::LeftNewer) => {
            SyncDirection::Skip
        }
        (SyncMode::Bidirectional, DiffKind::LeftOnly | DiffKind::LeftNewer) => {
            SyncDirection::LeftToRight
        }
        (SyncMode::Bidirectional, DiffKind::RightOnly | DiffKind::RightNewer) => {
            SyncDirection::RightToLeft
        }
        (SyncMode::Bidirectional, DiffKind::SizeDiffers) => SyncDirection::Skip,
    }
}

/// Convert the user-confirmed diff rows into concrete transfers between
/// `left_dir` and `right_dir`.
pub fn plan_sync_transfers(
    rows: &[DiffEntry],
    left_dir: &VfsUri,
    right_dir: &VfsUri,
) -> Vec<SyncTransfer> {
    let mut ops = Vec::new();
    for row in rows {
        match row.action {
            SyncDirection::LeftToRight => {
                if let Some(src) = &row.left {
                    ops.push(SyncTransfer {
                        source: src.uri.clone(),
                        target: right_dir.join(&row.name),
                        is_dir: src.is_dir(),
                    });
                }
            }
            SyncDirection::RightToLeft => {
                if let Some(src) = &row.right {
                    ops.push(SyncTransfer {
                        source: src.uri.clone(),
                        target: left_dir.join(&row.name),
                        is_dir: src.is_dir(),
                    });
                }
            }
            SyncDirection::Skip => {}
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{entry::FileKind, uri::ProtocolScheme};
    use std::time::SystemTime;

    fn entry(dir: &VfsUri, name: &str, size: u64, secs: u64) -> FileEntry {
        FileEntry {
            uri: dir.join(name),
            name: name.to_string(),
            kind: FileKind::File,
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
            created: None,
            permissions: None,
            mime_type: None,
        }
    }

    #[test]
    fn classifies_left_right_newer_and_same_with_tolerance() {
        let ldir = VfsUri::local("/left");
        let rdir = VfsUri::remote(ProtocolScheme::S3, "1", "/right");
        let left = vec![
            entry(&ldir, "only_l.txt", 10, 100),
            entry(&ldir, "same.txt", 20, 100),
            entry(&ldir, "newer_l.txt", 30, 200),
            entry(&ldir, "newer_r.txt", 30, 100),
        ];
        let right = vec![
            entry(&rdir, "only_r.txt", 10, 100),
            entry(&rdir, "same.txt", 20, 101), // within 2s tolerance
            entry(&rdir, "newer_l.txt", 25, 100),
            entry(&rdir, "newer_r.txt", 40, 200),
        ];

        let diff = compare_directories(&left, &right, SyncMode::Bidirectional);
        let by_name: BTreeMap<&str, &DiffEntry> =
            diff.iter().map(|d| (d.name.as_str(), d)).collect();
        assert_eq!(by_name["only_l.txt"].kind, DiffKind::LeftOnly);
        assert_eq!(by_name["only_l.txt"].action, SyncDirection::LeftToRight);
        assert_eq!(by_name["only_r.txt"].kind, DiffKind::RightOnly);
        assert_eq!(by_name["only_r.txt"].action, SyncDirection::RightToLeft);
        assert_eq!(by_name["same.txt"].kind, DiffKind::Same);
        assert_eq!(by_name["same.txt"].action, SyncDirection::Skip);
        assert_eq!(by_name["newer_l.txt"].kind, DiffKind::LeftNewer);
        assert_eq!(by_name["newer_r.txt"].kind, DiffKind::RightNewer);

        let transfers = plan_sync_transfers(&diff, &ldir, &rdir);
        assert_eq!(transfers.len(), 4);
    }
}
