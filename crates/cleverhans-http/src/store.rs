//! The in-memory session store: one [`FramePump`] per session, bound to the
//! owner key of the request that created it, with an idle expiry and two
//! caps.
//!
//! The store keeps the pump (which holds the principal) and the owner key.
//! It keeps no credential of its own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;

use cleverhans_core::telemetry::SessionSpan;
use cleverhans_ws_core::FramePump;

/// One session's pump. The async mutex serializes the session's messages:
/// tokio's mutex is fair, so waiters get it in the order they asked.
pub(crate) type SharedPump<P> = Arc<AsyncMutex<FramePump<P>>>;

/// The store's bounds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// How long a session may go unused before it expires.
    pub idle_timeout: Duration,
    /// How many sessions one owner may hold.
    pub per_owner: usize,
    /// How many sessions the store holds at most.
    pub total: usize,
}

/// Why a session could not be stored.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StoreFull;

struct Entry<P> {
    owner: String,
    pump: SharedPump<P>,
    last_used: Instant,
    /// Emits the telemetry `closed` event when the entry is dropped.
    span: SessionSpan,
}

impl<P> Entry<P> {
    /// A request holds the session: it is waiting for it or running a
    /// message on it. A busy session is in use, so it never expires.
    fn busy(&self) -> bool {
        Arc::strong_count(&self.pump) > 1
    }

    fn expired(&self, now: Instant, idle_timeout: Duration) -> bool {
        !self.busy() && now.saturating_duration_since(self.last_used) >= idle_timeout
    }
}

/// The sessions of one binding.
pub(crate) struct Store<P> {
    sessions: Mutex<HashMap<String, Entry<P>>>,
    limits: Limits,
}

