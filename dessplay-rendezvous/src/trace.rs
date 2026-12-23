//! Bounded in-memory Houseguest v2 trace ring buffer on `dessplay-rendezvous`.
//!
//! Strictly off `CrdtState` and off SQLite: survives client disconnects in RAM
//! until server restart so an operator can fetch and deterministically replay
//! any user's recent workshop sessions (`dessplay --fetch-trace <user>`).

use std::collections::{BTreeMap, VecDeque};

use dessplay_core::types::UserId;

/// Hard cap on a single incoming compressed trace batch (`32 KiB`).
pub const MAX_BATCH_BYTES: usize = 32 * 1024;

/// Hard per-user FIFO ring cap (`2 MiB`).
pub const PER_USER_CAP_BYTES: usize = 2 * 1024 * 1024;

/// Hard global RAM cap across all tracked users (`16 MiB`).
pub const GLOBAL_CAP_BYTES: usize = 16 * 1024 * 1024;

/// Maximum distinct `UserId`s retained simultaneously in RAM.
pub const MAX_USERS: usize = 16;

/// Per-connection sustained refill interval (`1 batch / 15s`).
pub const TOKEN_REFILL_MS: u64 = 15_000;

/// Per-connection burst capacity (`4` batches).
pub const TOKEN_BURST: u32 = 4;

/// One stored compressed trace batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceChunk {
    /// Session identifier of the recorded run.
    pub session_id: u64,
    /// Monotonic batch sequence number within the session.
    pub seq: u32,
    /// Earliest event wall-clock millis in this batch.
    pub first_wall_ms: u64,
    /// Latest event wall-clock millis in this batch.
    pub last_wall_ms: u64,
    /// Deflated postcard payload (`<= 32 KiB`).
    pub payload: Vec<u8>,
}

/// Per-connection token-bucket rate limiter (`1 batch / 15s`, burst `4`).
#[derive(Clone, Debug)]
pub struct ConnectionRateLimiter {
    tokens: u32,
    last_refill_ms: Option<u64>,
}

impl Default for ConnectionRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionRateLimiter {
    /// Create a fresh limiter starting with a full burst of [`TOKEN_BURST`] tokens.
    pub const fn new() -> Self {
        Self {
            tokens: TOKEN_BURST,
            last_refill_ms: None,
        }
    }

    /// Consume one token if available at `now_ms`, refilling at `1 / 15s`.
    pub fn allow(&mut self, now_ms: u64) -> bool {
        match self.last_refill_ms {
            None => {
                self.last_refill_ms = Some(now_ms);
            }
            Some(prev) => {
                let elapsed = now_ms.saturating_sub(prev);
                let refill = (elapsed / TOKEN_REFILL_MS) as u32;
                if refill > 0 {
                    self.tokens = self.tokens.saturating_add(refill).min(TOKEN_BURST);
                    self.last_refill_ms = Some(
                        prev.saturating_add(u64::from(refill).saturating_mul(TOKEN_REFILL_MS)),
                    );
                }
            }
        }
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }
}

#[derive(Default)]
struct UserRing {
    chunks: VecDeque<TraceChunk>,
    bytes: usize,
    last_write_order: u64,
}

/// Bounded per-user in-memory trace ring buffer.
#[derive(Default)]
pub struct FactoryTraceStore {
    users: BTreeMap<UserId, UserRing>,
    total_bytes: usize,
    write_seq: u64,
    per_user_cap: usize,
    global_cap: usize,
    max_users: usize,
}

impl FactoryTraceStore {
    /// Create a store with production caps (`2 MiB`/user, `16 MiB` global, `16` users).
    pub fn new() -> Self {
        Self::with_caps(PER_USER_CAP_BYTES, GLOBAL_CAP_BYTES, MAX_USERS)
    }

    /// Create a store with custom byte/user caps (for deterministic unit tests).
    pub fn with_caps(per_user_cap: usize, global_cap: usize, max_users: usize) -> Self {
        Self {
            users: BTreeMap::new(),
            total_bytes: 0,
            write_seq: 0,
            per_user_cap,
            global_cap,
            max_users: max_users.max(1),
        }
    }

    /// Current total payload bytes stored across all users.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Current payload bytes stored for `user`.
    pub fn user_bytes(&self, user: &UserId) -> usize {
        self.users.get(user).map_or(0, |r| r.bytes)
    }

