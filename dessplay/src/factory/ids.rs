//! Catalog identifiers: positions in the tables of `catalog.ron`.
//!
//! A position means nothing once the catalog has changed, so a save also names what
//! each of its positions stood for ([`CatalogNames`]). While it is read back, every
//! identifier in it is looked up by that name ([`CatalogNames::translating`]): this
//! happens in the identifiers' own `Deserialize`, so nothing that holds one needs to
//! know, and entries may be added to the catalog anywhere.

use std::cell::RefCell;

use serde::{Deserialize, Serialize};

use crate::factory::catalog::Catalog;

/// The names in each table of a catalog, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogNames {
    items: Vec<String>,
    /// With their footprints, which saved cells depend on.
    machines: Vec<String>,
    recipes: Vec<String>,
    props: Vec<String>,
    milestones: Vec<String>,
}

/// Where each saved position went, or the name that is no longer there.
type Moves = Vec<Result<u16, String>>;

#[derive(Default)]
struct Translation {
    items: Moves,
    machines: Moves,
    recipes: Moves,
    props: Moves,
    milestones: Moves,
    /// Something the save uses that the catalog lacks.
    missing: Option<String>,
}

thread_local! {
    static TRANSLATION: RefCell<Option<Translation>> = const { RefCell::new(None) };
}

/// Puts things back even if reading panics.
struct Scope;

impl Drop for Scope {
    fn drop(&mut self) {
        TRANSLATION.with(|t| *t.borrow_mut() = None);
    }
}

impl CatalogNames {
    /// The names `catalog` uses.
    pub fn of(catalog: &Catalog) -> Self {
        Self {
            items: catalog.items.iter().map(|i| i.slug.clone()).collect(),
            machines: catalog
                .machines
                .iter()
                .map(|m| {
                    let (w, h) = m.size;
                    let (sw, sh) = m.spacious.size;
                    let port = m
                        .kinetic_port
                        .map(|p| format!(" {},{} {:?}", p.rel.0, p.rel.1, p.dir));
                    format!("{} {w}x{h} {sw}x{sh}{}", m.slug, port.unwrap_or_default())
                })
                .collect(),
            recipes: catalog.recipes.iter().map(|r| r.slug.clone()).collect(),
            props: catalog
                .living_props
                .iter()
                .map(|p| format!("{} {:?}", p.slug, p.slot))
                .collect(),
            milestones: catalog.milestones.iter().map(|m| m.slug.clone()).collect(),
        }
    }

    /// Run `read`, turning positions in `self` into positions in `now`. If `read` came
    /// across something `now` doesn't have, returns its name instead.
    pub fn translating<T>(&self, now: &Self, read: impl FnOnce() -> T) -> Result<T, String> {
        let moves = |then: &[String], now: &[String]| -> Moves {
            then.iter()
                .map(|name| {
                    now.iter()
                        .position(|n| n == name)
                        .and_then(|i| u16::try_from(i).ok())
                        .ok_or_else(|| name.clone())
                })
                .collect()
        };
        let translation = Translation {
            items: moves(&self.items, &now.items),
            machines: moves(&self.machines, &now.machines),
            recipes: moves(&self.recipes, &now.recipes),
            props: moves(&self.props, &now.props),
            milestones: moves(&self.milestones, &now.milestones),
            missing: None,
        };
        TRANSLATION.with(|t| *t.borrow_mut() = Some(translation));
        let scope = Scope;
        let out = read();
        let missing = TRANSLATION.with(|t| t.borrow_mut().as_mut().and_then(|t| t.missing.take()));
        drop(scope);
        missing.map_or(Ok(out), Err)
    }
}

fn translate(raw: u16, table: impl FnOnce(&Translation) -> &Moves) -> Result<u16, String> {
    TRANSLATION.with(|t| {
        let mut t = t.borrow_mut();
        let Some(t) = t.as_mut() else {
            return Ok(raw);
        };
        let found = table(t)
            .get(usize::from(raw))
            .cloned()
            .unwrap_or_else(|| Err(format!("#{raw}")));
        if let Err(name) = &found {
            t.missing.get_or_insert_with(|| name.clone());
        }
        found
    })
}

macro_rules! catalog_id {
    ($(#[$doc:meta])* $name:ident, $table:ident) => {
        $(#[$doc])*
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(into = "u16", try_from = "u16")]
        pub struct $name(pub u16);

        impl From<$name> for u16 {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl TryFrom<u16> for $name {
            type Error = String;

            fn try_from(raw: u16) -> Result<Self, String> {
                translate(raw, |t| &t.$table).map(Self)
            }
        }
    };
}

catalog_id!(
    /// Interned item identifier.
    ItemId,
    items
);
catalog_id!(
    /// Interned recipe identifier.
    RecipeId,
    recipes
);
catalog_id!(
    /// Interned machine archetype identifier.
    MachineId,
    machines
);
catalog_id!(
    /// Interned living-space prop identifier.
    PropId,
    props
);
catalog_id!(
    /// Interned progression milestone identifier.
    MilestoneId,
    milestones
);
