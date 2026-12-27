//! What Isako feels like doing: the economics behind her choice of task.
//!
//! Every [`Chore`] on offer is worth something to the workshop. That is weighed by
//! how much a twelve-year-old likes the work and how fresh it still feels, and she
//! does the one that comes out on top. All three have diminishing returns, so
//! sooner or later a swim beats carrying one more ingot.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::factory::catalog::ItemId;

/// A kind of thing Isako can decide to spend her time on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Chore {
    /// Build what is chalked out on the floor.
    Build,
    /// Make something for her Living Space.
    Furnish,
    /// Lay wooden floorboards over the bare dirt inside her alcove.
    Flooring,
    /// Move a piece of furniture to a better spot in her alcove.
    Rearrange,
    /// Plant, weed, or thin her flowerbed on the southwest side of the river.
    Garden,
    /// Plant and chop trees.
    Grove,
    /// Have, or order, something nice to eat or drink.
    Snack,
    /// Sell surplus at the Trade Post.
    Trade,
    /// Make this part for the current project.
    Project(ItemId),
    /// Mine coal and leave it in a pile next to the chat, for the Mojos.
    Coal,
    /// Feed and empty machines by hand.
    Tend,
    /// Clear things off the floor.
    Tidy,
    /// Go swimming.
    Swim,
    /// Cast a line at the pond.
    Fish,
    /// Buy a book.
    BuyBook,
    /// Read outdoors.
    Read,
    /// Sit outdoors and space out.
    Daydream,
    /// Laze about at home.
    Loaf,
}

impl Chore {
    /// How much she likes doing this, in percent.
    fn liking(self) -> u64 {
        match self {
            Self::Snack => 150,
            Self::Furnish => 130,
            Self::Rearrange | Self::Garden => 125,
            Self::Build => 120,
            Self::Flooring => 115,
            Self::BuyBook => 110,
            Self::Grove | Self::Swim | Self::Fish | Self::Read | Self::Daydream | Self::Loaf => 100,
            Self::Trade => 90,
            Self::Project(_) => 80,
            // Digging is all right, and leaving it for the Mojos is better still.
            Self::Coal => 60,
            // Manual labour.
            Self::Tend => 30,
            Self::Tidy => 15,
        }
    }

    /// Boredom at which the chore appeals half as much. Treats wear off sooner.
    fn half_bored(self) -> u64 {
        if self.is_leisure() { 600 } else { 1_200 }
    }

    /// Time off, as opposed to work.
    pub fn is_leisure(self) -> bool {
        matches!(
            self,
            Self::Swim | Self::Fish | Self::Read | Self::Daydream | Self::Loaf | Self::Snack
        )
    }
}

/// How often boredom fades a little (15 seconds).
const FADE_EVERY_TICKS: u64 = 60;
/// How much more the task she is in the middle of appeals to her.
const UNDER_WAY: u64 = 2;
/// Maximum beauty drive urgency (`0` = completely content, `1_000` = strongly craving beauty).
pub const BEAUTY_NEED_MAX: u32 = 1_000;
/// Minimum environmental beauty score (`0..=100`) that actively soothes her beauty drive.
pub const BEAUTY_ENV_THRESHOLD: u32 = 20;

/// Isako's current chore, beauty drive, and how tired she is of each chore.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Whims {
    /// What she is doing.
    pub doing: Option<Chore>,
    /// Whether she is in the middle of it, rather than between two rounds.
    pub under_way: bool,
    /// Boredom with each chore: grows while she does it, halves in about 6 minutes.
    pub bored: BTreeMap<Chore, u32>,
    /// Environmental beauty drive (`0` = fulfilled, `BEAUTY_NEED_MAX` = craving pleasant
    /// surroundings). Rises slowly on the plain factory floor, drains while spending time
    /// in her organised living space or by her blooming flowerbed, and is also relieved by
    /// tending the bed or organising her alcove.
    #[serde(default)]
    pub beauty_need: u32,
}

impl Whims {
    /// How much `chore` appeals to her right now, given its `worth` to the workshop.
    pub fn appeal(&self, chore: Chore, worth: u64) -> u64 {
        let mut bored = u64::from(self.bored.get(&chore).copied().unwrap_or(0));
        if chore.is_leisure() {
            // Any time off takes some of the shine off the rest, or more ways to
            // spend it would mean more of it.
            let others = self.bored.iter().filter(|(c, _)| c.is_leisure());
            let others: u64 = others.map(|(_, &b)| u64::from(b)).sum();
            bored += (others - bored) / 2;
        }
        let half = chore.half_bored();
        let appeal = worth * chore.liking() * half / (half + bored);
        if self.under_way && self.doing == Some(chore) {
            appeal * UNDER_WAY
        } else {
            appeal
        }
    }

    /// One tick passes in an environment with beauty score `env_beauty` (`0..=100`).
    pub fn tick(&mut self, now: u64, env_beauty: u32) {
        if let Some(chore) = self.doing {
            *self.bored.entry(chore).or_insert(0) += 4;
        }
        if now.is_multiple_of(FADE_EVERY_TICKS) {
            self.bored.retain(|_, b| {
                *b -= b.div_ceil(32);
                *b > 0
            });
        }
        if env_beauty >= BEAUTY_ENV_THRESHOLD {
            let relief = (env_beauty / 12).max(1);
            self.beauty_need = self.beauty_need.saturating_sub(relief);
        } else if now.is_multiple_of(4) {
            self.beauty_need = (self.beauty_need + 1).min(BEAUTY_NEED_MAX);
        }
    }

    /// Direct beauty-drive relief from actively tending the flowerbed or organising
    /// her living space.
    pub fn satisfy_beauty(&mut self, amount: u32) {
        self.beauty_need = self.beauty_need.saturating_sub(amount);
    }

    /// Current beauty satisfaction as a human-friendly percentage (`0..=100`).
    pub fn beauty_satisfaction_pct(&self) -> u32 {
        BEAUTY_NEED_MAX.saturating_sub(self.beauty_need.min(BEAUTY_NEED_MAX)) / 10
    }
}

/// `most` for the first unit, halving once there are `half` of them already.
pub fn diminishing(most: u64, half: u64, have: u64) -> u64 {
    most * half / (half + have)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anything_gets_old_and_a_break_makes_it_fresh_again() {
        let mut whims = Whims {
            doing: Some(Chore::Tend),
            ..Whims::default()
        };
        let fresh = whims.appeal(Chore::Tend, 1_000);
        let mut last = fresh;
        for now in 1..=2_400 {
            whims.tick(now, 0);
            if now % 240 == 0 {
                let appeal = whims.appeal(Chore::Tend, 1_000);
                assert!(appeal < last, "still {appeal} after {now} ticks");
                last = appeal;
            }
        }
        whims.doing = Some(Chore::Swim);
        for now in 1..=9_600 {
            whims.tick(now, 0);
        }
        assert!(whims.appeal(Chore::Tend, 1_000) > fresh * 9 / 10);
    }

    #[test]
    fn beauty_drive_rises_in_plain_factory_and_drains_in_beautiful_places() {
        let mut whims = Whims::default();
        assert_eq!(whims.beauty_need, 0);
        for now in 1..=2_400 {
            whims.tick(now, 0);
        }
        assert!(
            whims.beauty_need >= 500,
            "beauty need should rise on plain floor"
        );
        let peak = whims.beauty_need;
        for now in 2_401..=2_520 {
            whims.tick(now, 90);
        }
        assert!(
            whims.beauty_need < peak / 4,
            "being in a beautiful place should quickly fulfill beauty need (peak={peak}, now={})",
            whims.beauty_need
        );
    }
}
