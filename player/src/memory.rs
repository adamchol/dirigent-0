//! A fresh checkout for each player. Only the session's memory stream survives handover.
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use dirigent_protocol::Event;
use tokio::sync::Mutex;

use crate::mirror::Mirror;

pub struct Memory {
    pub path: &'static Path,
    mirror: Mutex<Mirror>,
    _dir: tempfile::TempDir,
}

impl Memory {
    pub async fn open(state: &Path, log: Vec<Event>) -> anyhow::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("notes-")
            .tempdir_in(state.canonicalize()?)?;
        let path: &'static Path = Box::leak(dir.path().join("memory").into_boxed_path());
        fs::create_dir(path)?;
        // Keep the workspace codec and its consumers unaware of the memory stream.
        let files: Vec<_> = log
            .into_iter()
            .filter_map(|ev| match ev {
                Event::MemoryChanged {
                    commit,
                    parent,
                    part,
                    parts,
                    bundle,
                } => Some(Event::FilesChanged {
                    commit,
                    parent,
                    part,
                    parts,
                    bundle,
                }),
                _ => None,
            })
            .collect();
        let mirror = Mirror::open(&dir.path().join("repo"), path, &files).await?;
        mirror.restore().await?;
        Ok(Self {
            path,
            mirror: Mutex::new(mirror),
            _dir: dir,
        })
    }

    pub async fn snapshot(&self, why: &str) -> Vec<Event> {
        let mut mirror = self.mirror.lock().await;
        // Unlike a workspace, unused memory needs no initial empty commit. Once
        // notes exist, an empty directory may be a deletion and must be recorded.
        if self.path.canonicalize().as_deref().ok() != Some(self.path)
            || (!mirror.has_commit()
                && fs::read_dir(self.path).is_ok_and(|mut entries| entries.next().is_none()))
        {
            return Vec::new();
        }
        mirror
            .snapshot(why)
            .await
            .into_iter()
            .map(|ev| match ev {
                Event::FilesChanged {
                    commit,
                    parent,
                    part,
                    parts,
                    bundle,
                } => Event::MemoryChanged {
                    commit,
                    parent,
                    part,
                    parts,
                    bundle,
                },
                _ => unreachable!("mirror only produces file bundles"),
            })
            .collect()
    }

    pub fn index(&self) -> Option<String> {
        const LIMIT: usize = 12 * 1024;
        if self.path.canonicalize().ok()? != self.path {
            return None;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path.join("MEMORY.md"))
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take((LIMIT + 1) as u64).read_to_end(&mut bytes).ok()?;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if text.len() > LIMIT {
            text.truncate(text.floor_char_boundary(LIMIT));
            text.push_str("\n[truncated; read MEMORY.md for more]");
        }
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restore_edits_and_deletions_into_another_player() {
        let state = tempfile::tempdir().unwrap();
        let first = Memory::open(state.path(), vec![]).await.unwrap();
        assert!(first.snapshot("unused").await.is_empty());
        fs::write(first.path.join("MEMORY.md"), "first").unwrap();
        fs::write(first.path.join("topic.md"), "topic").unwrap();
        let mut log = first.snapshot("write").await;
        fs::write(first.path.join("MEMORY.md"), "second").unwrap();
        fs::remove_file(first.path.join("topic.md")).unwrap();
        log.extend(first.snapshot("edit").await);
        assert!(log.iter().all(|e| matches!(e, Event::MemoryChanged { .. })));
        drop(first);
        let next = Memory::open(state.path(), log).await.unwrap();
        assert_eq!(next.index().as_deref(), Some("second"));
        assert!(!next.path.join("topic.md").exists());
        assert!(next.snapshot("unchanged").await.is_empty());
        let index = next.path.join("MEMORY.md");
        fs::write(&index, "📝".repeat(5000)).unwrap();
        assert!(next.index().unwrap().len() < 13000);
        fs::remove_file(&index).unwrap();
        std::os::unix::fs::symlink(state.path(), index).unwrap();
        assert!(next.index().is_none());
    }
}
