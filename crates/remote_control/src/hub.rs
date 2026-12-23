use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::{ConversationSummary, EntrySnapshot};

/// How many entries a first load or a "load older" request returns.
pub const PAGE_SIZE: usize = 60;
const REMEMBERED_REQUEST_IDS: usize = 64;

/// Shared state between Zed's foreground thread, which pushes snapshots, and the server's
/// request threads, which only read. Reads therefore never wait on the UI thread.
///
/// Every change takes a new revision from one counter, so a client's "since" value orders
/// against the list, each conversation and each entry alike.
pub struct Hub {
    state: Mutex<HubState>,
    changed: Condvar,
}

#[derive(Default)]
struct HubState {
    revision: u64,
    list_revision: u64,
    closed: bool,
    last_activity: Option<Instant>,
    conversations: Vec<ConversationSummary>,
    details: HashMap<String, ConversationDetails>,
    request_ids: HashMap<String, VecDeque<String>>,
}

struct ConversationDetails {
    revision: u64,
    reset_revision: u64,
    entries: Vec<RevisedEntry>,
}

struct RevisedEntry {
    revision: u64,
    entry: EntrySnapshot,
}

pub enum EntriesUpdate {
    Reset(Vec<EntrySnapshot>),
    /// Entries at the given indices changed; the conversation now has `len` entries.
    Patch {
        len: usize,
        changed: Vec<(usize, EntrySnapshot)>,
    },
}

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub version: u64,
    pub conversations: Vec<ConversationSummary>,
}

#[derive(Debug, Serialize)]
pub struct IndexedEntry {
    pub index: usize,
    pub entry: EntrySnapshot,
}

