//! Isolated, fail-closed write-behind state for version-aware Signal stores.
//! This is not the live Signal cache until all callers have been migrated.
//! The supplied backend must be local and must not reenter this cache.

use std::collections::{BTreeMap, BTreeSet};

use async_lock::Mutex;
use bytes::Bytes;

use super::error::{Result, StoreError};
use super::traits::{ConditionalSignalDelta, ConditionalSignalWrite, SignalRecordKey, SignalStore};

#[derive(Default)]
struct State {
    generation: Option<u64>,
    entries: BTreeMap<SignalRecordKey, (u64, Option<Bytes>)>,
    writes: BTreeMap<SignalRecordKey, Option<Bytes>>,
    checkouts: BTreeMap<SignalRecordKey, u64>,
    next_checkout: u64,
    reservations: BTreeSet<SignalRecordKey>,
}

pub struct ConditionalCheckout {
    key: SignalRecordKey,
    token: u64,
    pub value: Option<Bytes>,
}

#[derive(Default)]
pub struct SignalConditionalCache {
    state: Mutex<State>,
}

impl SignalConditionalCache {
    /// Read the value and its revision atomically; absent keys retain a revision.
    pub async fn load(
        &self,
        store: &dyn SignalStore,
        key: SignalRecordKey,
    ) -> Result<Option<Bytes>> {
        let mut state = self.state.lock().await;
        if state.checkouts.contains_key(&key) {
            return Err(StoreError::Validation("Signal key is checked out".into()));
        }
        if let Some(value) = state.writes.get(&key) {
            return Ok(value.clone());
        }
        if let Some((_, value)) = state.entries.get(&key) {
            return Ok(value.clone());
        }
        let snapshot = store
            .signal_snapshot_versioned(std::slice::from_ref(&key))
            .await?;
        if state
            .generation
            .is_some_and(|generation| generation != snapshot.generation)
        {
            return Err(StoreError::Validation(
                "Signal store generation changed".into(),
            ));
        }
        if snapshot.records.len() != 1 || snapshot.records[0].key != key {
            return Err(StoreError::Validation(
                "Signal snapshot omitted requested key".into(),
            ));
        }
        let record = snapshot.records.into_iter().next().expect("length checked");
        let value = record.value;
        state.generation = Some(snapshot.generation);
        state.entries.insert(key, (record.revision, value.clone()));
        Ok(value)
    }

    /// Synchronous fast path: reject writes without an already captured base.
    pub fn try_put_loaded(&self, key: SignalRecordKey, value: Option<Bytes>) -> Result<bool> {
        let Some(mut state) = self.state.try_lock() else {
            return Ok(false);
        };
        if !state.entries.contains_key(&key) {
            return Err(StoreError::Validation(
                "Signal key has no revision base".into(),
            ));
        }
        if state.checkouts.contains_key(&key) {
            return Err(StoreError::Validation("Signal key is checked out".into()));
        }
        state.writes.insert(key, value);
        Ok(true)
    }

    /// Cold writes load a revision first instead of guessing an absent value.
    pub async fn put(
        &self,
        store: &dyn SignalStore,
        key: SignalRecordKey,
        value: Option<Bytes>,
    ) -> Result<()> {
        self.load(store, key.clone()).await?;
        let mut state = self.state.lock().await;
        if !state.entries.contains_key(&key) {
            return Err(StoreError::Validation(
                "Signal key lost its revision base".into(),
            ));
        }
        if state.checkouts.contains_key(&key) {
            return Err(StoreError::Validation("Signal key is checked out".into()));
        }
        state.writes.insert(key, value);
        Ok(())
    }

    /// A stale delta is rejected by the backend and retained for explicit recovery.
    pub async fn flush(&self, store: &dyn SignalStore) -> Result<()> {
        let mut state = self.state.lock().await;
        if !state.checkouts.is_empty() {
            return Err(StoreError::Validation(
                "Signal state has active checkouts".into(),
            ));
        }
        if state.writes.is_empty() {
            return Ok(());
        }
        let generation = state
            .generation
            .ok_or_else(|| StoreError::Validation("Signal generation missing".into()))?;
        let delta = ConditionalSignalDelta {
            base_generation: generation,
            reads: state
                .entries
                .iter()
                .map(|(key, (revision, _))| (key.clone(), *revision))
                .collect(),
            writes: state
                .writes
                .iter()
                .map(|(key, value)| ConditionalSignalWrite {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect(),
        };
        store.signal_commit_conditional(delta).await?;
        *state = State::default();
        Ok(())
    }

    /// Checkouts pin the revision until the owner restores or cancels them.
    pub async fn checkout(
        &self,
        store: &dyn SignalStore,
        key: SignalRecordKey,
    ) -> Result<ConditionalCheckout> {
        self.load(store, key.clone()).await?;
        let mut state = self.state.lock().await;
        if state.checkouts.contains_key(&key) {
            return Err(StoreError::Validation(
                "Signal key is already checked out".into(),
            ));
        }
        let value = state
            .writes
            .get(&key)
            .cloned()
            .or_else(|| state.entries.get(&key).map(|entry| entry.1.clone()))
            .ok_or_else(|| StoreError::Validation("Signal key lost its revision base".into()))?;
        state.next_checkout = state
            .next_checkout
            .checked_add(1)
            .ok_or_else(|| StoreError::Validation("Signal checkout token exhausted".into()))?;
        let token = state.next_checkout;
        state.checkouts.insert(key.clone(), token);
        Ok(ConditionalCheckout { key, token, value })
    }

    pub async fn restore(&self, checkout: ConditionalCheckout, value: Option<Bytes>) -> Result<()> {
        self.restore_with_reservation(checkout, value, false).await
    }

    pub async fn restore_with_reservation(
        &self,
        checkout: ConditionalCheckout,
        value: Option<Bytes>,
        reservation_raised: bool,
    ) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.checkouts.get(&checkout.key) != Some(&checkout.token) {
            return Err(StoreError::Validation("Signal checkout is stale".into()));
        }
        state.checkouts.remove(&checkout.key);
        if reservation_raised {
            state.reservations.insert(checkout.key.clone());
        }
        state.writes.insert(checkout.key, value);
        Ok(())
    }

    pub async fn has_pending_reservations(&self) -> bool {
        !self.state.lock().await.reservations.is_empty()
    }

    pub async fn cancel(&self, checkout: ConditionalCheckout) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.checkouts.get(&checkout.key) != Some(&checkout.token) {
            return Err(StoreError::Validation("Signal checkout is stale".into()));
        }
        state.checkouts.remove(&checkout.key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::traits::SignalRecordKind;
    use super::*;

    #[test]
    fn fast_write_without_revision_fails_closed() {
        let cache = SignalConditionalCache::default();
        let key = SignalRecordKey {
            kind: SignalRecordKind::Session,
            id: b"peer".to_vec(),
        };
        assert!(
            cache
                .try_put_loaded(key, Some(Bytes::from_static(b"value")))
                .is_err()
        );
    }
}
