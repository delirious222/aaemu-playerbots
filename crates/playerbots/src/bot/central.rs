//! The central reading of one bot: what it needs now, from a dossier of what the bot itself knows.
//!
//! This is the part of the "central AI" that reasons about one bot at a time. It is deliberately
//! not omniscient: everything in the [`Dossier`] comes from the bot's own state (its position,
//! gear, quest log, recent goals) and its own journal (relationships). Nothing about other bots,
//! the server's economy or zones the bot has never seen is read here, and the text produced
//! contains no more than the dossier holds.
//!
//! * **Needs.** [`needs`] turns the dossier into at most [`MAX_NEEDS`] needs, the most urgent
//!   first: recover health, rethink after a failure, better gear, progress towards the level
//!   cap, money, company of a friend. The function is pure and deterministic, so it also works
//!   without a model.
//! * **Text.** [`describe`] renders the dossier and the needs as a few short lines that the
//!   director appends to its situation text (`llm.director_needs`). The model still only chooses
//!   among the options the brain offers: the central reading changes what it is told, not what
//!   it may do.
//! * **Division of labour.** The model plans goals; the brain executes them; the controllers
//!   (motion, combat, interaction, inventory) do the immediate work. None of that is repeated
//!   here.

use std::fmt::Write as _;

use smallvec::SmallVec;

use super::cmd::GoalKind;
use super::ctx::Ctx;
use super::gear::eval::{self, Fit, Tier};
use crate::journal::Relationships;

/// The level cap of the 1.2 client.
pub const LEVEL_CAP: u8 = 50;
/// Needs reported at most.
pub const MAX_NEEDS: usize = 4;
/// Below this health the first need is to recover.
const LOW_HP_PCT: u8 = 40;
/// A gear deficit ([`eval::deficit`]) from this value on is a need.
const GEAR_DEFICIT: f32 = 0.35;
/// Copper per level under which the bot counts as short of money.
const MONEY_PER_LEVEL: i64 = 2_000;
/// Trust from which another character counts as a friend.
const FRIEND_TRUST: i8 = 30;

/// A character the bot trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Friend {
    /// Trust, -100..=100.
    pub trust: i8,
    /// Parties the two shared.
    pub shared_parties: u16,
}

/// What the bot knows about itself, as the central reading sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Dossier<'a> {
    /// Level.
    pub level: u8,
    /// Hit points in percent.
    pub hp_pct: u8,
    /// Copper.
    pub money: i64,
    /// How far the core gear slots are below the level's tier, 0 (fine) to 1 (empty); `None`
    /// while the bot does not know its equipment yet.
    pub gear_deficit: Option<f32>,
    /// Quests in progress.
    pub quests_active: usize,
    /// Quests completed.
    pub quests_done: usize,
    /// The last goals and whether they finished well, oldest first.
    pub recent: &'a [(GoalKind, bool)],
    /// How many characters the bot trusts.
    pub friends: usize,
    /// The one it trusts most.
    pub best_friend: Option<Friend>,
}

/// What a bot needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Health is low.
    Recover,
    /// Several goals in a row failed: a break and something easier.
    Break,
    /// The last goal failed.
    Rethink,
    /// The worn gear is below what the level asks.
    Gear,
    /// The level cap is not reached.
    Progress,
    /// Money is short for the level.
    Money,
    /// A trusted character could be joined.
    Company,
}

/// The needs of one bot, most urgent first.
pub type Needs = SmallVec<[Need; MAX_NEEDS]>;

impl Need {
    /// One short phrase for the situation text.
    pub fn text(self) -> &'static str {
        match self {
            Need::Recover => "recover health before anything risky",
            Need::Break => {
                "take a break and do something easier before trying the hard thing again"
            }
            Need::Rethink => "rethink the approach after the failure before trying again",
            Need::Gear => "improve the worn gear (armor and weapons)",
            Need::Progress => "keep progressing towards the level cap",
            Need::Money => "earn money",
            Need::Company => "join a trusted friend for some adventure",
        }
    }
}

/// The needs of the bot described by `d`, most urgent first, at most [`MAX_NEEDS`].
pub fn needs(d: &Dossier<'_>) -> Needs {
    let mut out = Needs::new();
    let mut add = |n: Need| {
        if out.len() < MAX_NEEDS && !out.contains(&n) {
            out.push(n);
        }
    };
    if d.hp_pct < LOW_HP_PCT {
        add(Need::Recover);
    }
    if mood(d.recent) == Mood::Frustrated {
        add(Need::Break);
    }
    if d.recent.last().is_some_and(|&(_, ok)| !ok) {
        add(Need::Rethink);
    }
    if d.gear_deficit.is_some_and(|x| x >= GEAR_DEFICIT) {
        add(Need::Gear);
    }
    if d.level < LEVEL_CAP {
        add(Need::Progress);
    }
    if d.money < i64::from(d.level.max(1)) * MONEY_PER_LEVEL {
        add(Need::Money);
    }
    if d.best_friend.is_some() {
        add(Need::Company);
    }
    out
}

