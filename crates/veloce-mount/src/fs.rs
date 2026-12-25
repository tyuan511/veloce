//! The filesystem behind the FUSE callbacks: a read-only or write-back-staged
//! read-write view of a `VfsProvider`. Written against plain paths and errno
//! values so every operation is unit-tested without a kernel driver.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime},
};

use bytes::Bytes;
use futures::{StreamExt, executor::block_on};
use vfs_core::{
    Error, FileEntry, VfsProvider, VfsUri,
    mountfs::{Cached, Node, NodeKind, child_path, clamp_read, parent_path},
};

#[derive(Default)]
struct Caches {
    listings: HashMap<String, Cached<Vec<FileEntry>>>,
    nodes: HashMap<String, Cached<Node>>,
}

struct StagedFile {
    bytes: Vec<u8>,
    dirty: bool,
    mtime: SystemTime,
}

pub struct RemoteFs {
    provider: Arc<dyn VfsProvider>,
    root: VfsUri,
    pub owner: (u32, u32),
    pub writable: bool,
    caches: Mutex<Caches>,
    /// In-memory write-back staging buffers flushed on `flush` / `release`.
    staging: Mutex<HashMap<String, StagedFile>>,
}

/// A positive errno, or the reason it could not be decided.
pub type Errno = i32;

fn errno(error: &Error) -> Errno {
    match error {
        Error::NotFound { .. } => libc::ENOENT,
        Error::PermissionDenied { .. } => libc::EACCES,
        Error::NotADirectory { .. } => libc::ENOTDIR,
        Error::AlreadyExists { .. } => libc::EEXIST,
        _ => libc::EIO,
    }
}

impl RemoteFs {
    pub fn new(
        provider: Arc<dyn VfsProvider>,
        root: VfsUri,
        owner: (u32, u32),
        writable: bool,
    ) -> Self {
        Self {
            provider,
            root,
            owner,
            writable,
            caches: Mutex::new(Caches::default()),
            staging: Mutex::new(HashMap::new()),
        }
    }

    /// The uri of `path` (relative to the mounted folder) on the provider.
    fn uri(&self, path: &str) -> VfsUri {
        let base = self.root.path.trim_end_matches('/');
        self.root.with_path(format!("{base}{path}"))
    }

    fn invalidate_path_and_parent(&self, path: &str) {
        if let Ok(mut caches) = self.caches.lock() {
            caches.nodes.remove(path);
            caches.listings.remove(path);
            caches.listings.remove(parent_path(path));
        }
    }

    /// The listing of a directory, from the cache while it is fresh, merged with
    /// any newly created or modified staged files not yet flushed to the backend.
    pub fn listing(&self, path: &str) -> Result<Vec<FileEntry>, Errno> {
        let now = Instant::now();
        let mut entries = if let Some(cached) = self
            .caches
            .lock()
            .map_err(|_| libc::EIO)?
            .listings
            .get(path)
            .filter(|cached| cached.is_fresh(now))
        {
            cached.value.clone()
        } else {
            let uri = self.uri(path);
            let fetched = block_on(async {
                let mut stream = self.provider.list_stream(&uri).await?;
                let mut all = Vec::new();
                while let Some(chunk) = stream.next().await {
                    all.extend(chunk?);
                }
                Ok::<_, Error>(all)
            })
            .map_err(|error| errno(&error))?;
            let mut caches = self.caches.lock().map_err(|_| libc::EIO)?;
            for entry in &fetched {
                if let Some(child) = child_path(path, &entry.name) {
                    caches.nodes.insert(
                        child,
                        Cached::new(Node::from_entry_with_mode(entry, self.writable), now),
                    );
                }
            }
            caches
                .listings
                .insert(path.to_string(), Cached::new(fetched.clone(), now));
            fetched
        };

        // Overlay unflushed staged files belonging to `path` so tools calling
        // `create()` followed by `readdir()` immediately see the new entry.
        if let Ok(staging) = self.staging.lock() {
            for (staged_path, staged) in staging.iter() {
                if parent_path(staged_path) != path {
                    continue;
                }
                let Some(name) = staged_path.rsplit('/').next().filter(|n| !n.is_empty()) else {
                    continue;
                };
                if let Some(existing) = entries.iter_mut().find(|e| e.name == name) {
                    existing.size = staged.bytes.len() as u64;
                    existing.modified = Some(staged.mtime);
                } else {
                    let mut entry =
                        FileEntry::new(self.uri(staged_path), name, vfs_core::FileKind::File);
                    entry.size = staged.bytes.len() as u64;
                    entry.modified = Some(staged.mtime);
                    entries.push(entry);
                }
            }
        }
        Ok(entries)
    }