    /// Number of distinct users currently tracked.
    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    /// Push one batch under `user`, enforcing `<= 32 KiB`, per-user FIFO cap,
    /// max-users LRU eviction, and global byte cap. Returns `false` if dropped.
    pub fn push(&mut self, user: &UserId, chunk: TraceChunk) -> bool {
        let size = chunk.payload.len();
        if size > MAX_BATCH_BYTES || size > self.per_user_cap || size > self.global_cap {
            return false;
        }

        if !self.users.contains_key(user)
            && self.users.len() >= self.max_users
            && let Some(victim) = self
                .users
                .iter()
                .min_by_key(|(_, ring)| ring.last_write_order)
                .map(|(uid, _)| uid.clone())
            && let Some(removed) = self.users.remove(&victim)
        {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }

        self.write_seq = self.write_seq.saturating_add(1);
        let order = self.write_seq;
        let ring = self.users.entry(user.clone()).or_default();
        ring.last_write_order = order;
        ring.bytes = ring.bytes.saturating_add(size);
        ring.chunks.push_back(chunk);
        self.total_bytes = self.total_bytes.saturating_add(size);

        while ring.bytes > self.per_user_cap {
            let Some(evicted) = ring.chunks.pop_front() else {
                break;
            };
            let len = evicted.payload.len();
            ring.bytes = ring.bytes.saturating_sub(len);
            self.total_bytes = self.total_bytes.saturating_sub(len);
        }

        while self.total_bytes > self.global_cap {
            // Evict the globally oldest chunk across tracked users.
            let victim = self
                .users
                .iter()
                .filter_map(|(uid, r)| r.chunks.front().map(|c| (uid.clone(), c.last_wall_ms)))
                .min_by_key(|(_, ts)| *ts)
                .map(|(uid, _)| uid);
            let Some(victim) = victim else {
                break;
            };
            if let Some(r) = self.users.get_mut(&victim)
                && let Some(evicted) = r.chunks.pop_front()
            {
                let len = evicted.payload.len();
                r.bytes = r.bytes.saturating_sub(len);
                self.total_bytes = self.total_bytes.saturating_sub(len);
                if r.chunks.is_empty() {
                    self.users.remove(&victim);
                }
            }
        }

        true
    }

    /// Return all buffered chunks for `target` whose `last_wall_ms >= since_wall_ms`.
    pub fn query(&self, target: &UserId, since_wall_ms: u64) -> Vec<TraceChunk> {
        let Some(ring) = self.users.get(target) else {
            return Vec::new();
        };
        ring.chunks
            .iter()
            .filter(|c| c.last_wall_ms >= since_wall_ms)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn chunk(seq: u32, wall_ms: u64, size: usize) -> TraceChunk {
        TraceChunk {
            session_id: 1,
            seq,
            first_wall_ms: wall_ms.saturating_sub(1000),
            last_wall_ms: wall_ms,
            payload: vec![seq as u8; size],
        }
    }

    #[test]
    fn oversized_batch_is_dropped_silently() {
        let mut store = FactoryTraceStore::new();
        let u = UserId::new("quickshot");
        assert!(!store.push(&u, chunk(0, 1000, MAX_BATCH_BYTES + 1)));
        assert_eq!(store.total_bytes(), 0);
        assert!(store.query(&u, 0).is_empty());
    }

    #[test]
    fn per_user_ring_evicts_fifo_at_two_mib() {
        let mut store = FactoryTraceStore::new();
        let u = UserId::new("quickshot");
        // Push 70 chunks of 32 KiB = 2,240 KiB > 2 MiB (64 chunks fit in 2 MiB).
        for i in 0..70u32 {
            assert!(store.push(&u, chunk(i, u64::from(i) * 1000, MAX_BATCH_BYTES)));
        }
        assert!(store.user_bytes(&u) <= PER_USER_CAP_BYTES);
        let chunks = store.query(&u, 0);
        assert_eq!(chunks.len(), 64);
        assert_eq!(chunks.first().unwrap().seq, 6);
        assert_eq!(chunks.last().unwrap().seq, 69);

        // `since_wall_ms` filter returns only matching tail.
        let recent = store.query(&u, 65_000);
        assert_eq!(recent.len(), 5);
        assert_eq!(recent[0].seq, 65);
    }

    #[test]
    fn global_cap_and_max_users_are_enforced() {
        let mut store = FactoryTraceStore::with_caps(64 * 1024, 96 * 1024, 2);
        let a = UserId::new("a");
        let b = UserId::new("b");
        let c = UserId::new("c");
        assert!(store.push(&a, chunk(1, 1000, 32 * 1024)));
        assert!(store.push(&a, chunk(2, 2000, 32 * 1024)));
        assert!(store.push(&b, chunk(1, 3000, 32 * 1024)));
        assert!(store.push(&b, chunk(2, 4000, 32 * 1024)));
        assert!(store.total_bytes() <= 96 * 1024);
        // Adding a 3rd user evicts least-recently-written user `a`.
        assert!(store.push(&c, chunk(1, 5000, 32 * 1024)));
        assert_eq!(store.user_count(), 2);
        assert!(store.query(&a, 0).is_empty());
        assert_eq!(store.query(&c, 0).len(), 1);
    }

    #[test]
    fn token_bucket_allows_burst_four_then_refills_every_15s() {
        let mut lim = ConnectionRateLimiter::new();
        for _ in 0..TOKEN_BURST {
            assert!(lim.allow(10_000));
        }
        assert!(!lim.allow(10_000));
        assert!(!lim.allow(24_999));
        assert!(lim.allow(25_000));
        assert!(!lim.allow(25_000));
        // Long idle refills up to burst cap (4), never beyond.
        assert!(lim.allow(1_000_000));
        assert!(lim.allow(1_000_000));
        assert!(lim.allow(1_000_000));
        assert!(lim.allow(1_000_000));
        assert!(!lim.allow(1_000_000));
    }
}
