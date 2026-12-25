//! Stale-While-Revalidate (SWR) LRU cache for remote directory listings.
//!
//! Remote folders (SFTP, S3, WebDAV) feel sluggish when every Back/Forward or
//! revisit waits on a full network round-trip. Caching the last listing lets
//! the UI paint in <1 ms while a background refresh updates the pane in place,
//! and mutations invalidate the affected directory immediately.

use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::{entry::FileEntry, uri::VfsUri};

/// Default number of remote directories kept in memory.
pub const DEFAULT_MAX_DIRS: usize = 256;

/// Default freshness window before a cached listing is treated as stale.
pub const DEFAULT_TTL: Duration = Duration::from_secs(30);

/// Result of looking up a remote directory in the SWR cache.
#[derive(Debug, Clone)]
pub struct CachedListing {
    pub entries: Vec<FileEntry>,
    pub is_stale: bool,
}

struct Entry {
    entries: Vec<FileEntry>,
    stored_at: Instant,
}

struct Inner {
    map: HashMap<VfsUri, Entry>,
    order: VecDeque<VfsUri>,
    max_dirs: usize,
    ttl: Duration,
}

/// Thread-safe LRU + TTL directory listing cache for remote URIs.
pub struct RemoteDirCache {
    inner: Mutex<Inner>,
}

impl Default for RemoteDirCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_DIRS, DEFAULT_TTL)
    }
}

impl RemoteDirCache {
    pub fn new(max_dirs: usize, ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(Inner {
                map: HashMap::new(),
                order: VecDeque::new(),
                max_dirs: max_dirs.max(1),
                ttl,
            }),
        }
    }

    /// Look up `dir`. Always returns the last snapshot if present (marking
    /// whether it is past `ttl`), so callers can paint immediately and
    /// revalidate in the background.
    pub fn get(&self, dir: &VfsUri) -> Option<CachedListing> {
        self.get_at(dir, Instant::now())
    }

    pub fn get_at(&self, dir: &VfsUri, now: Instant) -> Option<CachedListing> {
        let mut inner = self.inner.lock().ok()?;
        let ttl = inner.ttl;
        let snapshot = inner.map.get(dir).map(|e| CachedListing {
            entries: e.entries.clone(),
            is_stale: now.saturating_duration_since(e.stored_at) >= ttl,
        })?;
        // Touch LRU order.
        if let Some(pos) = inner.order.iter().position(|u| u == dir) {
            inner.order.remove(pos);
        }
        inner.order.push_back(dir.clone());
        Some(snapshot)
    }

    /// Insert or refresh a directory listing snapshot.
    pub fn put(&self, dir: VfsUri, entries: Vec<FileEntry>) {
        self.put_at(dir, entries, Instant::now());
    }

    pub fn put_at(&self, dir: VfsUri, entries: Vec<FileEntry>, now: Instant) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if let Some(pos) = inner.order.iter().position(|u| u == &dir) {
            inner.order.remove(pos);
        }
        inner.map.insert(
            dir.clone(),
            Entry {
                entries,
                stored_at: now,
            },
        );
        inner.order.push_back(dir);
        while inner.order.len() > inner.max_dirs {
            if let Some(evicted) = inner.order.pop_front() {
                inner.map.remove(&evicted);
            }
        }
    }

    /// Drop a single directory from the cache (e.g. after rename/delete/upload).
    pub fn invalidate(&self, dir: &VfsUri) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner.map.remove(dir);
        inner.order.retain(|u| u != dir);
    }

    /// Drop every cached listing belonging to a connection (e.g. when a
    /// connection is edited, removed or reconnected).
    pub fn invalidate_connection(&self, connection_id: &str) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner
            .map
            .retain(|u, _| u.connection_id.as_deref() != Some(connection_id));
        inner
            .order
            .retain(|u| u.connection_id.as_deref() != Some(connection_id));
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|i| i.map.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{entry::FileKind, uri::ProtocolScheme};

    fn dummy_entry(uri: VfsUri) -> FileEntry {
        FileEntry {
            name: uri.file_name().to_string(),
            uri,
            kind: FileKind::File,
            size: 10,
            modified: None,
            created: None,
            permissions: None,
            mime_type: None,
        }
    }

    #[test]
    fn returns_fresh_then_stale_after_ttl() {
        let cache = RemoteDirCache::new(4, Duration::from_secs(10));
        let dir = VfsUri::remote(ProtocolScheme::S3, "1", "/logs");
        let t0 = Instant::now();
        cache.put_at(dir.clone(), vec![dummy_entry(dir.join("a.log"))], t0);

        let hit = cache.get_at(&dir, t0 + Duration::from_secs(5)).unwrap();
        assert!(!hit.is_stale);
        assert_eq!(hit.entries.len(), 1);

        let stale = cache.get_at(&dir, t0 + Duration::from_secs(12)).unwrap();
        assert!(stale.is_stale);
        assert_eq!(stale.entries.len(), 1);
    }

    #[test]
    fn evicts_least_recently_used_and_invalidates_by_connection() {
        let cache = RemoteDirCache::new(2, Duration::from_secs(60));
        let a = VfsUri::remote(ProtocolScheme::Sftp, "1", "/a");
        let b = VfsUri::remote(ProtocolScheme::Sftp, "1", "/b");
        let c = VfsUri::remote(ProtocolScheme::S3, "2", "/c");
        let now = Instant::now();

        cache.put_at(a.clone(), vec![], now);
        cache.put_at(b.clone(), vec![], now);
        // Touch `a` so `b` becomes LRU.
        assert!(cache.get_at(&a, now).is_some());
        cache.put_at(c.clone(), vec![], now);

        assert!(cache.get_at(&a, now).is_some());
        assert!(cache.get_at(&b, now).is_none());
        assert!(cache.get_at(&c, now).is_some());

        cache.invalidate_connection("1");
        assert!(cache.get_at(&a, now).is_none());
        assert!(cache.get_at(&c, now).is_some());
    }
}
