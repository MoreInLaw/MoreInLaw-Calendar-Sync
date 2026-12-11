//! The storage the caller supplies. This crate has no database code: the
//! MoreInLaw-Online backend implements [`Store`] on its own tables.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

use crate::diff::Changes;
use crate::error::{Error, Result};
use crate::event::ExternalEvent;

///Fetch bookkeeping for one source
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncState {
    /// For `If-None-Match` on the next fetch
    pub etag: Option<String>,
    /// For `If-Modified-Since` on the next fetch
    pub last_modified: Option<String>,
    /// Last fully successful run. Drives the "last synced" warning
    pub last_ok: Option<DateTime<Utc>>,
    /// Last run that fetched and parsed the whole body (not a 304). Once this is a day old the
    /// next run fetches in full again, so recurring events keep expanding forward.
    pub last_full: Option<DateTime<Utc>>,
}

/// Applies one run's changes. A database store should do this in one transaction, so
/// readers never see half a schedule. If it fails, the next run diffs against whatever is
/// stored and repairs it.
///Where the blocks of each source are kept between runs.
pub trait Store: Send + Sync {
    ///The blocks currently stored for `source_id`
    fn load_blocks(
        &self,
        source_id: &str,
    ) -> impl Future<Output = Result<Vec<ExternalEvent>>> + Send;

    fn apply(&self, source_id: &str, changes: &Changes) -> impl Future<Output = Result<()>> + Send;

    fn load_state(&self, source_id: &str) -> impl Future<Output = Result<SyncState>> + Send;

    fn save_state(
        &self,
        source_id: &str,
        state: &SyncState,
    ) -> impl Future<Output = Result<()>> + Send;
}

/// A `Store` that keeps everything in memory. For `--dru-run`, tests and examples.
#[derive(Debug, Default)]
pub struct MemoryStore {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    blocks: HashMap<String, Vec<ExternalEvent>>,
    state: HashMap<String, SyncState>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| Error::Store("memory store lock poisoned".into()))
    }
}

impl Store for MemoryStore {
    async fn load_blocks(&self, source_id: &str) -> Result<Vec<ExternalEvent>> {
        Ok(self
            .lock()?
            .blocks
            .get(source_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn apply(&self, source_id: &str, changes: &Changes) -> Result<()> {
        let mut inner = self.lock()?;
        let list = inner.blocks.entry(source_id.to_owned()).or_default();
        list.retain(|e| {
            !changes
                .removed
                .iter()
                .chain(&changes.changed)
                .any(|gone| gone.key() == e.key())
        });
        list.extend(changes.added.iter().chain(&changes.changed).cloned());
        Ok(())
    }

    async fn load_state(&self, source_id: &str) -> Result<SyncState> {
        Ok(self
            .lock()?
            .state
            .get(source_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn save_state(&self, source_id: &str, state: &SyncState) -> Result<()> {
        self.lock()?
            .state
            .insert(source_id.to_owned(), state.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::diff;
    use crate::event::EventStatus;
    use chrono::TimeZone;

    fn ev(id: &str, hour: u32) -> ExternalEvent {
        ExternalEvent {
            source_id: "website".into(),
            external_id: id.into(),
            start: Utc.with_ymd_and_hms(2026, 12, 9, hour, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 9, hour + 1, 0, 0).unwrap(),
            all_day: false,
            status: EventStatus::Confirmed,
            detail: None,
        }
    }

    #[tokio::test]
    async fn applying_a_diff_twice_is_a_no_op() {
        let store = MemoryStore::new();
        let run1 = vec![ev("a", 9), ev("b", 11)];

        let changes = diff(&store.load_blocks("website").await.unwrap(), &run1);
        store.apply("website", &changes).await.unwrap();

        let again = diff(&store.load_blocks("website").await.unwrap(), &run1);
        assert!(again.is_empty());
    }

    #[tokio::test]
    async fn move_and_delete_are_applied() {
        let store = MemoryStore::new();
        let first = vec![ev("a", 9), ev("b", 11)];
        store.apply("website", &diff(&[], &first)).await.unwrap();

        let second = vec![ev("a", 10)]; // a moved, b deleted
        let stored = store.load_blocks("website").await.unwrap();
        store
            .apply("website", &diff(&stored, &second))
            .await
            .unwrap();

        assert_eq!(store.load_blocks("website").await.unwrap(), second);
    }

    #[tokio::test]
    async fn sources_are_kept_apart() {
        let store = MemoryStore::new();
        store.apply("one", &diff(&[], &[ev("a", 9)])).await.unwrap();
        assert!(store.load_blocks("two").await.unwrap().is_empty());
    }
}
