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
            Self::Rearrange => 125,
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

/// Isako's current chore, and how tired she is of each.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Whims {
    /// What she is doing.
    pub doing: Option<Chore>,
    /// Whether she is in the middle of it, rather than between two rounds.
    pub under_way: bool,
    /// Boredom with each chore: grows while she does it, halves in about 6 minutes.
    pub bored: BTreeMap<Chore, u32>,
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

    /// One tick passes.
    pub fn tick(&mut self, now: u64) {
        if let Some(chore) = self.doing {
            *self.bored.entry(chore).or_insert(0) += 4;
        }
        if now.is_multiple_of(FADE_EVERY_TICKS) {
            self.bored.retain(|_, b| {
                *b -= b.div_ceil(32);
                *b > 0
            });
        }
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
            whims.tick(now);
            if now % 240 == 0 {
                let appeal = whims.appeal(Chore::Tend, 1_000);
                assert!(appeal < last, "still {appeal} after {now} ticks");
                last = appeal;
            }
        }
        whims.doing = Some(Chore::Swim);
        for now in 1..=9_600 {
            whims.tick(now);
        }
        assert!(whims.appeal(Chore::Tend, 1_000) > fresh * 9 / 10);
    }
}
