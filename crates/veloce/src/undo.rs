//! Bounded undo stack for reversible filesystem operations (`⌘Z`).
//!
//! Pure data and planning live here so every rule — LIFO order, depth limit,
//! reverse ordering of batch renames, and local-trash safety — is unit-tested
//! without a window.

use std::collections::VecDeque;

use vfs_core::{VfsUri, ops::{ConflictPolicy, unique_path}};

use crate::clipboard::PasteOp;

/// Default maximum number of operations kept on the undo stack.
pub const DEFAULT_MAX_DEPTH: usize = 50;

/// Pre-resolved operations ready to dispatch alongside the exact safe Undo
/// records that will never trash or move a pre-existing unrelated file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeUndoPlan {
    pub dispatch: Vec<PasteOp>,
    pub undo_moves: Vec<(VfsUri, VfsUri)>,
    pub undo_local_copies: Vec<VfsUri>,
}

/// Resolve local destination collisions ahead of dispatch so the Undo stack
/// always records the exact newly created path rather than a colliding target:
/// - `Skip` on an existing local target drops the op (nothing created).
/// - `Overwrite` dispatches normally, but does NOT record a `LocalCopies` undo
///   entry because trashing the overwritten path would destroy user data.
/// - `Rename` (`KeepBoth`) pre-computes `unique_path` so both dispatch and undo
///   point at the exact new sibling (`foo 2.txt`).
pub fn plan_safe_undo_ops(ops: &[PasteOp], policy: ConflictPolicy) -> SafeUndoPlan {
    let mut dispatch = Vec::with_capacity(ops.len());
    let mut undo_moves = Vec::new();
    let mut undo_local_copies = Vec::new();
    let mut reserved_local: Vec<std::path::PathBuf> = Vec::new();

    for op in ops {
        match op {
            PasteOp::Move { from, to } => {
                if let Some(dst_path) = to.as_local_path() {
                    let collides = dst_path.exists() || reserved_local.contains(&dst_path);
                    if collides {
                        match policy {
                            ConflictPolicy::Skip => continue,
                            ConflictPolicy::Overwrite => {
                                reserved_local.push(dst_path);
                                dispatch.push(op.clone());
                            }
                            ConflictPolicy::Rename => {
                                let unique = pick_unique(&dst_path, &reserved_local);
                                let unique_uri = VfsUri::local(&unique);
                                reserved_local.push(unique);
                                undo_moves.push((from.clone(), unique_uri.clone()));
                                dispatch.push(PasteOp::Move {
                                    from: from.clone(),
                                    to: unique_uri,
                                });
                            }
                        }
                    } else {
                        reserved_local.push(dst_path);
                        undo_moves.push((from.clone(), to.clone()));
                        dispatch.push(op.clone());
                    }
                } else {
                    undo_moves.push((from.clone(), to.clone()));
                    dispatch.push(op.clone());
                }
            }
            PasteOp::Copy { from, to } => {
                if let Some(dst_path) = to.as_local_path() {
                    let collides = dst_path.exists() || reserved_local.contains(&dst_path);
                    if collides {
                        match policy {
                            ConflictPolicy::Skip => continue,
                            ConflictPolicy::Overwrite => {
                                // Never record overwritten files as trashable copies.
                                reserved_local.push(dst_path);
                                dispatch.push(op.clone());
                            }
                            ConflictPolicy::Rename => {
                                let unique = pick_unique(&dst_path, &reserved_local);
                                let unique_uri = VfsUri::local(&unique);
                                reserved_local.push(unique);
                                undo_local_copies.push(unique_uri.clone());
                                dispatch.push(PasteOp::Copy {
                                    from: from.clone(),
                                    to: unique_uri,
                                });
                            }
                        }
                    } else {
                        reserved_local.push(dst_path);
                        undo_local_copies.push(to.clone());
                        dispatch.push(op.clone());
                    }
                } else {
                    dispatch.push(op.clone());
                }
            }
        }
    }

    SafeUndoPlan {
        dispatch,
        undo_moves,
        undo_local_copies,
    }
}

fn pick_unique(base: &std::path::Path, reserved: &[std::path::PathBuf]) -> std::path::PathBuf {
    let mut candidate = unique_path(base);
    if !reserved.contains(&candidate) {
        return candidate;
    }
    let parent = base.parent().unwrap_or_else(|| std::path::Path::new("."));
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "untitled".to_string());
    let ext = base.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 2..10_000u32 {
        let name = match &ext {
            Some(ext) if !ext.is_empty() => format!("{stem} {n}.{ext}"),
            _ => format!("{stem} {n}"),
        };
        candidate = parent.join(name);
        if !candidate.exists() && !reserved.contains(&candidate) {
            return candidate;
        }
    }
    candidate
}

/// One reversible user action recorded on the undo stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoAction {
    /// A single rename from `from` to `to` (undo renames `to` back to `from`).
    Rename { from: VfsUri, to: VfsUri },
    /// One or more moves from `from` to `to` (undo moves each `to` back to `from`).
    Moves(Vec<(VfsUri, VfsUri)>),
    /// Newly created local copies (undo moves them to the OS Trash, never hard-deletes).
    LocalCopies(Vec<VfsUri>),
    /// Newly created local file or directory (undo moves it to the OS Trash).
    LocalCreate(VfsUri),
    /// Ordered list of `(from, to)` renames produced by Multi-Rename
    /// (undo replays them in reverse order to avoid collisions).
    BatchRename(Vec<(VfsUri, VfsUri)>),
}