    /// What `stat` says about `path`. Staged files win over cached remote attrs.
    pub fn node(&self, path: &str) -> Result<Node, Errno> {
        if path == "/" {
            return Ok(Node::dir_with_mode(self.writable));
        }
        if let Ok(staging) = self.staging.lock()
            && let Some(staged) = staging.get(path)
        {
            return Ok(Node {
                kind: NodeKind::File,
                size: staged.bytes.len() as u64,
                mtime: staged.mtime,
                perm: if self.writable { 0o644 } else { 0o444 },
            });
        }
        let now = Instant::now();
        {
            let caches = self.caches.lock().map_err(|_| libc::EIO)?;
            if let Some(cached) = caches.nodes.get(path).filter(|c| c.is_fresh(now)) {
                return Ok(cached.value.clone());
            }
            if caches
                .listings
                .get(parent_path(path))
                .is_some_and(|listing| listing.is_fresh(now))
            {
                return Err(libc::ENOENT);
            }
        }
        let entry = block_on(self.provider.stat(&self.uri(path))).map_err(|e| errno(&e))?;
        let node = Node::from_entry_with_mode(&entry, self.writable);
        self.caches
            .lock()
            .map_err(|_| libc::EIO)?
            .nodes
            .insert(path.to_string(), Cached::new(node.clone(), now));
        Ok(node)
    }

    /// Up to `size` bytes of the file at `offset`.
    pub fn read(&self, path: &str, offset: u64, size: u32) -> Result<Vec<u8>, Errno> {
        if let Ok(staging) = self.staging.lock()
            && let Some(staged) = staging.get(path)
        {
            let Some((start, length)) = clamp_read(staged.bytes.len() as u64, offset, size) else {
                return Ok(Vec::new());
            };
            let s = start as usize;
            let e = (start + length) as usize;
            return Ok(staged.bytes[s..e].to_vec());
        }
        let node = self.node(path)?;
        let Some((start, length)) = clamp_read(node.size, offset, size) else {
            return Ok(Vec::new());
        };
        let uri = self.uri(path);
        block_on(async {
            let mut stream = self.provider.read_stream(&uri, start, Some(length)).await?;
            let mut bytes = Vec::with_capacity(length as usize);
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            Ok::<_, Error>(bytes)
        })
        .map_err(|error| errno(&error))
    }

    // ---- write-back staging operations --------------------------------------

    fn require_writable(&self) -> Result<(), Errno> {
        if self.writable {
            Ok(())
        } else {
            Err(libc::EROFS)
        }
    }

    /// Ensure `path` is present in `self.staging`, fetching existing remote
    /// bytes if the file already exists on the backend.
    fn ensure_staged(&self, path: &str) -> Result<(), Errno> {
        if self
            .staging
            .lock()
            .map_err(|_| libc::EIO)?
            .contains_key(path)
        {
            return Ok(());
        }
        let uri = self.uri(path);
        let initial = match block_on(async {
            let mut stream = self.provider.read_stream(&uri, 0, None).await?;
            let mut out = Vec::new();
            while let Some(chunk) = stream.next().await {
                out.extend_from_slice(&chunk?);
            }
            Ok::<_, Error>(out)
        }) {
            Ok(bytes) => bytes,
            Err(Error::NotFound { .. }) => Vec::new(),
            Err(err) => return Err(errno(&err)),
        };
        self.staging.lock().map_err(|_| libc::EIO)?.insert(
            path.to_string(),
            StagedFile {
                bytes: initial,
                dirty: false,
                mtime: SystemTime::now(),
            },
        );
        Ok(())
    }