/// How the bot feels about how it has been doing, from its last goals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    /// The last goals went well.
    Confident,
    /// Neither streak.
    Steady,
    /// Most of the last goals failed.
    Frustrated,
}

/// The goals that count for the mood.
const MOOD_WINDOW: usize = 5;

/// The mood after `recent` (oldest first): frustrated when at least three of the last five goals
/// failed, confident after three good ones in a row.
pub fn mood(recent: &[(GoalKind, bool)]) -> Mood {
    let last = &recent[recent.len().saturating_sub(MOOD_WINDOW)..];
    if last.iter().filter(|&&(_, ok)| !ok).count() >= 3 {
        Mood::Frustrated
    } else if last.len() >= 3 && last[last.len() - 3..].iter().all(|&(_, ok)| ok) {
        Mood::Confident
    } else {
        Mood::Steady
    }
}

/// The friends in a journal's relationships: how many, and the one trusted most.
pub fn friends_of(rel: &Relationships) -> (usize, Option<Friend>) {
    let mut friends = rel.entries.iter().filter(|r| r.trust >= FRIEND_TRUST);
    let count = friends.clone().count();
    let best = friends.by_ref().max_by_key(|r| r.trust).map(|r| Friend {
        trust: r.trust,
        shared_parties: r.shared_parties,
    });
    (count, best)
}

/// The dossier and the needs as a few lines for the situation text (empty lines are left out).
pub fn describe(d: &Dossier<'_>) -> String {
    let mut out = String::with_capacity(320);
    if let Some(x) = d.gear_deficit {
        let _ = writeln!(
            out,
            "Gear: the core slots are {}% below what your level asks.",
            (x.clamp(0.0, 1.0) * 100.0).round() as u32
        );
    }
    let _ = writeln!(
        out,
        "Progress: {} quests in progress, {} completed{}.",
        d.quests_active,
        d.quests_done,
        if d.level >= LEVEL_CAP {
            " (level cap reached)"
        } else {
            ""
        }
    );
    match d.best_friend {
        Some(f) => {
            let _ = writeln!(
                out,
                "Friends: {} characters you trust; the closest (trust {}) shared {} parties with you.",
                d.friends, f.trust, f.shared_parties
            );
        }
        None => out.push_str("Friends: no character you trust yet.\n"),
    }
    match mood(d.recent) {
        Mood::Frustrated => out.push_str("Mood: frustrated, most of your last goals failed.\n"),
        Mood::Confident => out.push_str("Mood: confident, your last goals went well.\n"),
        Mood::Steady => {}
    }
    let list = needs(d);
    if list.is_empty() {
        out.push_str("Needs: nothing pressing; follow your personality.\n");
    } else {
        out.push_str("Needs now, most urgent first: ");
        for (i, n) in list.iter().enumerate() {
            if i > 0 {
                out.push_str("; ");
            }
            out.push_str(n.text());
        }
        out.push_str(".\n");
    }
    out.push_str("Use only the facts above; do not assume anything else about the world.\n");
    out
}

/// The dossier of the bot of `ctx`, read from its own state and journal only.
pub fn dossier_of<'a>(ctx: &Ctx<'_>, recent: &'a [(GoalKind, bool)]) -> Dossier<'a> {
    let st = &*ctx.state;
    let gear_deficit = (!st.equipment.is_empty()).then(|| {
        let fit = Fit::of(&ctx.persona.archetype);
        let facts = ctx.world.gear();
        let worn = super::gear::worn_of(st, st.gear.as_deref(), facts, &fit);
        eval::deficit(&worn, &Tier::of_level(st.me.level), &fit)
    });
    let (friends, best_friend) = ctx
        .hub
        .journal
        .read(ctx.persona.id, |j| friends_of(&j.relationships));
    Dossier {
        level: st.me.level,
        hp_pct: st.me.hp_pct(),
        money: st.me.money,
        gear_deficit,
        quests_active: st.quests.active.len(),
        quests_done: st.quests.completed.len(),
        recent,
        friends,
        best_friend,
    }
}

