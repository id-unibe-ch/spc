//! Shared backend state of the GUI.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use spc_core::attention;
use spc_core::client::{CurrentUser, ServiceNowClient};
use spc_core::daemon_supervisor::Supervisor;
use spc_core::detail::Detail;
use spc_core::saved_lists::Source;
use spc_core::seen::Seen;
use spc_core::ticket::{TicketKind, Tracking};

use crate::bridge::Prompts;

/// Loaded details kept for image and attachment requests.
const KEPT_DETAILS: usize = 8;

pub struct Session {
    pub client: Arc<ServiceNowClient>,
    pub user: CurrentUser,
    pub portal: String,
}

impl Session {
    pub fn user_sys_id(&self) -> Option<&str> {
        self.user
            .user_sys_id
            .as_deref()
            .filter(|id| spc_core::images::is_valid_sys_id(id))
    }

    pub fn user_name(&self) -> Option<&str> {
        self.user
            .user_name
            .as_deref()
            .filter(|name| !name.is_empty())
    }
}

/// An image fetched for display.
pub struct Fetched {
    pub content_type: String,
    pub bytes: Vec<u8>,
}

pub struct Loaded {
    pub generation: u64,
    pub detail: Detail,
    pub images: Mutex<HashMap<usize, Arc<Fetched>>>,
}

#[derive(Default)]
pub struct AppState {
    session: RwLock<Option<Arc<Session>>>,
    seen: Mutex<Option<Seen>>,
    pub prompts: Prompts,
    sources: Mutex<Vec<Source>>,
    details: Mutex<VecDeque<Arc<Loaded>>>,
    generation: AtomicU64,
    /// The running action, so only one asks questions at a time.
    pub action: Mutex<Option<String>>,
    pub supervisor: Mutex<Option<Supervisor>>,
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl AppState {
    pub fn session(&self) -> Result<Arc<Session>, String> {
        self.session
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| "not signed in".to_owned())
    }

    pub fn set_session(&self, session: Option<Session>) {
        *self
            .session
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = session.map(Arc::new);
        lock(&self.details).clear();
        lock(&self.sources).clear();
    }

    /// Loads the seen store on first use; a warning is returned once.
    pub fn with_seen<T>(&self, f: impl FnOnce(&mut Seen) -> T) -> (T, Option<String>) {
        let mut guard = lock(&self.seen);
        let mut warning = None;
        let seen = guard.get_or_insert_with(|| {
            if cfg!(test) {
                Seen::disabled()
            } else {
                Seen::load_or_warn(&mut |text| warning = Some(text))
            }
        });
        (f(seen), warning)
    }

    /// A copy of the seen store for background requests (`Seen` is not `Clone`).
    pub fn seen_snapshot(&self) -> Result<Seen, String> {
        let (bytes, _) = self.with_seen(|seen| serde_json::to_vec(seen));
        bytes
            .and_then(|bytes| serde_json::from_slice(&bytes))
            .map_err(|error| format!("could not snapshot seen tickets: {error}"))
    }

    pub fn attention(
        &self,
        session: &Session,
        kind: TicketKind,
        tracking: &Tracking,
    ) -> Option<attention::Attention> {
        self.with_seen(|seen| {
            attention::Context {
                seen,
                user_name: session.user_name(),
                user_sys_id: session.user_sys_id(),
            }
            .attention(kind, tracking)
        })
        .0
    }

    pub fn set_sources(&self, sources: Vec<Source>) {
        *lock(&self.sources) = sources;
    }

    pub fn source(&self, index: usize) -> Result<Source, String> {
        lock(&self.sources)
            .get(index)
            .cloned()
            .ok_or_else(|| "this list no longer exists; reload the lists".to_owned())
    }

    pub fn store_detail(&self, detail: Detail) -> Arc<Loaded> {
        let loaded = Arc::new(Loaded {
            generation: self.generation.fetch_add(1, Ordering::Relaxed) + 1,
            detail,
            images: Mutex::new(HashMap::new()),
        });
        let mut details = lock(&self.details);
        details.push_back(loaded.clone());
        while details.len() > KEPT_DETAILS {
            details.pop_front();
        }
        loaded
    }

    pub fn detail(&self, generation: u64) -> Result<Arc<Loaded>, String> {
        lock(&self.details)
            .iter()
            .find(|loaded| loaded.generation == generation)
            .cloned()
            .ok_or_else(|| "this ticket is no longer loaded; reload it".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_newest_details() {
        let state = AppState::default();
        let detail = || Detail {
            kind: TicketKind::Incident,
            ticket: serde_json::from_value(serde_json::json!({"number": "INC1"})).unwrap(),
            activity: Vec::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            related: Default::default(),
            next_states: None,
            warnings: Vec::new(),
            attention: None,
        };
        let first = state.store_detail(detail()).generation;
        for _ in 0..KEPT_DETAILS {
            state.store_detail(detail());
        }
        assert!(state.detail(first).is_err());
        assert!(state.detail(first + KEPT_DETAILS as u64).is_ok());
    }
}