    /// Create a new empty file in the write-back staging buffer.
    pub fn create(&self, path: &str) -> Result<(), Errno> {
        self.require_writable()?;
        let now = SystemTime::now();
        self.staging.lock().map_err(|_| libc::EIO)?.insert(
            path.to_string(),
            StagedFile {
                bytes: Vec::new(),
                dirty: true,
                mtime: now,
            },
        );
        if let Ok(mut caches) = self.caches.lock() {
            caches.nodes.insert(
                path.to_string(),
                Cached::new(
                    Node {
                        kind: NodeKind::File,
                        size: 0,
                        mtime: now,
                        perm: 0o644,
                    },
                    Instant::now(),
                ),
            );
            caches.listings.remove(parent_path(path));
        }
        Ok(())
    }

    /// Write `data` at `offset` into the staged buffer for `path`.
    pub fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<usize, Errno> {
        self.require_writable()?;
        self.ensure_staged(path)?;
        let start = usize::try_from(offset).map_err(|_| libc::EFBIG)?;
        let end = start.checked_add(data.len()).ok_or(libc::EFBIG)?;
        let now = SystemTime::now();
        let new_len = {
            let mut staging = self.staging.lock().map_err(|_| libc::EIO)?;
            let staged = staging.entry(path.to_string()).or_insert_with(|| StagedFile {
                bytes: Vec::new(),
                dirty: true,
                mtime: now,
            });
            if staged.bytes.len() < end {
                staged.bytes.resize(end, 0);
            }
            staged.bytes[start..end].copy_from_slice(data);
            staged.dirty = true;
            staged.mtime = now;
            staged.bytes.len() as u64
        };
        if let Ok(mut caches) = self.caches.lock() {
            caches.nodes.insert(
                path.to_string(),
                Cached::new(
                    Node {
                        kind: NodeKind::File,
                        size: new_len,
                        mtime: now,
                        perm: 0o644,
                    },
                    Instant::now(),
                ),
            );
        }
        Ok(data.len())
    }

    /// Truncate or extend `path` to `size` bytes and flush immediately because
    /// the POSIX `truncate(2)` syscall never triggers a subsequent `release`.
    pub fn truncate(&self, path: &str, size: u64) -> Result<(), Errno> {
        self.require_writable()?;
        let new_len = usize::try_from(size).map_err(|_| libc::EFBIG)?;
        let now = SystemTime::now();
        if new_len == 0 {
            self.staging.lock().map_err(|_| libc::EIO)?.insert(
                path.to_string(),
                StagedFile {
                    bytes: Vec::new(),
                    dirty: true,
                    mtime: now,
                },
            );
        } else {
            self.ensure_staged(path)?;
            let mut staging = self.staging.lock().map_err(|_| libc::EIO)?;
            if let Some(staged) = staging.get_mut(path) {
                staged.bytes.resize(new_len, 0);
                staged.dirty = true;
                staged.mtime = now;
            }
        }
        if let Ok(mut caches) = self.caches.lock() {
            caches.nodes.insert(
                path.to_string(),
                Cached::new(
                    Node {
                        kind: NodeKind::File,
                        size,
                        mtime: now,
                        perm: 0o644,
                    },
                    Instant::now(),
                ),
            );
        }
        self.flush(path)
    }

    /// Flush dirty staged bytes for `path` atomically to the remote provider.
    pub fn flush(&self, path: &str) -> Result<(), Errno> {
        if !self.writable {
            return Ok(());
        }
        let payload = {
            let staging = self.staging.lock().map_err(|_| libc::EIO)?;
            match staging.get(path) {
                Some(staged) if staged.dirty => Some(staged.bytes.clone()),
                _ => None,
            }
        };
        let Some(bytes) = payload else {
            return Ok(());
        };
        let uri = self.uri(path);
        let len = bytes.len() as u64;
        block_on(async {
            let stream = Box::pin(futures::stream::once(async move { Ok(Bytes::from(bytes)) }));
            self.provider
                .write_stream(&uri, stream, Some(len), None)
                .await
        })
        .map_err(|err| errno(&err))?;

        if let Ok(mut staging) = self.staging.lock()
            && let Some(staged) = staging.get_mut(path)
        {
            staged.dirty = false;
        }
        self.invalidate_path_and_parent(path);
        Ok(())
    }

    /// Flush any pending writes and drop the staging buffer on file close.
    pub fn release(&self, path: &str) -> Result<(), Errno> {
        let res = self.flush(path);
        if res.is_ok()
            && let Ok(mut staging) = self.staging.lock()
        {
            staging.remove(path);
        }
        res
    }