/// The lines the director appends to its situation text for the bot of `ctx`.
pub fn text(ctx: &Ctx<'_>, recent: &[(GoalKind, bool)]) -> String {
    describe(&dossier_of(ctx, recent))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base<'a>(recent: &'a [(GoalKind, bool)]) -> Dossier<'a> {
        Dossier {
            level: 20,
            hp_pct: 100,
            money: 1_000_000,
            gear_deficit: Some(0.0),
            quests_active: 3,
            quests_done: 40,
            recent,
            friends: 0,
            best_friend: None,
        }
    }

    #[test]
    fn a_healthy_leveling_bot_needs_to_progress() {
        let d = base(&[]);
        assert_eq!(needs(&d).as_slice(), &[Need::Progress]);
    }

    #[test]
    fn low_health_comes_first_then_the_failure() {
        let recent = [(GoalKind::Quest, true), (GoalKind::Grind, false)];
        let d = Dossier {
            hp_pct: 20,
            ..base(&recent)
        };
        assert_eq!(
            needs(&d).as_slice(),
            &[Need::Recover, Need::Rethink, Need::Progress]
        );
    }

    #[test]
    fn repeated_failures_make_the_bot_frustrated_and_ask_for_a_break() {
        let recent = [
            (GoalKind::Quest, true),
            (GoalKind::Grind, false),
            (GoalKind::Quest, false),
            (GoalKind::Grind, false),
        ];
        let d = base(&recent);
        assert_eq!(mood(&recent), Mood::Frustrated);
        assert_eq!(
            needs(&d).as_slice(),
            &[Need::Break, Need::Rethink, Need::Progress]
        );
        assert!(describe(&d).contains("Mood: frustrated"));
    }

    #[test]
    fn three_good_goals_in_a_row_are_confidence_and_old_failures_fade() {
        let recent = [
            (GoalKind::Grind, false),
            (GoalKind::Grind, false),
            (GoalKind::Grind, false),
            (GoalKind::Quest, true),
            (GoalKind::Quest, true),
            (GoalKind::Quest, true),
        ];
        assert_eq!(mood(&recent), Mood::Confident);
        assert_eq!(mood(&recent[..2]), Mood::Steady);
        assert_eq!(mood(&[]), Mood::Steady);
    }

    #[test]
    fn a_lost_fight_means_rethinking_before_going_again() {
        let recent = [(GoalKind::Duel, false)];
        let n = needs(&base(&recent));
        assert_eq!(n[0], Need::Rethink);
    }

    #[test]
    fn a_capped_bot_with_poor_gear_needs_gear_not_progress() {
        let d = Dossier {
            level: LEVEL_CAP,
            gear_deficit: Some(0.6),
            ..base(&[])
        };
        let n = needs(&d);
        assert_eq!(n.as_slice(), &[Need::Gear]);
        assert!(describe(&d).contains("level cap reached"));
    }

    #[test]
    fn a_weak_gear_leveler_keeps_progressing_and_improves_gear() {
        let d = Dossier {
            level: 12,
            gear_deficit: Some(0.5),
            ..base(&[])
        };
        assert_eq!(needs(&d).as_slice(), &[Need::Gear, Need::Progress]);
    }

    #[test]
    fn a_trusted_friend_is_a_need_for_company() {
        let d = Dossier {
            friends: 1,
            best_friend: Some(Friend {
                trust: 55,
                shared_parties: 4,
            }),
            ..base(&[])
        };
        let n = needs(&d);
        assert_eq!(n.as_slice(), &[Need::Progress, Need::Company]);
        assert!(describe(&d).contains("trust 55"));
    }

    #[test]
    fn short_money_is_a_need_and_the_list_is_capped() {
        let recent = [(GoalKind::Quest, false)];
        let d = Dossier {
            hp_pct: 10,
            money: 0,
            gear_deficit: Some(0.9),
            best_friend: Some(Friend {
                trust: 90,
                shared_parties: 9,
            }),
            ..base(&recent)
        };
        let n = needs(&d);
        assert_eq!(n.len(), MAX_NEEDS);
        assert_eq!(n[0], Need::Recover);
        assert!(!n.contains(&Need::Company));
    }

    #[test]
    fn nothing_pressing_says_so_and_unknown_gear_is_not_invented() {
        let d = Dossier {
            level: LEVEL_CAP,
            gear_deficit: None,
            ..base(&[])
        };
        assert!(needs(&d).is_empty());
        let text = describe(&d);
        assert!(text.contains("nothing pressing"));
        assert!(!text.contains("Gear:"), "{text}");
        assert!(text.contains("Use only the facts above"));
    }

    #[test]
    fn friends_are_counted_from_the_relationships() {
        let mut rel = Relationships::default();
        rel.update(10, |r| r.change_trust(60));
        rel.update(11, |r| r.change_trust(35));
        rel.update(12, |r| r.change_trust(-40));
        let (count, best) = friends_of(&rel);
        assert_eq!(count, 2);
        assert_eq!(best.map(|f| f.trust), Some(60));
        assert_eq!(friends_of(&Relationships::default()), (0, None));
    }
}