impl<P> Store<P> {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            limits,
        }
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Entry<P>>> {
        // No code path panics while holding the lock; if one did, the map
        // is still consistent (every change is a single insert or remove).
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores a new session for `owner`. When the owner already holds the
    /// maximum, the owner's least recently used session is removed to make
    /// room. When the store is full of live sessions, refuses.
    pub(crate) fn insert(
        &self,
        id: String,
        owner: String,
        pump: FramePump<P>,
        now: Instant,
    ) -> Result<(), StoreFull> {
        let mut sessions = self.sessions();
        let idle_timeout = self.limits.idle_timeout;
        remove_where(&mut sessions, "expired", |entry| {
            entry.owner == owner && entry.expired(now, idle_timeout)
        });
        loop {
            let owned = sessions
                .values()
                .filter(|entry| entry.owner == owner)
                .count();
            if owned < self.limits.per_owner.max(1) {
                break;
            }
            let Some(oldest) = sessions
                .iter()
                .filter(|(_, entry)| entry.owner == owner)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            remove(&mut sessions, &oldest, "evicted");
        }
        if sessions.len() >= self.limits.total {
            remove_where(&mut sessions, "expired", |entry| {
                entry.expired(now, idle_timeout)
            });
        }
        if sessions.len() >= self.limits.total {
            return Err(StoreFull);
        }
        sessions.insert(
            id,
            Entry {
                owner,
                pump: Arc::new(AsyncMutex::new(pump)),
                last_used: now,
                span: SessionSpan::open(),
            },
        );
        Ok(())
    }

    /// The session `id` if it exists, has not expired and belongs to
    /// `owner`; marks it used. `None` in every other case, without saying
    /// which.
    pub(crate) fn checkout(&self, id: &str, owner: &str, now: Instant) -> Option<SharedPump<P>> {
        let mut sessions = self.sessions();
        let entry = sessions.get_mut(id)?;
        if entry.expired(now, self.limits.idle_timeout) {
            remove(&mut sessions, id, "expired");
            return None;
        }
        if entry.owner != owner {
            return None;
        }
        entry.last_used = now;
        Some(Arc::clone(&entry.pump))
    }

    /// Whether the store still holds this very pump under `id` (it was not
    /// removed while a request waited for it).
    pub(crate) fn holds(&self, id: &str, pump: &SharedPump<P>) -> bool {
        self.sessions()
            .get(id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.pump, pump))
    }

    /// Marks the session used, at the end of a message.
    pub(crate) fn touch(&self, id: &str, now: Instant) {
        if let Some(entry) = self.sessions().get_mut(id) {
            entry.last_used = now;
        }
    }

    /// Removes a session that ended (spec §6.3).
    pub(crate) fn end(&self, id: &str, reason: &'static str) {
        remove(&mut self.sessions(), id, reason);
    }

    /// Removes every expired session; returns how many.
    pub(crate) fn sweep(&self, now: Instant) -> usize {
        let idle_timeout = self.limits.idle_timeout;
        remove_where(&mut self.sessions(), "expired", |entry| {
            entry.expired(now, idle_timeout)
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.sessions().len()
    }
}

fn remove<P>(sessions: &mut HashMap<String, Entry<P>>, id: &str, reason: &'static str) {
    if let Some(mut entry) = sessions.remove(id) {
        tracing::debug!(reason, "http session removed");
        entry.span.set_reason(reason);
    }
}

fn remove_where<P>(
    sessions: &mut HashMap<String, Entry<P>>,
    reason: &'static str,
    doomed: impl Fn(&Entry<P>) -> bool,
) -> usize {
    let ids: Vec<String> = sessions
        .iter()
        .filter(|(_, entry)| doomed(entry))
        .map(|(id, _)| id.clone())
        .collect();
    for id in &ids {
        remove(sessions, id, reason);
    }
    ids.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        idle_timeout: Duration::from_secs(60),
        per_owner: 2,
        total: 3,
    };

    fn pump() -> FramePump<()> {
        FramePump::new(())
    }

    fn store_with(ids: &[(&str, &str)], start: Instant) -> Store<()> {
        let store = Store::new(LIMITS);
        for (offset, (id, owner)) in (0u64..).zip(ids) {
            let at = start + Duration::from_secs(offset);
            store
                .insert((*id).to_owned(), (*owner).to_owned(), pump(), at)
                .expect("room");
        }
        store
    }

    #[tokio::test]
    async fn a_session_is_found_only_by_its_owner() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex")], now);

        assert!(store.checkout("s1", "alex", now).is_some());
        assert!(store.checkout("s1", "sam", now).is_none());
        assert!(store.checkout("s2", "alex", now).is_none());
    }

    #[tokio::test]
    async fn an_idle_session_expires_on_lookup() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex")], now);

        let later = now + LIMITS.idle_timeout;

        assert!(store.checkout("s1", "alex", later).is_none());
        assert_eq!(store.len(), 0);
    }

    #[tokio::test]
    async fn using_a_session_keeps_it_alive() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex")], now);
        let half = LIMITS.idle_timeout / 2;

        store.checkout("s1", "alex", now + half);

        assert!(
            store
                .checkout("s1", "alex", now + LIMITS.idle_timeout)
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_busy_session_does_not_expire() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex")], now);
        let held = store.checkout("s1", "alex", now);

        let swept = store.sweep(now + LIMITS.idle_timeout * 2);

        assert_eq!(swept, 0);
        drop(held);
        assert_eq!(store.sweep(now + LIMITS.idle_timeout * 2), 1);
    }

    #[tokio::test]
    async fn the_sweep_removes_only_expired_sessions() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex"), ("s2", "sam")], now);
        store.touch("s2", now + LIMITS.idle_timeout);

        let swept = store.sweep(now + LIMITS.idle_timeout + Duration::from_secs(1));

        assert_eq!(swept, 1);
        assert!(
            store
                .checkout("s2", "sam", now + LIMITS.idle_timeout)
                .is_some()
        );
    }

    #[tokio::test]
    async fn one_more_session_than_the_owner_cap_removes_the_owners_least_recently_used() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex"), ("s2", "alex")], now);
        store.touch("s1", now + Duration::from_secs(5));

        store
            .insert(
                "s3".to_owned(),
                "alex".to_owned(),
                pump(),
                now + Duration::from_secs(6),
            )
            .expect("room");

        let later = now + Duration::from_secs(7);
        assert!(store.checkout("s2", "alex", later).is_none(), "s2 was LRU");
        assert!(store.checkout("s1", "alex", later).is_some());
        assert!(store.checkout("s3", "alex", later).is_some());
    }

    #[tokio::test]
    async fn a_full_store_refuses_and_keeps_every_session() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex"), ("s2", "sam"), ("s3", "kim")], now);

        let refused = store.insert("s4".to_owned(), "lee".to_owned(), pump(), now);

        assert_eq!(refused, Err(StoreFull));
        assert_eq!(store.len(), 3);
    }

    #[tokio::test]
    async fn a_full_store_makes_room_from_expired_sessions() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex"), ("s2", "sam"), ("s3", "kim")], now);

        let later = now + LIMITS.idle_timeout + Duration::from_secs(10);
        store
            .insert("s4".to_owned(), "lee".to_owned(), pump(), later)
            .expect("room after expiry");

        assert_eq!(store.len(), 1);
    }

    #[tokio::test]
    async fn an_ended_session_is_gone() {
        let now = Instant::now();
        let store = store_with(&[("s1", "alex")], now);
        let pump = store.checkout("s1", "alex", now).expect("session");

        store.end("s1", "unsupported_spec_version");

        assert!(!store.holds("s1", &pump));
        assert!(store.checkout("s1", "alex", now).is_none());
    }
}