    pub fn mkdir(&self, path: &str) -> Result<(), Errno> {
        self.require_writable()?;
        block_on(self.provider.create_dir(&self.uri(path))).map_err(|e| errno(&e))?;
        self.invalidate_path_and_parent(path);
        Ok(())
    }

    pub fn unlink(&self, path: &str) -> Result<(), Errno> {
        self.require_writable()?;
        if let Ok(mut staging) = self.staging.lock() {
            staging.remove(path);
        }
        block_on(self.provider.delete(&self.uri(path), false)).map_err(|e| errno(&e))?;
        self.invalidate_path_and_parent(path);
        Ok(())
    }

    pub fn rmdir(&self, path: &str) -> Result<(), Errno> {
        self.require_writable()?;
        block_on(self.provider.delete(&self.uri(path), true)).map_err(|e| errno(&e))?;
        self.invalidate_path_and_parent(path);
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), Errno> {
        self.require_writable()?;
        let _ = self.flush(from);
        if let Ok(mut staging) = self.staging.lock() {
            staging.remove(from);
            staging.remove(to);
        }
        block_on(self.provider.rename(&self.uri(from), &self.uri(to))).map_err(|e| errno(&e))?;
        self.invalidate_path_and_parent(from);
        self.invalidate_path_and_parent(to);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vfs_core::LocalProvider;

    fn make_fs(writable: bool) -> (tempfile::TempDir, RemoteFs) {
        let dir = tempfile::tempdir().unwrap();
        let fs = RemoteFs::new(
            Arc::new(LocalProvider::new()),
            VfsUri::local(dir.path()),
            (501, 20),
            writable,
        );
        (dir, fs)
    }

    #[test]
    fn read_only_mount_refuses_all_mutations_with_erofs() {
        let (_dir, fs) = make_fs(false);
        assert_eq!(fs.create("/a.txt"), Err(libc::EROFS));
        assert_eq!(fs.write("/a.txt", 0, b"hi"), Err(libc::EROFS));
        assert_eq!(fs.truncate("/a.txt", 0), Err(libc::EROFS));
        assert_eq!(fs.mkdir("/sub"), Err(libc::EROFS));
        assert_eq!(fs.unlink("/a.txt"), Err(libc::EROFS));
        assert_eq!(fs.rmdir("/sub"), Err(libc::EROFS));
        assert_eq!(fs.rename("/a.txt", "/b.txt"), Err(libc::EROFS));
    }

    #[test]
    fn writable_mount_stages_writes_flushes_and_supports_dirs_rename_delete() {
        let (dir, fs) = make_fs(true);

        fs.mkdir("/docs").unwrap();
        assert!(dir.path().join("docs").is_dir());

        fs.create("/docs/note.txt").unwrap();
        assert_eq!(fs.write("/docs/note.txt", 0, b"hello ").unwrap(), 6);
        assert_eq!(fs.write("/docs/note.txt", 6, b"world").unwrap(), 5);
        // Reads see staged bytes even before flush.
        assert_eq!(fs.read("/docs/note.txt", 0, 32).unwrap(), b"hello world");

        fs.release("/docs/note.txt").unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("docs/note.txt")).unwrap(),
            b"hello world"
        );

        fs.truncate("/docs/note.txt", 5).unwrap();
        fs.release("/docs/note.txt").unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("docs/note.txt")).unwrap(),
            b"hello"
        );

        fs.rename("/docs/note.txt", "/docs/renamed.txt").unwrap();
        assert!(dir.path().join("docs/renamed.txt").exists());

        fs.unlink("/docs/renamed.txt").unwrap();
        assert!(!dir.path().join("docs/renamed.txt").exists());

        fs.rmdir("/docs").unwrap();
        assert!(!dir.path().join("docs").exists());
    }

    #[test]
    fn listing_exposes_unflushed_created_files_and_truncate_persists_without_release() {
        let (dir, fs) = make_fs(true);

        // Create & write without flushing yet.
        fs.create("/draft.txt").unwrap();
        fs.write("/draft.txt", 0, b"12345678").unwrap();
        let names: Vec<String> = fs
            .listing("/")
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(names.contains(&"draft.txt".to_string()));

        // Truncate must persist directly to the backend without needing `release`.
        fs.truncate("/draft.txt", 4).unwrap();
        assert_eq!(std::fs::read(dir.path().join("draft.txt")).unwrap(), b"1234");
    }
}
