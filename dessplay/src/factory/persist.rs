//! Versioned local SQLite persistence (`postcard` + `base64`, `< 15 KiB`) and
//! the [`DepotBridge`] trait abstracting Phase 1 local off-screen Vault storage
//! from Phase 2's CRDT `FactoryDepotManifest`.

use std::collections::BTreeMap;
use std::fmt;

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::factory::catalog::{Catalog, ItemId};
use crate::factory::chat_mine::ChatQuarry;
use crate::factory::world::World;

/// Current binary save format version stored in SQLite KV `"factory_state"`.
pub const FACTORY_SAVE_VERSION: u16 = 4;

/// Personal monotonic PN-counter for one item slug in the off-screen Vault.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DepotCounter {
    /// Cumulative units exported from local factory into Vault.
    pub exported: u64,
    /// Cumulative units imported from Vault back into local factory.
    pub imported: u64,
}

impl DepotCounter {
    /// Currently available net balance in Vault.
    pub const fn available(self) -> u64 {
        self.exported.saturating_sub(self.imported)
    }
}

/// Phase-agnostic interface between [`crate::factory::FactorySim`] and off-screen
/// Vault storage (local SQLite in Phase 1; CRDT `FactoryDepotManifest` in Phase 2).
pub trait DepotBridge {
    /// Export `qty` of `item` into off-screen storage, returning earned `credit_scrip`.
    fn export_item(&mut self, catalog: &Catalog, item: ItemId, qty: u32) -> u32;

    /// Import up to `qty` of `item` from off-screen storage, returning actual pulled amount.
    fn import_item(&mut self, catalog: &Catalog, item: ItemId, qty: u32) -> u32;

    /// Query available Vault balance for `item`.
    fn available(&self, catalog: &Catalog, item: ItemId) -> u64;

    /// Record a contribution to the Daikoku Relay monument.
    fn record_relay(&mut self, catalog: &Catalog, item: ItemId, qty: u32);
}

/// Phase 1 local off-screen Vault (persisted inside the `"factory_state"` blob,
/// zero wire/CRDT changes).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalDepotBridge {
    /// Per-slug monotonic PN-counters (string slugs survive catalog reordering).
    pub vault: BTreeMap<String, DepotCounter>,
    /// Cumulative contributions to Daikoku Relay by item slug.
    pub relay_contrib: BTreeMap<String, u64>,
    /// Cumulative credits earned via Depot exports (informational telemetry).
    pub credits_earned: u64,
}

impl DepotBridge for LocalDepotBridge {
    fn export_item(&mut self, catalog: &Catalog, item: ItemId, qty: u32) -> u32 {
        if qty == 0 {
            return 0;
        }
        let def = catalog.item(item);
        let entry = self.vault.entry(def.slug.clone()).or_default();
        entry.exported = entry.exported.saturating_add(u64::from(qty));
        let credits = u32::from(def.export_value).saturating_mul(qty);
        self.credits_earned = self.credits_earned.saturating_add(u64::from(credits));
        credits
    }

    fn import_item(&mut self, catalog: &Catalog, item: ItemId, qty: u32) -> u32 {
        if qty == 0 {
            return 0;
        }
        let slug = &catalog.item(item).slug;
        let Some(entry) = self.vault.get_mut(slug) else {
            return 0;
        };
        let take = entry.available().min(u64::from(qty)) as u32;
        entry.imported = entry.imported.saturating_add(u64::from(take));
        take
    }

    fn available(&self, catalog: &Catalog, item: ItemId) -> u64 {
        self.vault
            .get(&catalog.item(item).slug)
            .map_or(0, |c| c.available())
    }

    fn record_relay(&mut self, catalog: &Catalog, item: ItemId, qty: u32) {
        if qty == 0 {
            return;
        }
        let slug = catalog.item(item).slug.clone();
        *self.relay_contrib.entry(slug).or_insert(0) += u64::from(qty);
    }
}

/// Persistence encoding/decoding error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistError(pub String);

impl fmt::Display for PersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PersistError {}

/// Versioned postcard envelope written as base64 into SQLite KV `"factory_state"`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactorySaveEnvelope {
    /// Save format version (`FACTORY_SAVE_VERSION`).
    pub version: u16,
    /// FNV-1a fingerprint of the `catalog.ron` that produced this save.
    pub catalog_hash: u64,
    /// Deterministic RNG seed state.
    pub rng_state: u64,
    /// Full factory world state.
    pub world: World,
    /// Upper-third chat quarry depletion masks.
    pub quarry: ChatQuarry,
    /// Phase 1 local off-screen Vault state.
    pub depot: LocalDepotBridge,
    /// Serialized workers & rolling brain metrics.
    pub brain_blob: Vec<u8>,
}

impl FactorySaveEnvelope {
    /// Encode to a compact base64-wrapped postcard string (`< 15 KiB` steady state).
    pub fn encode_base64(&self) -> Result<String, PersistError> {
        let raw = postcard::to_allocvec(self)
            .map_err(|e| PersistError(format!("postcard encode error: {e}")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(raw))
    }

    /// Decode from a base64-wrapped postcard string, verifying format version
    /// and catalog hash compatibility.
    pub fn decode_base64(encoded: &str, expected_catalog_hash: u64) -> Result<Self, PersistError> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|e| PersistError(format!("base64 decode error: {e}")))?;
        let env: Self = postcard::from_bytes(&raw)
            .map_err(|e| PersistError(format!("postcard decode error: {e}")))?;
        if env.version != FACTORY_SAVE_VERSION {
            return Err(PersistError(format!(
                "unsupported factory save version {} (expected {})",
                env.version, FACTORY_SAVE_VERSION
            )));
        }
        if env.catalog_hash != expected_catalog_hash {
            return Err(PersistError(format!(
                "catalog hash mismatch: save={:#x} current={:#x}",
                env.catalog_hash, expected_catalog_hash
            )));
        }
        Ok(env)
    }
}