impl UndoAction {
    /// Pairs `(current, original)` to execute when undoing a rename or move, in
    /// the exact reverse order they should be applied.
    pub fn reversed_pairs(&self) -> Vec<(VfsUri, VfsUri)> {
        match self {
            UndoAction::Rename { from, to } => vec![(to.clone(), from.clone())],
            UndoAction::Moves(pairs) | UndoAction::BatchRename(pairs) => pairs
                .iter()
                .rev()
                .map(|(from, to)| (to.clone(), from.clone()))
                .collect(),
            UndoAction::LocalCopies(_) | UndoAction::LocalCreate(_) => Vec::new(),
        }
    }

    /// Local URIs that should be moved to the OS Trash when undoing this action.
    pub fn trash_targets(&self) -> Vec<VfsUri> {
        match self {
            UndoAction::LocalCopies(uris) => uris
                .iter()
                .filter(|u| u.scheme.is_local())
                .cloned()
                .collect(),
            UndoAction::LocalCreate(uri) if uri.scheme.is_local() => vec![uri.clone()],
            _ => Vec::new(),
        }
    }
}

/// One entry on the undo stack, paired with a human-readable description for
/// the toast confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub label: String,
    pub action: UndoAction,
}

/// Bounded LIFO stack of undoable file operations.
#[derive(Debug, Clone)]
pub struct UndoStack {
    entries: VecDeque<UndoEntry>,
    max_depth: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_DEPTH)
    }
}

impl UndoStack {
    pub fn new(max_depth: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_depth: max_depth.max(1),
        }
    }

    pub fn push(&mut self, label: impl Into<String>, action: UndoAction) {
        if self.entries.len() >= self.max_depth {
            self.entries.pop_front();
        }
        self.entries.push_back(UndoEntry {
            label: label.into(),
            action,
        });
    }

    pub fn pop(&mut self) -> Option<UndoEntry> {
        self.entries.pop_back()
    }

    #[allow(dead_code)]
    pub fn peek_label(&self) -> Option<&str> {
        self.entries.back().map(|e| e.label.as_str())
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vfs_core::ProtocolScheme;

    #[test]
    fn stack_is_lifo_and_evicts_oldest_past_max_depth() {
        let mut stack = UndoStack::new(2);
        assert!(stack.is_empty());

        stack.push("first", UndoAction::LocalCreate(VfsUri::local("/tmp/1")));
        stack.push("second", UndoAction::LocalCreate(VfsUri::local("/tmp/2")));
        stack.push("third", UndoAction::LocalCreate(VfsUri::local("/tmp/3")));

        assert_eq!(stack.len(), 2);
        assert_eq!(stack.peek_label(), Some("third"));
        assert_eq!(stack.pop().unwrap().label, "third");
        assert_eq!(stack.pop().unwrap().label, "second");
        assert!(stack.pop().is_none());
    }

    #[test]
    fn batch_rename_reverses_order_for_collision_safe_undo() {
        let action = UndoAction::BatchRename(vec![
            (VfsUri::local("/d/a"), VfsUri::local("/d/b")),
            (VfsUri::local("/d/b"), VfsUri::local("/d/c")),
        ]);
        assert_eq!(
            action.reversed_pairs(),
            vec![
                (VfsUri::local("/d/c"), VfsUri::local("/d/b")),
                (VfsUri::local("/d/b"), VfsUri::local("/d/a")),
            ]
        );
    }

    #[test]
    fn trash_targets_only_include_local_uris() {
        let action = UndoAction::LocalCopies(vec![
            VfsUri::local("/tmp/copy.txt"),
            VfsUri::remote(ProtocolScheme::S3, "1", "/copy.txt"),
        ]);
        assert_eq!(action.trash_targets(), vec![VfsUri::local("/tmp/copy.txt")]);
    }

    #[test]
    fn safe_undo_plan_never_marks_preexisting_or_overwritten_files_for_trash() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        let existing = dir.path().join("target.txt");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(&existing, b"original").unwrap();

        let op = PasteOp::Copy {
            from: VfsUri::local(&src),
            to: VfsUri::local(&existing),
        };

        // KeepBoth pre-resolves to `target 2.txt` so undo only trashes the new copy.
        let keep = plan_safe_undo_ops(std::slice::from_ref(&op), ConflictPolicy::Rename);
        assert_eq!(keep.dispatch.len(), 1);
        assert_eq!(
            keep.undo_local_copies,
            vec![VfsUri::local(dir.path().join("target 2.txt"))]
        );

        // Overwrite dispatches, but refuses to record `target.txt` for trashing.
        let over = plan_safe_undo_ops(std::slice::from_ref(&op), ConflictPolicy::Overwrite);
        assert_eq!(over.dispatch.len(), 1);
        assert!(over.undo_local_copies.is_empty());

        // Skip drops the colliding op completely.
        let skip = plan_safe_undo_ops(std::slice::from_ref(&op), ConflictPolicy::Skip);
        assert!(skip.dispatch.is_empty());
        assert!(skip.undo_local_copies.is_empty());
    }
}