#[derive(Debug, Serialize)]
pub struct ConversationResponse {
    pub version: u64,
    /// When true the client must drop what it has and keep only these entries.
    pub full: bool,
    pub total: usize,
    pub summary: ConversationSummary,
    pub entries: Vec<IndexedEntry>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WaitError {
    NotFound,
    Closed,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(HubState::default()),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_conversations(&self, conversations: Vec<ConversationSummary>) {
        let mut state = self.lock();
        if state.conversations == conversations {
            return;
        }
        state.revision += 1;
        let revision = state.revision;
        state.list_revision = revision;
        for summary in &conversations {
            let summary_changed = state
                .conversations
                .iter()
                .find(|old| old.id == summary.id)
                .is_none_or(|old| old != summary);
            if summary_changed && let Some(details) = state.details.get_mut(&summary.id) {
                details.revision = revision;
            }
        }
        state
            .details
            .retain(|id, _| conversations.iter().any(|summary| &summary.id == id));
        state
            .request_ids
            .retain(|id, _| conversations.iter().any(|summary| &summary.id == id));
        state.conversations = conversations;
        drop(state);
        self.changed.notify_all();
    }

    pub fn update_entries(&self, conversation_id: &str, update: EntriesUpdate) {
        let mut state = self.lock();
        let current_revision = state.revision;
        let next_revision = current_revision + 1;
        let details = state
            .details
            .entry(conversation_id.to_string())
            .or_insert_with(|| ConversationDetails {
                revision: current_revision,
                reset_revision: current_revision,
                entries: Vec::new(),
            });
        let changed = match update {
            EntriesUpdate::Reset(entries) => {
                let unchanged = details.entries.len() == entries.len()
                    && details
                        .entries
                        .iter()
                        .zip(&entries)
                        .all(|(old, new)| &old.entry == new);
                if unchanged {
                    false
                } else {
                    details.reset_revision = next_revision;
                    details.entries = entries
                        .into_iter()
                        .map(|entry| RevisedEntry {
                            revision: next_revision,
                            entry,
                        })
                        .collect();
                    true
                }
            }
            EntriesUpdate::Patch { len, changed } => {
                let mut any_changed = false;
                if len < details.entries.len() {
                    details.entries.truncate(len);
                    details.reset_revision = next_revision;
                    any_changed = true;
                }
                while details.entries.len() < len {
                    details.entries.push(RevisedEntry {
                        revision: next_revision,
                        entry: EntrySnapshot::placeholder(),
                    });
                    any_changed = true;
                }
                for (index, entry) in changed {
                    let Some(slot) = details.entries.get_mut(index) else {
                        continue;
                    };
                    if slot.entry != entry {
                        slot.entry = entry;
                        slot.revision = next_revision;
                        any_changed = true;
                    }
                }
                any_changed
            }
        };
        if changed {
            details.revision = next_revision;
            state.revision = next_revision;
            drop(state);
            self.changed.notify_all();
        }
    }

    /// True when no client has asked for anything within `threshold`, so Zed can skip
    /// building snapshots nobody reads.
    pub fn is_idle(&self, threshold: Duration) -> bool {
        self.lock()
            .last_activity
            .is_none_or(|last_activity| last_activity.elapsed() > threshold)
    }

    /// Wakes every waiting request so it can return; later waits return at once.
    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    /// Waits until the conversation list changes after `since`, or until `timeout`.
    /// `Ok(None)` means nothing changed.
    pub fn wait_for_list(
        &self,
        since: u64,
        timeout: Duration,
    ) -> Result<Option<ListResponse>, WaitError> {
        self.wait(timeout, |state| {
            if since == 0 || state.list_revision > since || since > state.revision {
                Some(Ok(ListResponse {
                    version: state.revision,
                    conversations: state.conversations.clone(),
                }))
            } else {
                None
            }
        })
    }

    /// Waits until the conversation changes after `since`, or until `timeout`.
    ///
    /// `since == 0`, a reset after `since`, or a `since` from before a Zed restart returns the
    /// last [`PAGE_SIZE`] entries with `full: true`; otherwise only entries changed after
    /// `since` come back.
    pub fn wait_for_conversation(
        &self,
        conversation_id: &str,
        since: u64,
        timeout: Duration,
    ) -> Result<Option<ConversationResponse>, WaitError> {
        self.wait(timeout, |state| {
            let Some(summary) = state
                .conversations
                .iter()
                .find(|summary| summary.id == conversation_id)
            else {
                return Some(Err(WaitError::NotFound));
            };
            let empty = ConversationDetails {
                revision: 0,
                reset_revision: 0,
                entries: Vec::new(),
            };
            let details = state.details.get(conversation_id).unwrap_or(&empty);
            let restarted = since > state.revision;
            let full = since == 0 || restarted || details.reset_revision > since;
            if !full && details.revision <= since {
                return None;
            }
            let total = details.entries.len();
            let entries = if full {
                details
                    .entries
                    .iter()
                    .enumerate()
                    .skip(total.saturating_sub(PAGE_SIZE))
                    .map(|(index, revised)| IndexedEntry {
                        index,
                        entry: revised.entry.clone(),
                    })
                    .collect()
            } else {
                details
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, revised)| revised.revision > since)
                    .map(|(index, revised)| IndexedEntry {
                        index,
                        entry: revised.entry.clone(),
                    })
                    .collect()
            };
            Some(Ok(ConversationResponse {
                version: state.revision,
                full,
                total,
                summary: summary.clone(),
                entries,
            }))
        })
    }

    /// The [`PAGE_SIZE`] entries before `before`, for "load older".
    pub fn older_entries(
        &self,
        conversation_id: &str,
        before: usize,
    ) -> Result<ConversationResponse, WaitError> {
        let mut state = self.lock();
        state.last_activity = Some(Instant::now());
        let summary = state
            .conversations
            .iter()
            .find(|summary| summary.id == conversation_id)
            .ok_or(WaitError::NotFound)?;
        let entries = state
            .details
            .get(conversation_id)
            .map(|details| {
                let end = before.min(details.entries.len());
                let start = end.saturating_sub(PAGE_SIZE);
                details.entries[start..end]
                    .iter()
                    .enumerate()
                    .map(|(offset, revised)| IndexedEntry {
                        index: start + offset,
                        entry: revised.entry.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ConversationResponse {
            version: state.revision,
            full: false,
            total: state
                .details
                .get(conversation_id)
                .map_or(0, |details| details.entries.len()),
            summary: summary.clone(),
            entries,
        })
    }

    /// Reserves a client request id for a conversation. Returns false when the id was
    /// already seen, so a retried request is not applied twice.
    pub fn reserve_request_id(&self, conversation_id: &str, request_id: &str) -> bool {
        let mut state = self.lock();
        let ids = state
            .request_ids
            .entry(conversation_id.to_string())
            .or_default();
        if ids.iter().any(|id| id == request_id) {
            return false;
        }
        if ids.len() >= REMEMBERED_REQUEST_IDS {
            ids.pop_front();
        }
        ids.push_back(request_id.to_string());
        true
    }

    /// Forgets a reserved id after the action definitely failed, so the client may retry.
    pub fn release_request_id(&self, conversation_id: &str, request_id: &str) {
        let mut state = self.lock();
        if let Some(ids) = state.request_ids.get_mut(conversation_id) {
            ids.retain(|id| id != request_id);
        }
    }

    fn wait<T>(
        &self,
        timeout: Duration,
        mut check: impl FnMut(&HubState) -> Option<Result<T, WaitError>>,
    ) -> Result<Option<T>, WaitError> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        state.last_activity = Some(Instant::now());
        loop {
            if state.closed {
                return Err(WaitError::Closed);
            }
            if let Some(result) = check(&state) {
                return result.map(Some);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            state = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConversationStatus, EntryKind};
    use std::sync::Arc;

    fn summary(id: &str, title: &str) -> ConversationSummary {
        ConversationSummary {
            id: id.to_string(),
            title: title.to_string(),
            project: "progetto".to_string(),
            status: ConversationStatus::Idle,
            permission: None,
            input: None,
        }
    }

    fn text_entry(text: &str) -> EntrySnapshot {
        EntrySnapshot {
            kind: EntryKind::Assistant,
            text: text.to_string(),
            thought: false,
            tool: None,
        }
    }

    const NO_WAIT: Duration = Duration::ZERO;

    #[test]
    fn list_waits_only_for_real_changes() -> Result<(), WaitError> {
        let hub = Hub::new();
        hub.set_conversations(vec![summary("a", "Uno")]);
        let first = hub.wait_for_list(0, NO_WAIT)?.ok_or(WaitError::NotFound)?;
        assert_eq!(first.conversations.len(), 1);
        hub.set_conversations(vec![summary("a", "Uno")]);
        assert!(hub.wait_for_list(first.version, NO_WAIT)?.is_none());
        hub.set_conversations(vec![summary("a", "Due")]);
        let second = hub
            .wait_for_list(first.version, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        assert_eq!(second.conversations[0].title, "Due");
        Ok(())
    }

    #[test]
    fn conversation_returns_only_changed_entries() -> Result<(), WaitError> {
        let hub = Hub::new();
        hub.set_conversations(vec![summary("a", "Uno")]);
        hub.update_entries(
            "a",
            EntriesUpdate::Reset(vec![text_entry("uno"), text_entry("due")]),
        );
        let full = hub
            .wait_for_conversation("a", 0, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        assert!(full.full);
        assert_eq!(full.entries.len(), 2);

        hub.update_entries(
            "a",
            EntriesUpdate::Patch {
                len: 3,
                changed: vec![(1, text_entry("due")), (2, text_entry("tre"))],
            },
        );
        let patch = hub
            .wait_for_conversation("a", full.version, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        assert!(!patch.full);
        assert_eq!(patch.total, 3);
        assert_eq!(patch.entries.len(), 1);
        assert_eq!(patch.entries[0].index, 2);

        assert!(
            hub.wait_for_conversation("a", patch.version, NO_WAIT)?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn truncation_forces_a_full_reload() -> Result<(), WaitError> {
        let hub = Hub::new();
        hub.set_conversations(vec![summary("a", "Uno")]);
        hub.update_entries(
            "a",
            EntriesUpdate::Reset(vec![text_entry("uno"), text_entry("due")]),
        );
        let before = hub
            .wait_for_conversation("a", 0, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        hub.update_entries(
            "a",
            EntriesUpdate::Patch {
                len: 1,
                changed: Vec::new(),
            },
        );
        let after = hub
            .wait_for_conversation("a", before.version, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        assert!(after.full);
        assert_eq!(after.total, 1);
        Ok(())
    }

    #[test]
    fn version_from_before_a_restart_gets_a_full_reload() -> Result<(), WaitError> {
        let hub = Hub::new();
        hub.set_conversations(vec![summary("a", "Uno")]);
        hub.update_entries("a", EntriesUpdate::Reset(vec![text_entry("uno")]));
        let response = hub
            .wait_for_conversation("a", 9_999, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        assert!(response.full);
        assert!(hub.wait_for_list(9_999, NO_WAIT)?.is_some());
        Ok(())
    }

    #[test]
    fn missing_conversation_is_not_found() {
        let hub = Hub::new();
        assert_eq!(
            hub.wait_for_conversation("nessuna", 0, NO_WAIT).err(),
            Some(WaitError::NotFound)
        );
    }

    #[test]
    fn older_entries_pages_backwards() -> Result<(), WaitError> {
        let hub = Hub::new();
        hub.set_conversations(vec![summary("a", "Uno")]);
        let entries = (0..150)
            .map(|index| text_entry(&index.to_string()))
            .collect();
        hub.update_entries("a", EntriesUpdate::Reset(entries));
        let latest = hub
            .wait_for_conversation("a", 0, NO_WAIT)?
            .ok_or(WaitError::NotFound)?;
        assert_eq!(latest.entries.first().map(|entry| entry.index), Some(90));
        let older = hub.older_entries("a", 90)?;
        assert_eq!(older.entries.first().map(|entry| entry.index), Some(30));
        assert_eq!(older.entries.last().map(|entry| entry.index), Some(89));
        Ok(())
    }

    #[test]
    fn requests_mark_the_hub_active() -> Result<(), WaitError> {
        let hub = Hub::new();
        assert!(hub.is_idle(Duration::from_secs(60)));
        hub.wait_for_list(0, NO_WAIT)?;
        assert!(!hub.is_idle(Duration::from_secs(60)));
        Ok(())
    }

    #[test]
    fn duplicate_request_ids_are_rejected_until_released() {
        let hub = Hub::new();
        assert!(hub.reserve_request_id("a", "r1"));
        assert!(!hub.reserve_request_id("a", "r1"));
        hub.release_request_id("a", "r1");
        assert!(hub.reserve_request_id("a", "r1"));
    }

    #[test]
    fn waiting_request_wakes_on_change_and_on_close() -> Result<(), WaitError> {
        let hub = Arc::new(Hub::new());
        hub.set_conversations(vec![summary("a", "Uno")]);
        let version = hub
            .wait_for_list(0, NO_WAIT)?
            .ok_or(WaitError::NotFound)?
            .version;
        let waiter = std::thread::spawn({
            let hub = hub.clone();
            move || hub.wait_for_list(version, Duration::from_secs(10))
        });
        std::thread::sleep(Duration::from_millis(50));
        hub.set_conversations(vec![summary("a", "Due")]);
        let woken = waiter.join().map_err(|_| WaitError::Closed)??;
        assert!(woken.is_some());

        let current = hub
            .wait_for_list(0, NO_WAIT)?
            .ok_or(WaitError::NotFound)?
            .version;
        let closing = std::thread::spawn({
            let hub = hub.clone();
            move || hub.wait_for_list(current, Duration::from_secs(10))
        });
        std::thread::sleep(Duration::from_millis(50));
        hub.close();
        assert_eq!(
            closing.join().map_err(|_| WaitError::Closed)?.err(),
            Some(WaitError::Closed)
        );
        Ok(())
    }
}
