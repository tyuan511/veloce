//! Finder-style type-ahead quick jump buffer.
//!
//! When the user chooses the Finder keyboard preset, typing plain letters while
//! focused on a pane jumps the cursor to the first entry whose name starts with
//! the typed prefix (falling back to substring match). Pausing for 800 ms
//! resets the buffer automatically.

use std::time::{Duration, Instant};

use vfs_core::FileEntry;

/// Idle duration after which a new keystroke starts a fresh prefix.
pub const RESET_AFTER: Duration = Duration::from_millis(800);

/// Pure state machine for type-ahead prefix matching.
#[derive(Debug, Clone, Default)]
pub struct TypeAhead {
    buffer: String,
    last_at: Option<Instant>,
}

impl TypeAhead {
    pub fn push(&mut self, text: &str, now: Instant) -> &str {
        if self
            .last_at
            .is_some_and(|at| now.saturating_duration_since(at) > RESET_AFTER)
        {
            self.buffer.clear();
        }
        self.buffer.push_str(text);
        self.last_at = Some(now);
        &self.buffer
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.last_at = None;
    }

    #[allow(dead_code)]
    pub fn query(&self) -> &str {
        &self.buffer
    }
}

/// Find the visible position in `visible` -> `entries` best matching `prefix`.
///
/// Prefers a case-insensitive prefix match starting after `from_position`
/// (wrapping around), then falls back to the first case-insensitive substring
/// match.
pub fn find_typeahead_position(
    entries: &[FileEntry],
    visible: &[usize],
    prefix: &str,
    from_position: Option<usize>,
) -> Option<usize> {
    let needle = prefix.trim().to_lowercase();
    if needle.is_empty() || visible.is_empty() {
        return None;
    }
    let len = visible.len();
    let start = from_position.map(|p| p % len).unwrap_or(0);

    // 1. Prefix match (starting from current cursor so repeated keystrokes stay intuitive).
    for offset in 0..len {
        let pos = (start + offset) % len;
        if let Some(entry) = visible.get(pos).and_then(|&idx| entries.get(idx))
            && entry.name.to_lowercase().starts_with(&needle)
        {
            return Some(pos);
        }
    }
    // 2. Fallback: substring match anywhere in the filename.
    for offset in 0..len {
        let pos = (start + offset) % len;
        if let Some(entry) = visible.get(pos).and_then(|&idx| entries.get(idx))
            && entry.name.to_lowercase().contains(&needle)
        {
            return Some(pos);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use vfs_core::{FileKind, VfsUri};

    fn entry(name: &str) -> FileEntry {
        FileEntry::new(VfsUri::local(format!("/tmp/{name}")), name, FileKind::File)
    }

    #[test]
    fn buffer_accumulates_within_timeout_and_resets_afterwards() {
        let mut ta = TypeAhead::default();
        let t0 = Instant::now();
        assert_eq!(ta.push("r", t0), "r");
        assert_eq!(ta.push("e", t0 + Duration::from_millis(200)), "re");
        assert_eq!(ta.push("c", t0 + Duration::from_millis(1200)), "c");
        ta.clear();
        assert!(ta.query().is_empty());
    }

    #[test]
    fn matches_prefix_first_then_substring_case_insensitively() {
        let entries = vec![
            entry("Cargo.toml"),
            entry("docs"),
            entry("README.md"),
            entry("src_readme.txt"),
        ];
        let visible = [0, 1, 2, 3];
        assert_eq!(
            find_typeahead_position(&entries, &visible, "read", None),
            Some(2)
        );
        assert_eq!(
            find_typeahead_position(&entries, &visible, "toml", None),
            Some(0)
        );
        assert_eq!(find_typeahead_position(&entries, &visible, "zzz", None), None);
    }
}
