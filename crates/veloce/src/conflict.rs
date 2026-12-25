//! Interactive file-conflict resolution queue for copy/move/paste/drop
//! operations when the destination already exists.
//!
//! Pure data structures and resolution rules live here and are unit-tested;
//! `workspace.rs` renders the floating Liquid Glass decision modal when the
//! queue is non-empty.

use std::{collections::VecDeque, time::SystemTime};

use vfs_core::{VfsUri, ops::ConflictPolicy};

use crate::clipboard::PasteOp;

/// Metadata about a single colliding source -> target operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictItem {
    pub source: VfsUri,
    pub target: VfsUri,
    pub source_size: Option<u64>,
    pub target_size: Option<u64>,
    pub source_modified: Option<SystemTime>,
    pub target_modified: Option<SystemTime>,
    pub is_move: bool,
}

/// Decision picked by the user in the conflict modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictDecision {
    Overwrite,
    Skip,
    KeepBoth,
    ReplaceIfNewer,
}

/// Resolved executable operation paired with the policy to apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOp {
    pub op: PasteOp,
    pub policy: ConflictPolicy,
}

/// Apply `decision` to `item`. Returns `None` when the item should be skipped.
pub fn resolve_conflict_item(
    item: &ConflictItem,
    decision: ConflictDecision,
) -> Option<ResolvedOp> {
    let policy = match decision {
        ConflictDecision::Skip => return None,
        ConflictDecision::Overwrite => ConflictPolicy::Overwrite,
        ConflictDecision::KeepBoth => ConflictPolicy::Rename,
        ConflictDecision::ReplaceIfNewer => match (item.source_modified, item.target_modified) {
            (Some(src), Some(dst)) if src > dst => ConflictPolicy::Overwrite,
            _ => return None,
        },
    };
    let op = if item.is_move {
        PasteOp::Move {
            from: item.source.clone(),
            to: item.target.clone(),
        }
    } else {
        PasteOp::Copy {
            from: item.source.clone(),
            to: item.target.clone(),
        }
    };
    Some(ResolvedOp { op, policy })
}

/// FIFO queue of pending conflicts awaiting user decisions.
#[derive(Debug, Clone, Default)]
pub struct ConflictQueue {
    items: VecDeque<ConflictItem>,
    pub apply_to_all: bool,
}

impl ConflictQueue {
    pub fn push(&mut self, item: ConflictItem) {
        self.items.push_back(item);
    }

    pub fn current(&self) -> Option<&ConflictItem> {
        self.items.front()
    }

    pub fn remaining(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Resolve either the front item or every remaining item when `apply_to_all`
    /// is checked, returning all resulting operations to dispatch.
    pub fn decide(&mut self, decision: ConflictDecision) -> Vec<ResolvedOp> {
        let mut out = Vec::new();
        if self.apply_to_all {
            while let Some(item) = self.items.pop_front() {
                if let Some(resolved) = resolve_conflict_item(&item, decision) {
                    out.push(resolved);
                }
            }
            self.apply_to_all = false;
        } else if let Some(item) = self.items.pop_front()
            && let Some(resolved) = resolve_conflict_item(&item, decision)
        {
            out.push(resolved);
        }
        out
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.apply_to_all = false;
    }
}

/// Partition planned local-target operations into non-colliding immediate ops
/// and colliding `ConflictItem`s (for `OnConflict::Ask`).
///
/// Only probes local targets synchronously on the background thread; remote
/// targets stay in the immediate list where the transfer engine applies its
/// fallback policy.
pub fn partition_local_conflicts(ops: Vec<PasteOp>) -> (Vec<PasteOp>, Vec<ConflictItem>) {
    let mut ready = Vec::new();
    let mut conflicts = Vec::new();
    for op in ops {
        let (from, to, is_move) = match &op {
            PasteOp::Copy { from, to } => (from, to, false),
            PasteOp::Move { from, to } => (from, to, true),
        };
        let Some(dst_path) = to.as_local_path() else {
            ready.push(op);
            continue;
        };
        if !dst_path.exists() {
            ready.push(op);
            continue;
        }
        let target_meta = std::fs::metadata(&dst_path).ok();
        let source_meta = from
            .as_local_path()
            .and_then(|p| std::fs::metadata(p).ok());
        conflicts.push(ConflictItem {
            source: from.clone(),
            target: to.clone(),
            source_size: source_meta.as_ref().map(|m| m.len()),
            target_size: target_meta.as_ref().map(|m| m.len()),
            source_modified: source_meta.and_then(|m| m.modified().ok()),
            target_modified: target_meta.and_then(|m| m.modified().ok()),
            is_move,
        });
    }
    (ready, conflicts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_item(src_newer: bool) -> ConflictItem {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let (src_t, dst_t) = if src_newer {
            (base + Duration::from_secs(60), base)
        } else {
            (base, base + Duration::from_secs(60))
        };
        ConflictItem {
            source: VfsUri::local("/src/a.txt"),
            target: VfsUri::local("/dst/a.txt"),
            source_size: Some(200),
            target_size: Some(100),
            source_modified: Some(src_t),
            target_modified: Some(dst_t),
            is_move: false,
        }
    }

    #[test]
    fn resolve_conflict_handles_all_four_decisions() {
        let newer = sample_item(true);
        let older = sample_item(false);

        assert!(resolve_conflict_item(&newer, ConflictDecision::Skip).is_none());
        assert_eq!(
            resolve_conflict_item(&newer, ConflictDecision::Overwrite)
                .unwrap()
                .policy,
            ConflictPolicy::Overwrite
        );
        assert_eq!(
            resolve_conflict_item(&newer, ConflictDecision::KeepBoth)
                .unwrap()
                .policy,
            ConflictPolicy::Rename
        );
        assert_eq!(
            resolve_conflict_item(&newer, ConflictDecision::ReplaceIfNewer)
                .unwrap()
                .policy,
            ConflictPolicy::Overwrite
        );
        assert!(resolve_conflict_item(&older, ConflictDecision::ReplaceIfNewer).is_none());
    }

    #[test]
    fn queue_applies_to_single_or_all_items() {
        let mut queue = ConflictQueue::default();
        queue.push(sample_item(true));
        queue.push(sample_item(false));
        assert_eq!(queue.remaining(), 2);

        let first = queue.decide(ConflictDecision::KeepBoth);
        assert_eq!(first.len(), 1);
        assert_eq!(queue.remaining(), 1);

        queue.push(sample_item(true));
        queue.apply_to_all = true;
        let rest = queue.decide(ConflictDecision::ReplaceIfNewer);
        assert_eq!(rest.len(), 1); // older skipped, newer kept
        assert!(queue.is_empty());
        assert!(!queue.apply_to_all);
    }

    #[test]
    fn partition_local_conflicts_separates_existing_targets() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("a.txt"), b"new").unwrap();
        std::fs::write(src.path().join("b.txt"), b"fresh").unwrap();
        std::fs::write(dst.path().join("a.txt"), b"old").unwrap();

        let ops = vec![
            PasteOp::Copy {
                from: VfsUri::local(src.path().join("a.txt")),
                to: VfsUri::local(dst.path().join("a.txt")),
            },
            PasteOp::Copy {
                from: VfsUri::local(src.path().join("b.txt")),
                to: VfsUri::local(dst.path().join("b.txt")),
            },
        ];
        let (ready, conflicts) = partition_local_conflicts(ops);
        assert_eq!(ready.len(), 1);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].target.file_name(), "a.txt");
    }
}
