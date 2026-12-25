//! The in-app file clipboard, with Windows Explorer semantics and full VFS
//! support: Cut marks files (local or remote), Copy remembers them, and Paste
//! moves (after Cut) or copies them into any local or remote folder.
//!
//! Pure data and planning, so the rules are testable without a window.

use std::path::Path;

use vfs_core::{VfsUri, ops::copy_path};

/// One filesystem or cross-protocol transfer job produced by a paste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteOp {
    Copy { from: VfsUri, to: VfsUri },
    Move { from: VfsUri, to: VfsUri },
}

#[derive(Debug, Clone, Default)]
pub struct FileClipboard {
    uris: Vec<VfsUri>,
    /// Cut (move on paste) rather than copy.
    cut: bool,
}

impl FileClipboard {
    pub fn copy(uris: Vec<VfsUri>) -> Self {
        Self { uris, cut: false }
    }

    pub fn cut(uris: Vec<VfsUri>) -> Self {
        Self { uris, cut: true }
    }

    pub fn is_empty(&self) -> bool {
        self.uris.is_empty()
    }

    pub fn is_cut(&self) -> bool {
        self.cut
    }

    /// URIs to draw dimmed: Explorer fades cut files until they are pasted.
    pub fn cut_uris(&self) -> &[VfsUri] {
        if self.cut { &self.uris } else { &[] }
    }

    /// What pasting into `dir` should do.
    ///
    /// - Cut into the folder the files already live in does nothing.
    /// - Copy into their own folder makes `name - Copy`, like Explorer.
    /// - A folder is never pasted into itself or a descendant on the same backend,
    ///   which would recurse forever.
    pub fn plan_paste(&self, dir: &VfsUri) -> Vec<PasteOp> {
        let mut ops = Vec::new();
        for from in &self.uris {
            let name = from.file_name();
            if name.is_empty() || name == "/" {
                continue;
            }
            if is_same_or_descendant(dir, from) {
                continue;
            }
            let same_folder = from.parent().as_ref() == Some(dir);
            match (self.cut, same_folder) {
                (true, true) => {}
                (true, false) => ops.push(PasteOp::Move {
                    from: from.clone(),
                    to: dir.join(name),
                }),
                (false, true) => ops.push(PasteOp::Copy {
                    from: from.clone(),
                    to: copy_uri_target(from),
                }),
                (false, false) => ops.push(PasteOp::Copy {
                    from: from.clone(),
                    to: dir.join(name),
                }),
            }
        }
        ops
    }

    /// Explorer empties the clipboard after a cut-paste (the files moved), but
    /// keeps a copy around so it can be pasted again.
    pub fn after_paste(self) -> Self {
        if self.cut { Self::default() } else { self }
    }
}

