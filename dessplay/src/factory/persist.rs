//! Versioned local SQLite persistence (8-byte `b"DSF1"` header + deflate-compressed
//! RON + base64, `< 15 KiB`) and the [`DepotBridge`] trait abstracting Phase 1 local
//! off-screen Vault storage from Phase 2's CRDT `FactoryDepotManifest`.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};

use base64::Engine as _;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};

use crate::factory::brain::Brain;
use crate::factory::catalog::{Catalog, ItemId};
use crate::factory::chat_mine::ChatQuarry;
use crate::factory::ids::CatalogNames;
use crate::factory::world::{World, default_t1_machines};

/// 4-byte magic prefix for versioned self-describing factory saves (`DSF1`).
pub const FACTORY_SAVE_MAGIC: [u8; 4] = *b"DSF1";

/// Fixed binary header length (`4B magic + 4B LE version`).
pub const FACTORY_SAVE_HEADER_LEN: usize = 8;

/// Current binary save format version stored in SQLite KV `"factory_state"`.
pub const FACTORY_SAVE_VERSION: u32 = 9;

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

/// Typed persistence error distinguishing newer-client saves (which must stay
/// preserved on disk) from obsolete legacy or catalog-incompatible saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistError {
    /// Pre-`DSF1` headerless save or older version (`found < FACTORY_SAVE_VERSION`).
    IncompatibleLegacy {
        /// Human-readable reason.
        detail: String,
    },
    /// Save produced by a newer client binary (`found > FACTORY_SAVE_VERSION`).
    NewerVersion {
        /// Version stored in the save header.
        found: u32,
        /// Highest version supported by this binary.
        supported: u32,
    },
    /// The save uses something the catalog no longer has, or whose shape changed.
    CatalogChanged {
        /// What is missing.
        missing: String,
    },
    /// Base64, deflate, or RON payload encoding/decoding error.
    Corrupt(String),
}

impl PersistError {
    /// True iff the existing on-disk save should be preserved untouched
    /// (`keep_unsaved`) rather than overwritten with a fresh workshop.
    pub const fn should_preserve_existing_save(&self) -> bool {
        matches!(self, Self::NewerVersion { .. })
    }
}

impl fmt::Display for PersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompatibleLegacy { detail } => {
                write!(f, "incompatible legacy factory save: {detail}")
            }
            Self::NewerVersion { found, supported } => write!(
                f,
                "factory save version {found} is newer than supported version {supported}"
            ),
            Self::CatalogChanged { missing } => {
                write!(
                    f,
                    "the catalog no longer has {missing}, which the save uses"
                )
            }
            Self::Corrupt(msg) => write!(f, "corrupt factory save: {msg}"),
        }
    }
}

impl std::error::Error for PersistError {}

/// Schema-tolerant RON payload stored deflated after the `DSF1` header and
/// a line with the [`CatalogNames`] its identifiers refer to.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct FactorySavePayload {
    rng_state: u64,
    world: World,
    quarry: ChatQuarry,
    depot: LocalDepotBridge,
    brain: Brain,
}

/// Versioned save envelope written as base64 into SQLite KV `"factory_state"`.
#[derive(Clone, Debug)]
pub struct FactorySaveEnvelope {
    /// Save format version (`FACTORY_SAVE_VERSION`).
    pub version: u32,
    /// Deterministic RNG seed state.
    pub rng_state: u64,
    /// Full factory world state.
    pub world: World,
    /// Upper-third chat quarry depletion masks.
    pub quarry: ChatQuarry,
    /// Phase 1 local off-screen Vault state.
    pub depot: LocalDepotBridge,
    /// Full worker pool & rolling brain telemetry.
    pub brain: Brain,
}

impl FactorySaveEnvelope {
    /// Encode to a compact base64 string: `DSF1` header + deflate-compressed RON
    /// (schema-tolerant for additive `#[serde(default)]` fields!).
    pub fn encode_base64(&self, catalog: &Catalog) -> Result<String, PersistError> {
        let payload = FactorySavePayload {
            rng_state: self.rng_state,
            world: self.world.clone(),
            quarry: self.quarry.clone(),
            depot: self.depot.clone(),
            brain: self.brain.clone(),
        };
        let encode_error = |e: ron::Error| PersistError::Corrupt(format!("RON encode error: {e}"));
        let mut ron_text = ron::to_string(&CatalogNames::of(catalog)).map_err(encode_error)?;
        ron_text.push('\n');
        ron_text.push_str(&ron::to_string(&payload).map_err(encode_error)?);
        let mut raw = Vec::with_capacity(FACTORY_SAVE_HEADER_LEN + ron_text.len() / 3);
        raw.extend_from_slice(&FACTORY_SAVE_MAGIC);
        raw.extend_from_slice(&self.version.to_le_bytes());

        let mut enc = DeflateEncoder::new(raw, Compression::default());
        enc.write_all(ron_text.as_bytes())
            .map_err(|e| PersistError::Corrupt(format!("deflate write error: {e}")))?;
        let finished = enc
            .finish()
            .map_err(|e| PersistError::Corrupt(format!("deflate finish error: {e}")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(finished))
    }

    /// Decode from a base64 string, validating the `DSF1` header (magic, version)
    /// BEFORE inflating/parsing the RON payload. The save may come from an older
    /// `catalog`, as long as this one still has everything it uses.
    pub fn decode_base64(encoded: &str, catalog: &Catalog) -> Result<Self, PersistError> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|e| PersistError::Corrupt(format!("base64 decode error: {e}")))?;
        if raw.len() < FACTORY_SAVE_HEADER_LEN || raw[..4] != FACTORY_SAVE_MAGIC {
            return Err(PersistError::IncompatibleLegacy {
                detail: "missing DSF1 header (pre-v8 legacy save)".to_string(),
            });
        }
        let found_version = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        if found_version < FACTORY_SAVE_VERSION {
            return Err(PersistError::IncompatibleLegacy {
                detail: format!(
                    "save version {found_version} is older than supported {FACTORY_SAVE_VERSION}"
                ),
            });
        }
        if found_version > FACTORY_SAVE_VERSION {
            return Err(PersistError::NewerVersion {
                found: found_version,
                supported: FACTORY_SAVE_VERSION,
            });
        }

        let mut dec = DeflateDecoder::new(&raw[FACTORY_SAVE_HEADER_LEN..]);
        let mut ron_text = String::new();
        dec.read_to_string(&mut ron_text)
            .map_err(|e| PersistError::Corrupt(format!("deflate decode error: {e}")))?;
        let decode_error = |e| PersistError::Corrupt(format!("RON decode error: {e}"));
        let (names, body) = ron_text
            .split_once('\n')
            .ok_or_else(|| PersistError::Corrupt("no catalog names".to_string()))?;
        let names: CatalogNames = ron::from_str(names).map_err(decode_error)?;
        let mut payload: FactorySavePayload = names
            .translating(&CatalogNames::of(catalog), || ron::from_str(body))
            .map_err(|missing| PersistError::CatalogChanged { missing })?
            .map_err(decode_error)?;
        // Basic machines added since.
        payload
            .world
            .unlocked_machines
            .extend(default_t1_machines(catalog));
        Ok(Self {
            version: found_version,
            rng_state: payload.rng_state,
            world: payload.world,
            quarry: payload.quarry,
            depot: payload.depot,
            brain: payload.brain,
        })
    }
}