/// Whether `dir` is `ancestor` itself or strictly inside `ancestor` on the same
/// backend (scheme + connection).
pub fn is_same_or_descendant(dir: &VfsUri, ancestor: &VfsUri) -> bool {
    if dir.scheme != ancestor.scheme || dir.connection_id != ancestor.connection_id {
        return false;
    }
    if dir.path == ancestor.path {
        return true;
    }
    if ancestor.path == "/" {
        return true;
    }
    dir.path
        .strip_prefix(&ancestor.path)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Target URI when copying `from` into its own directory (`name - Copy.ext`).
/// Local paths probe the disk for the first free suffix; remote URIs append
/// ` - Copy` (and the transfer engine handles any further collision via policy).
pub fn copy_uri_target(from: &VfsUri) -> VfsUri {
    if let Some(local) = from.as_local_path() {
        return VfsUri::local(copy_path(&local));
    }
    let parent = from.parent().unwrap_or_else(|| from.with_path("/"));
    let name = from.file_name();
    let copy_name = append_copy_suffix(name);
    parent.join(&copy_name)
}

fn append_copy_suffix(name: &str) -> String {
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str());
    let ext = path.extension().and_then(|s| s.to_str());
    match (stem, ext) {
        (Some(stem), Some(ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("{stem} - Copy.{ext}")
        }
        _ => format!("{name} - Copy"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use vfs_core::ProtocolScheme;

    fn local_uris(names: &[&str], dir: &Path) -> Vec<VfsUri> {
        names
            .iter()
            .map(|name| VfsUri::local(dir.join(name)))
            .collect()
    }

    #[test]
    fn copy_into_another_folder_keeps_names() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let clip = FileClipboard::copy(local_uris(&["a.txt"], src.path()));
        assert_eq!(
            clip.plan_paste(&VfsUri::local(dst.path())),
            [PasteOp::Copy {
                from: VfsUri::local(src.path().join("a.txt")),
                to: VfsUri::local(dst.path().join("a.txt"))
            }]
        );
    }

    #[test]
    fn cut_into_another_folder_moves() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let clip = FileClipboard::cut(local_uris(&["a.txt"], src.path()));
        assert!(matches!(
            clip.plan_paste(&VfsUri::local(dst.path())).as_slice(),
            [PasteOp::Move { .. }]
        ));
    }

    #[test]
    fn cut_into_its_own_folder_does_nothing() {
        let src = tempfile::tempdir().unwrap();
        let clip = FileClipboard::cut(local_uris(&["a.txt"], src.path()));
        assert!(clip.plan_paste(&VfsUri::local(src.path())).is_empty());
    }

    #[test]
    fn copy_into_its_own_folder_makes_a_dash_copy() {
        let src = tempfile::tempdir().unwrap();
        fs::write(src.path().join("a.txt"), b"x").unwrap();
        let clip = FileClipboard::copy(local_uris(&["a.txt"], src.path()));
        assert_eq!(
            clip.plan_paste(&VfsUri::local(src.path())),
            [PasteOp::Copy {
                from: VfsUri::local(src.path().join("a.txt")),
                to: VfsUri::local(src.path().join("a - Copy.txt"))
            }]
        );
    }

    #[test]
    fn a_folder_is_never_pasted_into_itself_or_a_descendant() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("proj");
        let inner = folder.join("sub");
        fs::create_dir_all(&inner).unwrap();
        let clip = FileClipboard::copy(vec![VfsUri::local(&folder)]);
        assert!(clip.plan_paste(&VfsUri::local(&folder)).is_empty());
        assert!(clip.plan_paste(&VfsUri::local(&inner)).is_empty());
        assert_eq!(clip.plan_paste(&VfsUri::local(root.path())).len(), 1);
    }

    #[test]
    fn supports_cross_protocol_and_same_remote_folder_paste() {
        let remote_file = VfsUri::remote(ProtocolScheme::S3, "1", "/assets/logo.png");
        let remote_dir = VfsUri::remote(ProtocolScheme::S3, "1", "/assets");
        let other_remote = VfsUri::remote(ProtocolScheme::Sftp, "2", "/var/www");

        // Same remote folder copy gets ` - Copy` suffix.
        let clip = FileClipboard::copy(vec![remote_file.clone()]);
        assert_eq!(
            clip.plan_paste(&remote_dir),
            [PasteOp::Copy {
                from: remote_file.clone(),
                to: VfsUri::remote(ProtocolScheme::S3, "1", "/assets/logo - Copy.png"),
            }]
        );

        // Cross-protocol S3 -> SFTP copy keeps original name.
        assert_eq!(
            clip.plan_paste(&other_remote),
            [PasteOp::Copy {
                from: remote_file.clone(),
                to: VfsUri::remote(ProtocolScheme::Sftp, "2", "/var/www/logo.png"),
            }]
        );

        // Different connection with identical path is NOT considered a descendant.
        let sftp_same_path = VfsUri::remote(ProtocolScheme::Sftp, "2", "/assets");
        assert!(!is_same_or_descendant(&sftp_same_path, &remote_dir));
    }

    #[test]
    fn remote_folder_cannot_be_pasted_into_its_descendant() {
        let folder = VfsUri::remote(ProtocolScheme::Sftp, "1", "/srv/app");
        let child = VfsUri::remote(ProtocolScheme::Sftp, "1", "/srv/app/logs");
        let sibling = VfsUri::remote(ProtocolScheme::Sftp, "1", "/srv/app2");
        assert!(is_same_or_descendant(&child, &folder));
        assert!(!is_same_or_descendant(&sibling, &folder));
    }

    #[test]
    fn only_cut_files_are_reported_for_dimming() {
        let dir = Path::new("/x");
        assert!(
            FileClipboard::copy(local_uris(&["a"], dir))
                .cut_uris()
                .is_empty()
        );
        assert_eq!(
            FileClipboard::cut(local_uris(&["a"], dir)).cut_uris().len(),
            1
        );
    }

    #[test]
    fn cut_clears_after_paste_but_copy_stays() {
        let dir = Path::new("/x");
        assert!(
            FileClipboard::cut(local_uris(&["a"], dir))
                .after_paste()
                .is_empty()
        );
        assert!(
            !FileClipboard::copy(local_uris(&["a"], dir))
                .after_paste()
                .is_empty()
        );
    }

    #[test]
    fn empty_clipboard_plans_nothing() {
        assert!(
            FileClipboard::default()
                .plan_paste(&VfsUri::local("/x"))
                .is_empty()
        );
        assert!(FileClipboard::default().is_empty());
    }
}
