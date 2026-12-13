//! Item suggestions from bundled ARAM Mayhem statistics (`data/builds.json`), adjusted with
//! League-specific build rules: AD/AP build lane lock-in, crit cap, attack-speed needs, late-game
//! stacking avoidance, and live enemy team damage profiles.

use serde::Deserialize;
use std::{collections::HashMap, path::Path};

#[derive(Deserialize)]
pub struct Builds {
    pub source_patch: String,
    pub games: u64,
    items: HashMap<u32, Item>,
    champions: HashMap<String, Champion>,
}

#[derive(Deserialize)]
struct Item {
    name: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct Champion {
    games: u32,
    win: f64,
    #[serde(default)]
    #[allow(dead_code)]
    ap: bool,
    routes: Vec<Route>,
    /// Finished items held by at least 1% of the champion's players: (item, games, win rate).
    items: Vec<(u32, u32, f64)>,
    #[serde(default)]
    boots: Vec<(u32, u32, f64)>,
    #[serde(default)]
    boot_games: u32,
    #[serde(default)]
    weapon: Vec<u32>,
}

#[derive(Deserialize)]
struct Route {
    items: Vec<u32>,
    games: u32,
    win: f64,
}

/// An enemy player's champion and live items from the Live Client Data API.
#[derive(Default, PartialEq, Clone, Debug)]
pub struct Enemy {
    pub champion: String,
    pub items: Vec<u32>,
}

/// What the Live Client Data API reports for the local player and enemy team.
#[derive(Default, PartialEq, Clone, Debug)]
pub struct Loadout {
    pub items: Vec<u32>,
    pub enemies: Vec<Enemy>,
    /// Whether the local player is currently dead (at the respawn shop).
    pub is_dead: bool,
    /// Seconds since the game started.
    pub game_time: f64,
    pub current_gold: f64,
    pub ability_power: f64,
    pub attack_damage: f64,
    /// Active player champion level (1..=18) from Live Client Data API.
    pub level: u8,
    /// Current `[Q, W, E, R]` ability ranks from Live Client Data API.
    pub skill_levels: [u8; 4],
}

impl Loadout {
    /// True when `other` would produce the same build & skill advice (items, enemies, level/skills,
    /// and escAPADe AP-zero state), so a ticking clock or gold total doesn't force redraws.
    pub fn same_build_inputs(&self, other: &Self) -> bool {
        self.items == other.items
            && self.enemies == other.enemies
            && self.level == other.level
            && self.skill_levels == other.skill_levels
            && (self.ability_power < 1.0) == (other.ability_power < 1.0)
    }

    /// True while the player is likely to be shopping: dead, or still in the opening shop phase.
    pub fn in_shop_window(&self) -> bool {
        self.is_dead || self.game_time < 45.0
    }
}

/// A manual build-lane choice that overrides the automatic AD/AP/Tank detection.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LaneOverride {
    #[default]
    Auto,
    Ad,
    Ap,
    Tank,
}

impl LaneOverride {
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Ad,
            Self::Ad => Self::Ap,
            Self::Ap => Self::Tank,
            Self::Tank => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Ad => "AD",
            Self::Ap => "AP",
            Self::Tank => "Tank",
        }
    }
}

pub struct CoreRoute<'a> {
    /// Core route in build order, with whether each item is already held.
    pub items: Vec<(&'a str, bool)>,
    /// Published route stats when sourced directly from AramHex; `None` when synthesized for a lane.
    pub win: Option<f64>,
    pub games: Option<u32>,
}

pub struct Plan<'a> {
    pub route: Option<CoreRoute<'a>>,
    /// Short League-aware summary of the current build state (e.g. "AD Crit · 100% crit · needs AS").
    pub summary: String,
    pub next: Option<Pick<'a>>,
    pub options: Vec<&'a str>,
    pub defense: Option<Defense<'a>>,
    pub boots: Option<&'a str>,
    /// One situational callout against the enemy team's healing, shields, or tanks.
    pub situational: Option<Situational<'a>>,
    /// Build-warping augment synergy tip when a relevant augment was picked (e.g. escAPADe, ADAPt).
    pub augment_tip: Option<Situational<'a>>,
    /// How many finished legendaries the suggestions took into account.
    pub owned: usize,
    pub full_build: bool,
}

/// A single compact ARAM callout such as "Vs Healing" with the items that answer it.
pub struct Situational<'a> {
    pub label: &'static str,
    pub items: Vec<&'a str>,
}

pub struct Pick<'a> {
    pub name: &'a str,
    /// Win rate of the champion's players holding the item, minus the champion's own, in points.
    pub edge: f64,
}

pub struct Defense<'a> {
    pub threat: usize,
    pub magic: bool,
    pub items: Vec<&'a str>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BuildLane {
    Ad,
    Ap,
    Tank,
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Threat {
    Magic,
    Physical,
    Tank,
    Support,
}

/// Items that share a unique passive, or that would only repeat each other's job.
const GROUPS: &[&[&str]] = &[
    &["Sterak's Gage", "Maw of Malmortius", "Immortal Shieldbow"],
    &[
        "Trinity Force",
        "Lich Bane",
        "Iceborn Gauntlet",
        "Essence Reaver",
    ],
    &[
        "Lord Dominik's Regards",
        "Mortal Reminder",
        "Serylda's Grudge",
    ],
    &[
        "Ravenous Hydra",
        "Titanic Hydra",
        "Profane Hydra",
        "Stridebreaker",
    ],
    &["Manamune", "Archangel's Staff", "Winter's Approach"],
    &["Banshee's Veil", "Edge of Night"],
    &[
        "Mortal Reminder",
        "Chempunk Chainsword",
        "Morellonomicon",
        "Thornmail",
    ],
    &["Void Staff", "Cryptbloom", "Bloodletter's Curse"],
];

/// Early-stacking / rush-only items that should not be recommended as 3rd–5th items.
const EARLY_ONLY: &[&str] = &[
    "Rod of Ages",
    "Heartsteel",
    "Yun Tal Wildarrows",
    "Manamune",
    "Archangel's Staff",
    "Winter's Approach",
    "Hubris",
];

/// Percentage penetration items that are weak as a 1st-item rush.
const LATE_PEN: &[&str] = &[
    "Lord Dominik's Regards",
    "Mortal Reminder",
    "Serylda's Grudge",
    "Void Staff",
    "Cryptbloom",
];

/// Items that strongly amplify or grant healing/shielding (synergize with Spirit Visage).
const SHIELD_HEAL_ITEMS: &[&str] = &[
    "Maw of Malmortius",
    "Immortal Shieldbow",
    "Sterak's Gage",
    "Bloodthirster",
    "Blade of The Ruined King",
    "Ravenous Hydra",
    "Endless Hunger",
    "Sundered Sky",
    "Eclipse",
    "Riftmaker",
    "Unending Despair",
];

/// Stat families used for secondary build affinity (Crit and AS have dedicated rules).
const STYLES: &[&str] = &[
    "Damage",
    "SpellDamage",
    "OnHit",
    "LifeSteal",
    "Mana",
    "Health",
    "Armor",
    "SpellBlock",
    "ArmorPenetration",
    "MagicPenetration",
];

/// Champions whose kit heals or sustains heavily enough to want Grievous Wounds.
const HEAVY_HEALERS: &[&str] = &[
    "soraka",
    "sona",
    "vladimir",
    "swain",
    "drmundo",
    "aatrox",
    "warwick",
    "briar",
    "sylas",
    "zac",
    "yuumi",
    "milio",
    "seraphine",
    "fiora",
    "olaf",
    "kayn",
    "nasus",
    "illaoi",
    "maokai",
    "rengar",
    "samira",
    "nilah",
];

const SUSTAIN_ITEMS: &[&str] = &[
    "Bloodthirster",
    "Blade of The Ruined King",
    "Ravenous Hydra",
    "Endless Hunger",
    "Spirit Visage",
    "Moonstone Renewer",
    "Riftmaker",
    "Warmog's Armor",
];

/// Items that apply Grievous Wounds.
const GRIEVOUS_ITEMS: &[&str] = &[
    "Mortal Reminder",
    "Chempunk Chainsword",
    "Morellonomicon",
    "Thornmail",
];

/// Champions that shield themselves or allies often enough to want Serpent's Fang.
const HEAVY_SHIELDERS: &[&str] = &[
    "lulu",
    "karma",
    "janna",
    "seraphine",
    "lux",
    "ivern",
    "tahmkench",
    "mordekaiser",
    "sett",
    "shen",
    "riven",
    "yone",
    "yasuo",
    "ambessa",
    "nautilus",
    "sion",
    "orianna",
];

const SHIELD_ITEMS: &[&str] = &[
    "Immortal Shieldbow",
    "Sterak's Gage",
    "Maw of Malmortius",
    "Kaenic Rookern",
    "Locket of the Iron Solari",
    "Eclipse",
    "Archangel's Staff",
];

const TANK_ITEMS: &[&str] = &[
    "Heartsteel",
    "Warmog's Armor",
    "Sunfire Aegis",
    "Hollow Radiance",
    "Thornmail",
    "Randuin's Omen",
    "Jak'Sho, The Protean",
    "Frozen Heart",
    "Unending Despair",
    "Kaenic Rookern",
    "Force of Nature",
    "Spirit Visage",
];

const AD_TANK_SHRED: &[&str] = &[
    "Lord Dominik's Regards",
    "Mortal Reminder",
    "Blade of The Ruined King",
    "Black Cleaver",
    "Terminus",
];

const AP_TANK_SHRED: &[&str] = &[
    "Liandry's Torment",
    "Void Staff",
    "Cryptbloom",
    "Bloodletter's Curse",
];

const SERPENTS_FANG: &str = "Serpent's Fang";

/// What the enemy team makes worth countering, and whether the player already has the answer.
#[derive(Default)]
struct Counters {
    anti_heal: bool,
    anti_shield: bool,
    tank_shred: bool,
}

const BERSERKERS_GREAVES: u32 = 3006;

/// Mayhem reports some items under six-digit mode IDs (123430 is Rite of Ruin, 3430).
pub fn item_key(id: u32) -> u32 {
    id % 10_000
}

impl Builds {
    pub fn load() -> Self {
        serde_json::from_str(include_str!("../data/builds.json")).expect("bundled build dataset")
    }

    /// Load `builds.json` from `override_dir` when present and valid, else the bundled dataset.
    pub fn load_with_override(override_dir: Option<&Path>) -> Self {
        override_dir
            .and_then(|dir| std::fs::read_to_string(dir.join("builds.json")).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(Self::load)
    }

    fn id_of(&self, name: &str) -> Option<u32> {
        self.items
            .iter()
            .find(|(_, item)| item.name == name)
            .map(|(&id, _)| id)
    }

    fn is_tank_stat(&self, id: u32) -> bool {
        self.has_tag(id, "Health") || self.has_tag(id, "Armor") || self.has_tag(id, "SpellBlock")
    }

    /// Score nudge that keeps suggestions on a manually forced Tank lane.
    fn lane_bias(&self, lane: BuildLane, id: u32) -> f64 {
        if lane != BuildLane::Tank {
            return 0.0;
        }
        if self.is_tank_stat(id) {
            1.5
        } else if self.is_pure_ad(id) || self.is_pure_ap(id) {
            -4.0
        } else {
            -1.0
        }
    }

    fn enemy_item_names<'a>(&'a self, enemy: &'a Enemy) -> impl Iterator<Item = &'a str> {
        enemy
            .items
            .iter()
            .filter_map(|&raw| self.name(item_key(raw)))
    }

    /// Summary for Champ Select: Mayhem baseline win rate (%), games, and primary damage profile.
    pub fn champion_overview(&self, champion: &str) -> Option<(f64, u32, &'static str)> {
        let champ = self.champions.get(champion)?;
        let tag = match self.champion_threat(champion) {
            Threat::Magic => "AP",
            Threat::Physical => "AD",
            Threat::Tank => "Tank",
            Threat::Support => "Supp",
        };
        Some(((champ.win * 100.0).clamp(0.0, 100.0), champ.games, tag))
    }

    /// True when the champion's primary damage profile in Mayhem is AP / Magic.
    #[cfg(test)]
    pub fn is_ap(&self, champion: &str) -> bool {
        self.champion_threat(champion) == Threat::Magic
    }

    fn name(&self, id: u32) -> Option<&str> {
        self.items.get(&id).map(|item| item.name.as_str())
    }

    fn has_tag(&self, id: u32, tag: &str) -> bool {
        self.items
            .get(&id)
            .is_some_and(|item| item.tags.iter().any(|t| t == tag))
    }

    fn is_boots(&self, id: u32) -> bool {
        self.has_tag(id, "Boots")
    }

    /// Pure AP / enchanter item: SpellDamage without Attack Damage.
    /// Includes Rite of Ruin, Banshee's Veil, Zhonya's, Dusk and Dawn, mage/enchanter items.
    fn is_pure_ap(&self, id: u32) -> bool {
        self.has_tag(id, "SpellDamage") && !self.has_tag(id, "Damage")
    }

    /// Pure AD item: Attack Damage without SpellDamage.
    fn is_pure_ad(&self, id: u32) -> bool {
        self.has_tag(id, "Damage") && !self.has_tag(id, "SpellDamage")
    }

    /// Enchanter support item (Moonstone, Ardent, Staff, Dawncore, Redemption, etc.).
    fn is_enchanter(&self, id: u32) -> bool {
        self.has_tag(id, "ManaRegen")
            && !self.has_tag(id, "Damage")
            && !self.has_tag(id, "MagicPenetration")
            && !self.has_tag(id, "Mana")
    }

    fn is_pure_tank(&self, id: u32) -> bool {
        (self.has_tag(id, "Health") || self.has_tag(id, "Armor") || self.has_tag(id, "SpellBlock"))
            && !self.has_tag(id, "Damage")
            && !self.has_tag(id, "SpellDamage")
            && !self.has_tag(id, "AttackSpeed")
            && !self.has_tag(id, "CriticalStrike")
    }

    fn is_pure_armor(&self, id: u32) -> bool {
        self.has_tag(id, "Armor") && !self.has_tag(id, "SpellBlock")
    }

    fn is_pure_mr(&self, id: u32) -> bool {
        self.has_tag(id, "SpellBlock") && !self.has_tag(id, "Armor")
    }

    fn is_early_only(&self, id: u32) -> bool {
        self.name(id).is_some_and(|name| EARLY_ONLY.contains(&name))
    }

    fn is_late_pen(&self, id: u32) -> bool {
        self.name(id).is_some_and(|name| LATE_PEN.contains(&name))
    }

    fn lane_allows(&self, lane: BuildLane, id: u32) -> bool {
        match lane {
            BuildLane::Ad => !self.is_pure_ap(id),
            BuildLane::Ap => !self.is_pure_ad(id),
            BuildLane::Tank => {
                self.is_tank_stat(id) || (!self.is_pure_ad(id) && !self.is_pure_ap(id))
            }
            BuildLane::Open => true,
        }
    }

    fn conflicts(&self, a: u32, b: u32) -> bool {
        let (Some(a), Some(b)) = (self.name(a), self.name(b)) else {
            return false;
        };
        a == b
            || GROUPS
                .iter()
                .any(|group| group.contains(&a) && group.contains(&b))
    }

    fn route_has_conflict(&self, items: &[u32]) -> bool {
        items
            .iter()
            .enumerate()
            .any(|(i, &a)| items[i + 1..].iter().any(|&b| self.conflicts(a, b)))
    }

    /// Derive a champion's default damage threat from actual item holdings (far more accurate than
    /// Data Dragon's static `info.magic`, which misclassifies Seraphine, Gwen, Vex, TF, Bel'Veth, Qiyana).
    fn champion_threat(&self, champion: &str) -> Threat {
        let Some(entry) = self.champions.get(champion) else {
            return Threat::Physical;
        };
        let mut ap_carry = 0u64;
        let mut enchanter = 0u64;
        let mut ad = 0u64;
        let mut tank = 0u64;
        for &(id, games, _) in &entry.items {
            let g = u64::from(games);
            if self.is_enchanter(id) {
                enchanter += g;
            } else if self.is_pure_ap(id) {
                ap_carry += g;
            } else if self.is_pure_ad(id) {
                ad += g;
            } else if self.is_pure_tank(id) {
                tank += g;
            }
        }
        let total = ap_carry + enchanter + ad + tank;
        if total == 0 {
            return Threat::Physical;
        }
        if enchanter * 10 >= total * 5 && enchanter > ap_carry {
            Threat::Support
        } else if tank * 10 >= total * 6 && tank > ap_carry && tank > ad {
            Threat::Tank
        } else if ap_carry > ad {
            Threat::Magic
        } else {
            Threat::Physical
        }
    }

    /// Determine an enemy's actual threat from their live items first, falling back to their champion profile.
    fn enemy_threat(&self, enemy: &Enemy) -> Threat {
        let mut ap_carry = 0usize;
        let mut enchanter = 0usize;
        let mut ad = 0usize;
        let mut tank = 0usize;
        for &raw in &enemy.items {
            let id = item_key(raw);
            if !self.items.contains_key(&id) || self.is_boots(id) {
                continue;
            }
            if self.is_enchanter(id) {
                enchanter += 1;
            } else if self.is_pure_ap(id) {
                ap_carry += 1;
            } else if self.is_pure_ad(id) {
                ad += 1;
            } else if self.is_pure_tank(id) {
                tank += 1;
            }
        }
        if ap_carry > ad {
            Threat::Magic
        } else if ad > ap_carry {
            Threat::Physical
        } else if enchanter > 0 && ap_carry == 0 && ad == 0 {
            Threat::Support
        } else if tank > 0 && ap_carry == 0 && ad == 0 {
            Threat::Tank
        } else {
            self.champion_threat(&enemy.champion)
        }
    }

    /// Infer the champion's default build lane (AD, AP, or Open for true dual-build champions)
    /// when the player hasn't bought a damage item yet.
    fn default_lane(&self, entry: &Champion) -> BuildLane {
        let mut ad_games = 0u64;
        let mut ap_games = 0u64;
        let mut ad_items = 0usize;
        let mut ap_items = 0usize;
        for &(id, games, _) in &entry.items {
            if self.is_pure_ad(id) {
                ad_games += u64::from(games);
                ad_items += 1;
            } else if self.is_pure_ap(id) {
                ap_games += u64::from(games);
                ap_items += 1;
            }
        }
        // Check whether a valid published route exists in each pure lane and its best win rate.
        let best_route_wr = |lane: BuildLane| -> Option<f64> {
            entry
                .routes
                .iter()
                .filter(|r| {
                    !self.route_has_conflict(&r.items)
                        && r.items.iter().all(|&id| self.lane_allows(lane, id))
                })
                .map(|r| r.win)
                .max_by(|a, b| a.total_cmp(b))
        };
        let ad_route_wr = best_route_wr(BuildLane::Ad);
        let ap_route_wr = best_route_wr(BuildLane::Ap);

        if ad_games > 0 && (ap_items <= 2 || ad_games >= ap_games.saturating_mul(2)) {
            // Don't lock out a legitimate AP build if it has a deep AP pool and clearly higher WR.
            if ap_items >= 5
                && let (Some(ap_wr), Some(ad_wr)) = (ap_route_wr, ad_route_wr)
                && ap_wr >= ad_wr + 0.02
            {
                return BuildLane::Open;
            }
            BuildLane::Ad
        } else if ap_games > 0 && (ad_items <= 2 || ap_games >= ad_games.saturating_mul(2)) {
            // Don't lock out a legitimate AD build (e.g. ADC Ashe at 48.2% vs AP Ashe at 42.3%).
            if ad_items >= 5
                && let (Some(ad_wr), Some(ap_wr)) = (ad_route_wr, ap_route_wr)
                && ad_wr >= ap_wr + 0.02
            {
                return BuildLane::Open;
            }
            BuildLane::Ap
        } else {
            BuildLane::Open
        }
    }

    /// True if this champion's AD/on-hit playstyle relies on Attack Speed (Yasuo, Yone, ADCs, etc.).
    fn champion_needs_as(&self, champion: &str, entry: &Champion) -> bool {
        if matches!(champion, "yasuo" | "yone") {
            return true;
        }
        if entry
            .boots
            .first()
            .is_some_and(|&(id, ..)| id == BERSERKERS_GREAVES)
        {
            return true;
        }
        let as_in_top5 = entry
            .items
            .iter()
            .filter(|&&(id, ..)| !self.is_pure_ap(id))
            .take(5)
            .filter(|&&(id, ..)| self.has_tag(id, "AttackSpeed"))
            .count();
        as_in_top5 >= 2
    }

    fn crit_cap(champion: &str) -> usize {
        if matches!(champion, "yasuo" | "yone") {
            2
        } else {
            4
        }
    }

    /// Items Weapon of Destiny players on this champion did best with as their first legendary.
    pub fn weapon(&self, champion: &str) -> Vec<&str> {
        let Some(entry) = self.champions.get(champion) else {
            return Vec::new();
        };
        let lane = self.default_lane(entry);
        let from_weapon: Vec<&str> = entry
            .weapon
            .iter()
            .copied()
            .filter(|&id| self.lane_allows(lane, id))
            .filter_map(|id| self.name(id))
            .collect();
        if !from_weapon.is_empty() {
            return from_weapon;
        }
        if let Some(plan) = self.plan(champion, &Loadout::default())
            && let Some(next) = plan.next
        {
            return vec![next.name];
        }
        Vec::new()
    }

    /// Synthesize a clean, non-conflicting 3-item core for a champion + lane when none of the
    /// published AramHex routes match that lane (e.g. AD Yasuo/Yone without Rite of Ruin, AD Warwick,
    /// AD Miss Fortune, AD Shaco).
    fn synthesize_core(
        &self,
        champion: &str,
        entry: &Champion,
        lane: BuildLane,
        boots: &[u32],
    ) -> Vec<u32> {
        let needs_as = !matches!(lane, BuildLane::Ap | BuildLane::Tank)
            && self.champion_needs_as(champion, entry);
        let crit_cap = Self::crit_cap(champion);
        let is_tank_champ =
            lane == BuildLane::Tank || self.champion_threat(champion) == Threat::Tank;
        let min_games = (entry.games / 20).max(500);
        let pool: Vec<(u32, u32, f64)> = {
            let strict: Vec<_> = entry
                .items
                .iter()
                .copied()
                .filter(|&(id, games, _)| {
                    !boots.contains(&id)
                        && !self.is_boots(id)
                        && self.lane_allows(lane, id)
                        && games >= min_games
                })
                .collect();
            if strict.len() >= 3 {
                strict
            } else {
                entry
                    .items
                    .iter()
                    .copied()
                    .filter(|&(id, ..)| {
                        !boots.contains(&id) && !self.is_boots(id) && self.lane_allows(lane, id)
                    })
                    .collect()
            }
        };

        let mut picked: Vec<u32> = Vec::with_capacity(3);
        for slot in 0..3 {
            let owned_crit = picked
                .iter()
                .filter(|&&id| self.has_tag(id, "CriticalStrike"))
                .count();
            let has_as = picked.iter().any(|&id| self.has_tag(id, "AttackSpeed"));
            let best = pool
                .iter()
                .filter(|&&(id, ..)| {
                    !picked.contains(&id) && !picked.iter().any(|&p| self.conflicts(id, p))
                })
                .max_by(|&&(a_id, a_g, a_w), &&(b_id, b_g, b_w)| {
                    let score = |id: u32, games: u32, win: f64| -> f64 {
                        let edge = Self::smoothed_edge(entry, games, win);
                        let share =
                            (f64::from(games) / f64::from(entry.games.max(1))).clamp(0.01, 1.0);
                        let pop = (share / 0.05).ln().clamp(-1.0, 2.5);
                        let mut s = edge + pop * 1.15 + self.lane_bias(lane, id);
                        if slot == 0 {
                            if self.is_late_pen(id) {
                                s -= 4.0;
                            }
                            if !is_tank_champ && self.is_pure_tank(id) {
                                s -= 4.0;
                            }
                            if needs_as && self.has_tag(id, "AttackSpeed") {
                                s += 2.0;
                            }
                        } else {
                            if !is_tank_champ && self.is_pure_tank(id) {
                                s -= if slot == 1 { 4.0 } else { 3.0 };
                            }
                            if slot >= 2 && self.is_early_only(id) {
                                s -= 4.0;
                            }
                            if needs_as && !has_as && self.has_tag(id, "AttackSpeed") {
                                s += 2.5;
                            }
                            if self.has_tag(id, "CriticalStrike") {
                                if owned_crit >= crit_cap {
                                    s -= 4.5;
                                } else if owned_crit >= 1 {
                                    s += if crit_cap == 2 { 5.0 } else { 3.0 };
                                    if self.name(id) == Some("Infinity Edge") {
                                        s += 2.5;
                                    }
                                }
                            }
                            // Favor a bruiser damage-defense 3rd item on melee carries once damage is online.
                            if slot == 2
                                && matches!(champion, "yasuo" | "yone")
                                && self.has_tag(id, "Damage")
                                && (self.has_tag(id, "Armor")
                                    || self.has_tag(id, "SpellBlock")
                                    || self.has_tag(id, "Health")
                                    || self.has_tag(id, "LifeSteal"))
                            {
                                s += 1.5;
                            }
                        }
                        s
                    };
                    score(a_id, a_g, a_w).total_cmp(&score(b_id, b_g, b_w))
                });
            if let Some(&(id, ..)) = best {
                picked.push(id);
            }
        }
        picked
    }

    fn smoothed_edge(entry: &Champion, games: u32, win: f64) -> f64 {
        let smoothed = (win * f64::from(games) + entry.win * 1000.0) / (f64::from(games) + 1000.0);
        (smoothed - entry.win) * 100.0
    }

    pub fn plan(&self, champion: &str, loadout: &Loadout) -> Option<Plan<'_>> {
        self.plan_with_lane(champion, loadout, LaneOverride::Auto)
    }

    /// Enemy-team counters worth surfacing: heavy healing, shielding, or tank stacking.
    fn counters(&self, loadout: &Loadout) -> Counters {
        let mut healers = 0usize;
        let mut shielders = 0usize;
        let mut tanks = 0usize;
        for enemy in &loadout.enemies {
            let champion = enemy.champion.as_str();
            let items: Vec<&str> = self.enemy_item_names(enemy).collect();
            let holds = |list: &[&str]| items.iter().any(|name| list.contains(name));
            if HEAVY_HEALERS.contains(&champion) || holds(SUSTAIN_ITEMS) {
                healers += 1;
            }
            if HEAVY_SHIELDERS.contains(&champion) || holds(SHIELD_ITEMS) {
                shielders += 1;
            }
            let tank_items = items
                .iter()
                .filter(|name| TANK_ITEMS.contains(name))
                .count();
            if self.enemy_threat(enemy) == Threat::Tank || tank_items >= 2 {
                tanks += 1;
            }
        }
        Counters {
            anti_heal: healers >= 2,
            anti_shield: shielders >= 2,
            tank_shred: tanks >= 2,
        }
    }

    /// Plan the next purchases, optionally forcing the AD, AP, or Tank build lane.
    pub fn plan_with_lane(
        &self,
        champion: &str,
        loadout: &Loadout,
        override_lane: LaneOverride,
    ) -> Option<Plan<'_>> {
        self.plan_with_augments(champion, loadout, override_lane, &[])
    }

    /// True when the player holds a finished AP item yet has ~0 AP — strong signal for `escAPADe`.
    pub fn infers_escapade(&self, loadout: &Loadout) -> bool {
        loadout.attack_damage > 0.0
            && loadout.ability_power < 1.0
            && loadout
                .items
                .iter()
                .any(|&raw| self.has_tag(item_key(raw), "SpellDamage"))
    }

    /// Builds a live Stat Anvil scoring profile for `champion` (using real build lane, crit cap,
    /// attack-speed need, picked build-warping augments, and enemy team threats).
    pub fn anvil_profile(
        &self,
        champion: Option<&str>,
        loadout: &Loadout,
        override_lane: LaneOverride,
        picked_augments: &[String],
    ) -> crate::anvils::AnvilProfile {
        use crate::anvils::{AnvilLane, AnvilProfile};

        let mut enemy_ap = 0usize;
        let mut enemy_ad = 0usize;
        let mut enemy_tanks = 0usize;
        for enemy in &loadout.enemies {
            match self.enemy_threat(enemy) {
                Threat::Magic => enemy_ap += 1,
                Threat::Physical => enemy_ad += 1,
                Threat::Tank => enemy_tanks += 1,
                Threat::Support => {}
            }
        }
        let has_aug = |id: &str| {
            picked_augments
                .iter()
                .any(|a| a == id || a.strip_prefix("quest_") == Some(id))
        };
        let ap_to_ad = has_aug("escapade") || self.infers_escapade(loadout);
        let ad_to_ap = has_aug("adapt");
        let spell_crit = has_aug("jeweled_gauntlet");
        let dual_wield = has_aug("dual_wield");
        let mut hp_stacker = has_aug("tank_engine") || has_aug("steel_your_heart");

        let owned: Vec<u32> = loadout
            .items
            .iter()
            .map(|&id| item_key(id))
            .filter(|id| self.items.contains_key(id))
            .collect();
        let legendaries: Vec<u32> = owned
            .iter()
            .copied()
            .filter(|&id| !self.is_boots(id))
            .collect();
        if legendaries
            .iter()
            .any(|&id| self.name(id) == Some("Heartsteel"))
        {
            hp_stacker = true;
        }
        let owned_ad = legendaries
            .iter()
            .filter(|&&id| self.is_pure_ad(id))
            .count();
        let owned_ap = legendaries
            .iter()
            .filter(|&&id| self.is_pure_ap(id))
            .count();
        let owned_tank = legendaries
            .iter()
            .filter(|&&id| self.is_pure_tank(id))
            .count();
        let owned_crit = legendaries
            .iter()
            .filter(|&&id| self.has_tag(id, "CriticalStrike"))
            .count();

        let entry = champion.and_then(|c| self.champions.get(c));
        let champ_threat = champion.map(|c| self.champion_threat(c));
        let lane = match override_lane {
            LaneOverride::Ad => AnvilLane::Ad,
            LaneOverride::Ap => AnvilLane::Ap,
            LaneOverride::Tank => AnvilLane::Tank,
            LaneOverride::Auto => {
                if owned_ad > 0 && owned_ap == 0 {
                    AnvilLane::Ad
                } else if owned_ap > 0 && owned_ad == 0 {
                    AnvilLane::Ap
                } else if owned_tank >= 2 && owned_ad == 0 && owned_ap == 0 {
                    AnvilLane::Tank
                } else if owned_ad > 0 && owned_ap > 0 {
                    AnvilLane::Hybrid
                } else if let Some(entry) = entry {
                    if champ_threat == Some(Threat::Tank) {
                        AnvilLane::Tank
                    } else {
                        match self.default_lane(entry) {
                            BuildLane::Ad => AnvilLane::Ad,
                            BuildLane::Ap => AnvilLane::Ap,
                            BuildLane::Tank => AnvilLane::Tank,
                            BuildLane::Open => {
                                // Use the highest-WR valid route's damage leaning if Open.
                                let best_route = entry
                                    .routes
                                    .iter()
                                    .filter(|r| !self.route_has_conflict(&r.items))
                                    .max_by(|a, b| a.win.total_cmp(&b.win));
                                if let Some(route) = best_route {
                                    let rad = route
                                        .items
                                        .iter()
                                        .filter(|&&id| self.is_pure_ad(id))
                                        .count();
                                    let rap = route
                                        .items
                                        .iter()
                                        .filter(|&&id| self.is_pure_ap(id))
                                        .count();
                                    if rad >= 2 && rap == 0 {
                                        AnvilLane::Ad
                                    } else if rap >= 2 && rad == 0 {
                                        AnvilLane::Ap
                                    } else {
                                        AnvilLane::Hybrid
                                    }
                                } else {
                                    AnvilLane::Hybrid
                                }
                            }
                        }
                    }
                } else {
                    AnvilLane::Hybrid
                }
            }
        };

        let crit_cap = champion.map_or(4, Self::crit_cap);
        let crit_capped = owned_crit >= crit_cap;
        let wants_crit = lane == AnvilLane::Ad
            && (owned_crit > 0
                || entry.is_some_and(|e| {
                    e.items
                        .iter()
                        .take(5)
                        .filter(|&&(id, ..)| self.has_tag(id, "CriticalStrike"))
                        .count()
                        >= 2
                }));
        let wants_as = lane == AnvilLane::Ad
            && champion
                .zip(entry)
                .is_some_and(|(c, e)| self.champion_needs_as(c, e));
        let wants_lethality = lane == AnvilLane::Ad
            && !wants_as
            && (legendaries
                .iter()
                .any(|&id| self.has_tag(id, "ArmorPenetration"))
                || entry.is_some_and(|e| {
                    e.items
                        .iter()
                        .take(5)
                        .filter(|&&(id, ..)| self.has_tag(id, "ArmorPenetration"))
                        .count()
                        >= 2
                }));
        let is_enchanter = champ_threat == Some(Threat::Support)
            || legendaries.iter().any(|&id| self.is_enchanter(id));

        AnvilProfile {
            lane,
            wants_crit,
            crit_capped,
            wants_as,
            wants_lethality,
            is_enchanter,
            ap_to_ad,
            ad_to_ap,
            hp_stacker,
            spell_crit,
            dual_wield,
            enemy_ap,
            enemy_ad,
            enemy_tanks,
            early_game: loadout.game_time > 0.0
                && loadout.game_time < 360.0
                && legendaries.len() <= 2,
            full_build: legendaries.len() >= 5,
        }
    }

    /// Plan the next purchases, adapting to forced lane and any picked build-warping augments.
    pub fn plan_with_augments(
        &self,
        champion: &str,
        loadout: &Loadout,
        override_lane: LaneOverride,
        picked_augments: &[String],
    ) -> Option<Plan<'_>> {
        let entry = self.champions.get(champion)?;
        let owned: Vec<u32> = loadout
            .items
            .iter()
            .map(|&id| item_key(id))
            .filter(|id| self.items.contains_key(id))
            .collect();
        let boots_pool: Vec<u32> = entry.boots.iter().map(|&(id, ..)| id).collect();
        let has_boots = owned
            .iter()
            .any(|&id| self.is_boots(id) || boots_pool.contains(&id));
        let legendaries: Vec<u32> = owned
            .iter()
            .copied()
            .filter(|&id| !self.is_boots(id) && !boots_pool.contains(&id))
            .collect();
        let has = |id: u32| owned.contains(&id);
        let blocked = |id: u32| owned.iter().any(|&held| self.conflicts(id, held));

        // 1. Determine the player's committed damage lane (AD vs AP vs Open).
        let owned_ad = legendaries
            .iter()
            .filter(|&&id| self.is_pure_ad(id))
            .count();
        let owned_ap = legendaries
            .iter()
            .filter(|&&id| self.is_pure_ap(id))
            .count();
        let pool_ad = entry
            .items
            .iter()
            .filter(|&&(id, ..)| self.is_pure_ad(id))
            .count();
        let pool_ap = entry
            .items
            .iter()
            .filter(|&&(id, ..)| self.is_pure_ap(id))
            .count();
        let lane = if override_lane != LaneOverride::Auto {
            match override_lane {
                LaneOverride::Ad => BuildLane::Ad,
                LaneOverride::Ap => BuildLane::Ap,
                _ => BuildLane::Tank,
            }
        } else if owned_ad > 0 && owned_ap == 0 {
            if pool_ad >= 3 {
                BuildLane::Ad
            } else {
                BuildLane::Open
            }
        } else if owned_ap > 0 && owned_ad == 0 {
            if pool_ap >= 3 {
                BuildLane::Ap
            } else {
                BuildLane::Open
            }
        } else if owned_ad > 0 && owned_ap > 0 {
            BuildLane::Open
        } else {
            self.default_lane(entry)
        };

        // 2. Analyze live enemy team damage composition (enemy items first, then champion profile).
        let mut enemy_magic = 0usize;
        let mut enemy_physical = 0usize;
        for enemy in &loadout.enemies {
            match self.enemy_threat(enemy) {
                Threat::Magic => enemy_magic += 1,
                Threat::Physical => enemy_physical += 1,
                Threat::Tank | Threat::Support => {}
            }
        }
        let threat = if enemy_magic >= 3 && enemy_magic >= enemy_physical {
            Some((enemy_magic, true))
        } else if enemy_physical >= 3 && enemy_physical > enemy_magic {
            Some((enemy_physical, false))
        } else {
            None
        };

        // 3. Evaluate crit cap, attack-speed needs, and defensive slots already held.
        let crit_cap = Self::crit_cap(champion);
        let owned_crit = legendaries
            .iter()
            .filter(|&&id| self.has_tag(id, "CriticalStrike"))
            .count();
        let crit_capped = owned_crit >= crit_cap;
        let needs_as = !matches!(lane, BuildLane::Ap | BuildLane::Tank)
            && self.champion_needs_as(champion, entry);
        let has_as = owned.contains(&BERSERKERS_GREAVES)
            || legendaries
                .iter()
                .any(|&id| self.has_tag(id, "AttackSpeed"));
        let missing_as = needs_as && !has_as;
        let owned_mr = legendaries
            .iter()
            .filter(|&&id| self.has_tag(id, "SpellBlock"))
            .count();
        let owned_armor = legendaries
            .iter()
            .filter(|&&id| self.has_tag(id, "Armor"))
            .count();
        let has_shield_heal = legendaries.iter().any(|&id| {
            self.name(id)
                .is_some_and(|name| SHIELD_HEAL_ITEMS.contains(&name))
        });
        let full_build = legendaries.len() + usize::from(has_boots) >= 6;

        // Situational ARAM callouts: chase an answer only while the player lacks one.
        let counters = self.counters(loadout);
        let ap_damage = match lane {
            BuildLane::Ap => true,
            BuildLane::Open => self.champion_threat(champion) == Threat::Magic,
            BuildLane::Ad | BuildLane::Tank => false,
        };
        let (grievous_picks, grievous_fallback, shred_picks): (&[&str], &str, &[&str]) = match lane
        {
            BuildLane::Tank => (&["Thornmail", "Chempunk Chainsword"], "Thornmail", &[]),
            _ if ap_damage => (&["Morellonomicon"], "Morellonomicon", AP_TANK_SHRED),
            _ => (
                &["Mortal Reminder", "Chempunk Chainsword"],
                "Mortal Reminder",
                AD_TANK_SHRED,
            ),
        };
        let owns_any = |names: &[&str]| {
            legendaries
                .iter()
                .any(|&id| self.name(id).is_some_and(|name| names.contains(&name)))
        };
        let want_grievous = counters.anti_heal && !owns_any(GRIEVOUS_ITEMS);
        let want_fang =
            counters.anti_shield && lane == BuildLane::Ad && !owns_any(&[SERPENTS_FANG]);
        let want_shred = counters.tank_shred && !shred_picks.is_empty() && !owns_any(shred_picks);

        // 4. Select a valid, lane-matching published route — or synthesize a lane core if needed.
        let published_route = entry
            .routes
            .iter()
            .filter(|route| {
                !self.route_has_conflict(&route.items)
                    && route.items.iter().all(|&id| self.lane_allows(lane, id))
            })
            .max_by(|a, b| {
                let a_matched = a.items.iter().filter(|&&id| has(id)).count();
                let b_matched = b.items.iter().filter(|&&id| has(id)).count();
                a_matched.cmp(&b_matched).then_with(|| {
                    let a_wr = Self::smoothed_edge(entry, a.games, a.win);
                    let b_wr = Self::smoothed_edge(entry, b.games, b.win);
                    a_wr.total_cmp(&b_wr)
                })
            });

        let (route_ids, route_win, route_games) = if let Some(route) = published_route {
            (route.items.clone(), Some(route.win), Some(route.games))
        } else {
            (
                self.synthesize_core(champion, entry, lane, &boots_pool),
                None,
                None,
            )
        };
        let matched = route_ids.iter().filter(|&&id| has(id)).count();
        let on_route = !full_build
            && !route_ids.is_empty()
            && (legendaries.is_empty()
                || (legendaries.len() <= 2 && matched + 1 >= legendaries.len())
                || (legendaries.len() >= 3 && matched >= 2));

        // 5. Score every legal candidate legendary with League-expert domain logic.
        let score_item = |id: u32, games: u32, win: f64| -> (f64, f64) {
            let edge = Self::smoothed_edge(entry, games, win);
            let share = (f64::from(games) / f64::from(entry.games.max(1))).clamp(0.01, 1.0);
            let pop = (share / 0.05).ln().clamp(-1.0, 2.2);
            let mut score = edge + pop;

            // Crit cap awareness: finish crit when building crit, penalize overcapping 100% crit.
            if self.has_tag(id, "CriticalStrike") {
                if crit_capped {
                    score -= if crit_cap == 2 { 3.5 } else { 4.5 };
                } else if owned_crit >= 1 {
                    score += 2.0;
                    if self.name(id) == Some("Infinity Edge") {
                        score += 2.0;
                    }
                }
            }

            // Attack-speed requirement: critical for Yasuo/Yone/ADCs who built 0 AS so far.
            if missing_as && self.has_tag(id, "AttackSpeed") {
                score += if legendaries.len() >= 3 {
                    4.0
                } else if legendaries.len() >= 1 {
                    2.5
                } else {
                    1.5
                };
            }

            // Never suggest starting early-stacking / rush-only items at 2+ finished items.
            if legendaries.len() >= 2 && self.is_early_only(id) {
                score -= 4.5;
            }
            // Avoid suggesting pure %Pen as a 1st-item rush.
            if legendaries.is_empty() && self.is_late_pen(id) {
                score -= 3.5;
            }

            // Secondary stat-family lean toward what the player is already building.
            if !legendaries.is_empty() {
                let matches = STYLES
                    .iter()
                    .filter(|&&style| {
                        let holders = legendaries
                            .iter()
                            .filter(|&&held| self.has_tag(held, style))
                            .count();
                        self.has_tag(id, style) && holders * 2 >= legendaries.len()
                    })
                    .count();
                score += match matches {
                    0 if legendaries.len() >= 2 => -1.0,
                    n => (n.min(2) as f64) * 0.75,
                };
            }

            // Shield/Heal amplification synergy (Spirit Visage with Maw/BT/BotRK/Shieldbow/etc.).
            if self.name(id) == Some("Spirit Visage") && has_shield_heal {
                score += 1.5;
            }

            // Enemy damage-mix adaptation directly inside Next & Options.
            if let Some((count, magic)) = threat {
                if magic {
                    if self.has_tag(id, "SpellBlock") {
                        let bonus = if count >= 4 { 3.0 } else { 2.0 };
                        score += if owned_mr >= 2 { 1.0 } else { bonus };
                    } else if self.is_pure_armor(id) {
                        score -= if enemy_physical == 0 { 3.5 } else { 1.5 };
                    }
                } else if self.has_tag(id, "Armor") {
                    let bonus = if count >= 4 { 3.0 } else { 2.0 };
                    score += if owned_armor >= 2 { 1.0 } else { bonus };
                } else if self.is_pure_mr(id) {
                    score -= if enemy_magic == 0 { 3.5 } else { 1.5 };
                }
            }

            // Forced Tank lane: favor health/resist items, shun glass-cannon ones.
            score += self.lane_bias(lane, id);

            // Counter the enemy team's healing, shields, and tanks.
            if let Some(name) = self.name(id) {
                if want_grievous && grievous_picks.contains(&name) {
                    score += if name == "Mortal Reminder" { 4.0 } else { 3.0 };
                }
                if want_grievous && name == "Lord Dominik's Regards" {
                    score -= 1.0;
                }
                if want_fang && name == SERPENTS_FANG {
                    score += 2.5;
                }
                if want_shred && shred_picks.contains(&name) {
                    score += 2.0;
                }
            }

            (edge, score)
        };

        let has_escapade =
            picked_augments.iter().any(|id| id == "escapade") || self.infers_escapade(loadout);
        let has_adapt = picked_augments.iter().any(|id| id == "adapt");
        let augment_tip = picked_augments
            .iter()
            .rev()
            .map(String::as_str)
            .chain(has_escapade.then_some("escapade"))
            .find_map(|id| {
                let (label, items) = crate::tiers::Dataset::augment_hint_by_id(id)?;
                let remaining: Vec<&str> = items
                    .iter()
                    .copied()
                    .filter(|&name| self.id_of(name).is_none_or(|item_id| !has(item_id)))
                    .collect();
                if remaining.is_empty() {
                    return None;
                }
                let heading = match id.strip_prefix("quest_").unwrap_or(id) {
                    "escapade" => "escAPADe (AP→AD)",
                    "adapt" => "ADAPt (AD→AP)",
                    "jeweled_gauntlet" => "Jeweled (Crit)",
                    "draw_your_sword" => "Draw Sword",
                    "tank_engine" => "Tank Engine",
                    "dual_wield" => "Dual Wield",
                    "apex_inventor" => "Apex Inventor",
                    "steel_your_heart" => "Quest: Heartsteel",
                    "wooglets_witchcap" => "Quest: Wooglet's",
                    "urfs_champion" => "Quest: Urf's",
                    _ => label,
                };
                Some(Situational {
                    label: heading,
                    items: remaining,
                })
            });

        // Allow escAPADe AD builds to keep Zhonya's/Banshee's/Gunblade/Rite of Ruin, and ADAPt
        // AP builds to keep Death's Dance/Maw/Gunblade when they appear in the champion's pool.
        let augment_allows = |id: u32| -> bool {
            let Some(name) = self.name(id) else {
                return false;
            };
            (has_escapade
                && matches!(
                    name,
                    "Hextech Gunblade" | "Zhonya's Hourglass" | "Banshee's Veil" | "Rite of Ruin"
                ))
                || (has_adapt
                    && matches!(
                        name,
                        "Hextech Gunblade" | "Death's Dance" | "Maw of Malmortius"
                    ))
        };

        let mut ranked: Vec<(u32, f64, f64)> = entry
            .items
            .iter()
            .filter(|&&(id, ..)| {
                !boots_pool.contains(&id)
                    && !self.is_boots(id)
                    && !has(id)
                    && !blocked(id)
                    && (self.lane_allows(lane, id) || augment_allows(id))
            })
            .map(|&(id, games, win)| {
                let (edge, score) = score_item(id, games, win);
                (id, edge, score)
            })
            .collect();
        ranked.sort_by(|a, b| b.2.total_cmp(&a.2));

        // 6. Pick `next` (skipped at full build; on-route skips items that violate crit cap,
        //    late stacking, or pure-armor-vs-0-AD rules).
        let route_next = if on_route {
            route_ids.iter().copied().find(|&id| {
                !has(id)
                    && !blocked(id)
                    && self.lane_allows(lane, id)
                    && !(crit_capped && self.has_tag(id, "CriticalStrike"))
                    && !(legendaries.len() >= 2 && self.is_early_only(id))
                    && !(enemy_physical == 0 && enemy_magic >= 3 && self.is_pure_armor(id))
            })
        } else {
            None
        };
        let next_id = if full_build {
            None
        } else {
            route_next.or_else(|| ranked.first().map(|&(id, ..)| id))
        };
        let next = next_id.and_then(|id| {
            let edge = entry
                .items
                .iter()
                .find(|&&(item, ..)| item == id)
                .map_or(0.0, |&(_, games, win)| {
                    Self::smoothed_edge(entry, games, win)
                });
            Some(Pick {
                name: self.name(id)?,
                edge,
            })
        });

        let hide_route_in_options = on_route;
        let options: Vec<&str> = ranked
            .iter()
            .filter(|&&(id, ..)| {
                Some(id) != next_id
                    && (!hide_route_in_options || !route_ids.contains(&id))
                    && next_id.is_none_or(|next| !self.conflicts(id, next))
            })
            .filter_map(|&(id, ..)| self.name(id))
            .take(3)
            .collect();

        // 7. Defensive suggestions filtered by build lane and ranked with build synergy + popularity.
        let defense = threat.map(|(count, magic)| {
            let stat = if magic { "SpellBlock" } else { "Armor" };
            let mut picks: Vec<(u32, f64)> = entry
                .items
                .iter()
                .filter(|&&(id, ..)| {
                    !has(id) && !blocked(id) && self.lane_allows(lane, id) && self.has_tag(id, stat)
                })
                .map(|&(id, games, win)| {
                    let (_, score) = score_item(id, games, win);
                    (id, score)
                })
                .collect();
            picks.sort_by(|a, b| b.1.total_cmp(&a.1));
            Defense {
                threat: count,
                magic,
                items: picks
                    .iter()
                    .filter_map(|&(id, _)| self.name(id))
                    .take(2)
                    .collect(),
            }
        });

        // 8. Boots suggestion until any boots are bought.
        let boots = if has_boots {
            None
        } else {
            let wanted = threat.map(|(_, magic)| {
                if magic {
                    "Mercury's Treads"
                } else {
                    "Plated Steelcaps"
                }
            });
            let picked = entry
                .boots
                .iter()
                .filter(|&&(_, games, _)| u64::from(games) * 20 >= u64::from(entry.boot_games))
                .find(|&&(id, ..)| self.name(id) == wanted)
                .or_else(|| {
                    entry.boots.iter().max_by(|a, b| {
                        let score = |&(_, games, win): &(u32, u32, f64)| {
                            Self::smoothed_edge(entry, games, win)
                        };
                        score(a).total_cmp(&score(b))
                    })
                });
            picked.and_then(|&(id, ..)| self.name(id))
        };

        // 8b. One compact callout: Vs Healing > Vs Shields (AD only) > Vs Tanks.
        let surface = |names: &[&str], max: usize| -> Vec<&str> {
            ranked
                .iter()
                .filter_map(|&(id, ..)| self.name(id))
                .filter(|name| names.contains(name))
                .take(max)
                .collect()
        };
        let standard = |name: &str| -> Vec<&str> {
            self.id_of(name)
                .filter(|&id| !has(id) && !blocked(id) && self.lane_allows(lane, id))
                .and_then(|id| self.name(id))
                .into_iter()
                .collect()
        };
        let situational = [
            ("Vs Healing", want_grievous),
            ("Vs Shields", want_fang),
            ("Vs Tanks", want_shred),
        ]
        .into_iter()
        .filter(|&(_, wanted)| wanted)
        .find_map(|(label, _)| {
            let items = match label {
                "Vs Healing" => {
                    let picks = surface(grievous_picks, 2);
                    if picks.is_empty() {
                        standard(grievous_fallback)
                    } else {
                        picks
                    }
                }
                "Vs Shields" => {
                    let picks = surface(&[SERPENTS_FANG], 1);
                    if picks.is_empty() {
                        standard(SERPENTS_FANG)
                    } else {
                        picks
                    }
                }
                _ => surface(shred_picks, 2),
            };
            (!items.is_empty()).then_some(Situational { label, items })
        });

        // 9. Show core route when early or on-route; otherwise show a crisp League summary header.
        let show_route = on_route || (legendaries.len() <= 1 && !route_ids.is_empty());
        let route = if show_route {
            let items: Vec<(&str, bool)> = route_ids
                .iter()
                .filter_map(|&id| Some((self.name(id)?, has(id))))
                .collect();
            (!items.is_empty()).then_some(CoreRoute {
                items,
                win: route_win,
                games: route_games,
            })
        } else {
            None
        };

        let mut tags = Vec::new();
        match lane {
            BuildLane::Ad if owned_crit > 0 => tags.push("AD Crit"),
            BuildLane::Ad => tags.push("AD"),
            BuildLane::Ap => tags.push("AP"),
            BuildLane::Tank => tags.push("Tank"),
            BuildLane::Open => {
                if self.champion_threat(champion) == Threat::Tank {
                    tags.push("Tank");
                } else {
                    tags.push("Hybrid");
                }
            }
        }
        if crit_capped {
            tags.push("100% crit");
        }
        if missing_as && !legendaries.is_empty() && !full_build {
            tags.push("needs AS");
        }
        let summary = tags.join(" · ");

        Some(Plan {
            route,
            summary,
            next,
            options,
            defense: defense.filter(|defense| !defense.items.is_empty()),
            boots,
            situational,
            augment_tip,
            owned: legendaries.len(),
            full_build,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tiers::Dataset;

    fn ids(builds: &Builds, names: &[&str]) -> Vec<u32> {
        names
            .iter()
            .map(|name| {
                *builds
                    .items
                    .iter()
                    .find(|(_, item)| item.name == *name)
                    .unwrap_or_else(|| panic!("{name}"))
                    .0
            })
            .collect()
    }

    fn enemies(names: &[&str]) -> Vec<Enemy> {
        names
            .iter()
            .map(|&name| Enemy {
                champion: name.to_string(),
                items: Vec::new(),
            })
            .collect()
    }

    #[test]
    fn every_champion_has_a_valid_plan_with_icons() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let builds = Builds::load();
        for key in data.champions.keys() {
            let plan = builds
                .plan(key, &Loadout::default())
                .unwrap_or_else(|| panic!("{key}"));
            let route = plan.route.as_ref().unwrap_or_else(|| panic!("{key}"));
            assert_eq!(route.items.len(), 3, "{key}");
            assert!(plan.next.is_some(), "{key}");
        }
        for item in builds.items.values() {
            assert!(crate::icons::find(&item.name).is_some(), "{}", item.name);
        }
        for name in GROUPS.iter().copied().flatten() {
            assert!(crate::icons::find(name).is_some(), "{name}");
        }
    }

    #[test]
    fn yasuo_never_recommends_ap_on_ad_build_and_respects_crit_cap_and_as_need() {
        let builds = Builds::load();

        // Fresh Yasuo defaults to a real AD Crit core (no Rite of Ruin) that hits 100% crit.
        let fresh = builds.plan("yasuo", &Loadout::default()).unwrap();
        let route = fresh.route.as_ref().unwrap();
        assert!(
            route.items.iter().all(|&(name, _)| name != "Rite of Ruin"),
            "fresh Yasuo should not default to AP Rite of Ruin: {:?}",
            route.items
        );
        assert_eq!(
            route.items.iter().map(|&(n, _)| n).collect::<Vec<_>>(),
            vec!["Yun Tal Wildarrows", "Infinity Edge", "Death's Dance"]
        );
        assert_ne!(fresh.next.as_ref().unwrap().name, "Rite of Ruin");

        // Live Yasuo case: LDR + IE (100% crit) + Maw + BT + Mercs (0% AS) vs 4 AP + Alistar.
        let live_yasuo = Loadout {
            items: ids(
                &builds,
                &[
                    "Lord Dominik's Regards",
                    "Infinity Edge",
                    "Maw of Malmortius",
                    "Bloodthirster",
                    "Mercury's Treads",
                ],
            ),
            enemies: enemies(&["zyra", "alistar", "seraphine", "aurelionsol", "mel"]),
            ..Default::default()
        };
        let plan = builds.plan("yasuo", &live_yasuo).unwrap();
        assert_eq!(plan.owned, 4);
        assert!(!plan.full_build);
        assert!(
            plan.route.is_none(),
            "off-route 4-item Yasuo should hide early core"
        );
        assert!(plan.summary.contains("100% crit"));
        assert!(plan.summary.contains("needs AS"));

        let next_name = plan.next.as_ref().unwrap().name;
        assert_ne!(next_name, "Rite of Ruin");
        assert_ne!(next_name, "Yun Tal Wildarrows");
        assert_ne!(next_name, "Phantom Dancer");
        // With 0% AS, 100% crit, and 4 AP enemies, Wit's End or BotRK or Spirit Visage should lead.
        assert!(
            matches!(
                next_name,
                "Wit's End" | "Blade of The Ruined King" | "Spirit Visage"
            ),
            "unexpected Next for 0-AS Yasuo vs 4 AP: {next_name}"
        );
        for name in plan
            .options
            .iter()
            .chain(plan.next.as_ref().map(|n| &n.name))
        {
            assert_ne!(*name, "Rite of Ruin");
            assert_ne!(*name, "Mortal Reminder");
            assert_ne!(*name, "Immortal Shieldbow");
        }
        // Enemy team has 4 AP (Zyra, Seraphine, ASol, Mel) + Alistar (Tank, not AD).
        let defense = plan.defense.as_ref().unwrap();
        assert!(
            defense.magic && defense.threat == 4,
            "got threat={}",
            defense.threat
        );

        // Full build (5 legendaries + boots) marks full_build and omits Next.
        let mut full = live_yasuo;
        full.items
            .extend(ids(&builds, &["Blade of The Ruined King"]));
        let full_plan = builds.plan("yasuo", &full).unwrap();
        assert!(full_plan.full_build);
        assert!(full_plan.next.is_none());
    }

    #[test]
    fn accurate_ap_detection_and_live_enemy_items() {
        let builds = Builds::load();
        // Previously broken by Data Dragon info.magic:
        assert!(builds.is_ap("seraphine"));
        assert!(builds.is_ap("gwen"));
        assert!(builds.is_ap("vex"));
        assert!(builds.is_ap("twistedfate"));
        assert!(!builds.is_ap("belveth"));
        assert!(!builds.is_ap("qiyana"));
        assert!(!builds.is_ap("alistar"));

        // Live enemy items override champion defaults (e.g. AD Kai'Sa vs AP Kai'Sa).
        let ap_kaisa = Loadout {
            enemies: vec![
                Enemy {
                    champion: "kaisa".to_string(),
                    items: ids(&builds, &["Luden's Echo", "Shadowflame"]),
                },
                Enemy {
                    champion: "missfortune".to_string(),
                    items: ids(&builds, &["Blackfire Torch"]),
                },
                Enemy {
                    champion: "lux".to_string(),
                    items: Vec::new(),
                },
                Enemy {
                    champion: "garen".to_string(),
                    items: Vec::new(),
                },
                Enemy {
                    champion: "ashe".to_string(),
                    items: ids(&builds, &["Yun Tal Wildarrows"]),
                },
            ],
            ..Default::default()
        };
        let plan = builds.plan("yasuo", &ap_kaisa).unwrap();
        let defense = plan.defense.unwrap();
        assert!(defense.magic && defense.threat == 3);
        for name in defense.items {
            let id = ids(&builds, &[name])[0];
            assert!(builds.has_tag(id, "SpellBlock"));
            assert!(
                !builds.is_pure_ap(id),
                "AD Yasuo should never get AP MR item {name}"
            );
        }
    }

    #[test]
    fn fixes_route_selection_for_dual_and_conflicting_champions() {
        let builds = Builds::load();

        // Ashe picks her 48.2% WR ADC route instead of the 42.3% WR AP poke route.
        let ashe = builds.plan("ashe", &Loadout::default()).unwrap();
        let ashe_route = ashe.route.unwrap();
        assert_eq!(ashe_route.items[0].0, "Yun Tal Wildarrows");

        // Sylas defaults to AP instead of AD Essence Reaver + Rite of Ruin.
        let sylas = builds.plan("sylas", &Loadout::default()).unwrap();
        let sylas_route = sylas.route.unwrap();
        assert!(
            sylas_route
                .items
                .iter()
                .all(|&(name, _)| name != "Essence Reaver" && name != "Death's Dance")
        );

        // Warwick defaults to AD/bruiser instead of Lich Bane + Shadowflame + Deathcap.
        let ww = builds.plan("warwick", &Loadout::default()).unwrap();
        let ww_route = ww.route.unwrap();
        assert!(
            ww_route
                .items
                .iter()
                .all(|&(name, _)| name != "Lich Bane" && name != "Rabadon's Deathcap")
        );

        // Kassadin skips the illegal Manamune + Archangel's double-Tear route.
        let kass = builds.plan("kassadin", &Loadout::default()).unwrap();
        let kass_route = kass.route.unwrap();
        assert!(
            !(kass_route.items.iter().any(|&(n, _)| n == "Manamune")
                && kass_route
                    .items
                    .iter()
                    .any(|&(n, _)| n == "Archangel's Staff"))
        );

        // If a player deliberately buys an AP item on Yasuo, it unlocks the Rite of Ruin route.
        let ap_yasuo = Loadout {
            items: ids(&builds, &["Rite of Ruin"]),
            enemies: Vec::new(),
            ..Default::default()
        };
        let plan = builds.plan("yasuo", &ap_yasuo).unwrap();
        assert!(
            plan.route
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|&(n, held)| n == "Rite of Ruin" && held)
        );
    }

    fn with_enemies(items: &[&str], enemies: Vec<Enemy>) -> Loadout {
        let builds = Builds::load();
        Loadout {
            items: ids(&builds, items),
            enemies,
            ..Default::default()
        }
    }

    fn callout(
        builds: &Builds,
        champion: &str,
        lane: LaneOverride,
        loadout: &Loadout,
    ) -> Option<(&'static str, Vec<String>)> {
        builds
            .plan_with_lane(champion, loadout, lane)
            .unwrap()
            .situational
            .map(|s| (s.label, s.items.iter().map(|n| n.to_string()).collect()))
    }

    #[test]
    fn loadout_live_state_helpers() {
        let base = Loadout {
            items: vec![3006],
            game_time: 10.0,
            current_gold: 500.0,
            ..Default::default()
        };
        let ticked = Loadout {
            game_time: 70.0,
            current_gold: 900.0,
            ..base.clone()
        };
        assert!(base.same_build_inputs(&ticked));
        assert_ne!(base, ticked);
        let bought = Loadout {
            items: vec![3006, 3036],
            ..base.clone()
        };
        assert!(!base.same_build_inputs(&bought));
        let scouted = Loadout {
            enemies: enemies(&["lux"]),
            ..base.clone()
        };
        assert!(!base.same_build_inputs(&scouted));

        assert!(base.in_shop_window());
        assert!(!ticked.in_shop_window());
        assert!(
            Loadout {
                is_dead: true,
                ..ticked.clone()
            }
            .in_shop_window()
        );
        assert!(
            !Loadout {
                game_time: 45.0,
                ..Default::default()
            }
            .in_shop_window()
        );
    }

    #[test]
    fn lane_override_cycles_and_labels() {
        let mut lane = LaneOverride::default();
        assert_eq!(lane, LaneOverride::Auto);
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(lane.label());
            lane = lane.next();
        }
        assert_eq!(seen, ["Auto", "AD", "AP", "Tank"]);
        assert_eq!(lane, LaneOverride::Auto);
    }

    #[test]
    fn lane_override_flips_builds_and_ignores_owned_items() {
        let builds = Builds::load();
        let none = Loadout::default();
        fn pool_items<'a>(plan: &Plan<'a>) -> Vec<&'a str> {
            plan.route
                .iter()
                .flat_map(|route| route.items.iter().map(|&(name, _)| name))
                .chain(plan.next.iter().map(|pick| pick.name))
                .chain(plan.options.iter().copied())
                .collect()
        }
        for champion in ["kaisa", "yasuo", "ashe", "sylas"] {
            let auto = builds.plan(champion, &none).unwrap();
            let explicit = builds
                .plan_with_lane(champion, &none, LaneOverride::Auto)
                .unwrap();
            assert_eq!(auto.summary, explicit.summary, "{champion}");

            let ad = builds
                .plan_with_lane(champion, &none, LaneOverride::Ad)
                .unwrap();
            assert!(ad.summary.starts_with("AD"), "{champion}: {}", ad.summary);
            for name in pool_items(&ad) {
                assert!(
                    !builds.is_pure_ap(ids(&builds, &[name])[0]),
                    "{champion} AD {name}"
                );
            }

            let ap = builds
                .plan_with_lane(champion, &none, LaneOverride::Ap)
                .unwrap();
            assert_eq!(ap.summary, "AP", "{champion}");
            for name in pool_items(&ap) {
                assert!(
                    !builds.is_pure_ad(ids(&builds, &[name])[0]),
                    "{champion} AP {name}"
                );
            }

            let tank = builds
                .plan_with_lane(champion, &none, LaneOverride::Tank)
                .unwrap();
            assert_eq!(tank.summary, "Tank", "{champion}");
            let tank_items = pool_items(&tank);
            let mut any_tank_stat = false;
            for name in tank_items {
                let id = ids(&builds, &[name])[0];
                assert!(
                    builds.lane_allows(BuildLane::Tank, id),
                    "{champion} Tank {name}"
                );
                any_tank_stat |= builds.is_tank_stat(id);
            }
            assert!(any_tank_stat, "{champion} Tank build has no tank stats");
        }

        // Kai'Sa and Yasuo flip even after buying an item from the other lane.
        let ad_yasuo = with_enemies(&["Infinity Edge"], Vec::new());
        let plan = builds
            .plan_with_lane("yasuo", &ad_yasuo, LaneOverride::Ap)
            .unwrap();
        assert_eq!(plan.summary, "AP");
        assert!(plan.next.is_some());
        for name in pool_items(&plan) {
            assert!(!builds.is_pure_ad(ids(&builds, &[name])[0]), "{name}");
        }
        let ap_kaisa = with_enemies(&["Rabadon's Deathcap"], Vec::new());
        let plan = builds
            .plan_with_lane("kaisa", &ap_kaisa, LaneOverride::Ad)
            .unwrap();
        assert!(plan.summary.starts_with("AD"));
        for name in pool_items(&plan) {
            assert!(!builds.is_pure_ap(ids(&builds, &[name])[0]), "{name}");
        }
    }

    #[test]
    fn anti_heal_callout_hides_once_grievous_wounds_is_owned() {
        let builds = Builds::load();
        let healers = enemies(&["soraka", "sona", "garen"]);
        let loadout = with_enemies(&[], healers.clone());

        let (label, items) = callout(&builds, "yasuo", LaneOverride::Ad, &loadout).unwrap();
        assert_eq!(label, "Vs Healing");
        assert!(!items.is_empty() && items.len() <= 2);
        assert_eq!(
            items[0], "Mortal Reminder",
            "MR is preferred over LDR: {items:?}"
        );
        assert!(!items.contains(&"Lord Dominik's Regards".to_string()));

        let (label, items) = callout(&builds, "lux", LaneOverride::Ap, &loadout).unwrap();
        assert_eq!(label, "Vs Healing");
        assert_eq!(items, ["Morellonomicon"]);

        // One healer is not enough.
        let one = with_enemies(&[], enemies(&["soraka", "garen"]));
        assert!(callout(&builds, "yasuo", LaneOverride::Ad, &one).is_none());

        // Heavy-sustain items count, even on champions that are not healers.
        let sustain = with_enemies(
            &[],
            vec![
                Enemy {
                    champion: "garen".to_string(),
                    items: ids(&builds, &["Bloodthirster"]),
                },
                Enemy {
                    champion: "ashe".to_string(),
                    items: ids(&builds, &["Blade of The Ruined King"]),
                },
            ],
        );
        assert_eq!(
            callout(&builds, "yasuo", LaneOverride::Ad, &sustain)
                .unwrap()
                .0,
            "Vs Healing"
        );

        // Owning an answer hides the callout.
        for (champion, lane, owned) in [
            ("yasuo", LaneOverride::Ad, "Mortal Reminder"),
            ("yasuo", LaneOverride::Ad, "Chempunk Chainsword"),
            ("yasuo", LaneOverride::Ad, "Thornmail"),
            ("lux", LaneOverride::Ap, "Morellonomicon"),
        ] {
            let loadout = with_enemies(&[owned], healers.clone());
            assert!(
                callout(&builds, champion, lane, &loadout).is_none(),
                "{champion} owning {owned}"
            );
        }
    }

    #[test]
    fn anti_heal_boosts_grievous_wounds_in_the_plan() {
        let builds = Builds::load();
        let held = ["Infinity Edge", "Death's Dance"];
        let quiet = with_enemies(&held, enemies(&["garen", "ashe", "lux"]));
        let healing = with_enemies(&held, enemies(&["soraka", "sona", "garen"]));
        let rank = |champion: &str, loadout: &Loadout| {
            let plan = builds
                .plan_with_lane(champion, loadout, LaneOverride::Ad)
                .unwrap();
            let rank = plan
                .next
                .iter()
                .map(|pick| pick.name)
                .chain(plan.options.iter().copied())
                .position(|name| name == "Mortal Reminder")
                .unwrap_or(usize::MAX);
            (rank, plan.situational.is_some())
        };
        let mut improved = 0;
        for champion in ["ashe", "lucian", "jhin", "caitlyn", "garen", "jax", "yasuo"] {
            let (before, _) = rank(champion, &quiet);
            let (after, callout) = rank(champion, &healing);
            assert!(after <= before, "{champion}: {before} -> {after}");
            assert!(callout, "{champion}");
            improved += usize::from(after < before);
        }
        assert!(improved > 0, "Mortal Reminder never moved up vs healing");
    }

    #[test]
    fn anti_shield_callout_is_ad_only() {
        let builds = Builds::load();
        let shields = with_enemies(&[], enemies(&["lulu", "janna", "garen"]));
        let (label, items) = callout(&builds, "yasuo", LaneOverride::Ad, &shields).unwrap();
        assert_eq!(label, "Vs Shields");
        assert_eq!(items, ["Serpent's Fang"]);

        let ap = callout(&builds, "lux", LaneOverride::Ap, &shields);
        assert!(
            ap.is_none(),
            "AP never gets Serpent's Fang: {:?}",
            ap.map(|a| a.0)
        );

        let owned = with_enemies(&["Serpent's Fang"], enemies(&["lulu", "janna", "garen"]));
        assert!(callout(&builds, "yasuo", LaneOverride::Ad, &owned).is_none());

        // Shield items trigger it too.
        let shield_items = with_enemies(
            &[],
            vec![
                Enemy {
                    champion: "garen".to_string(),
                    items: ids(&builds, &["Immortal Shieldbow"]),
                },
                Enemy {
                    champion: "ashe".to_string(),
                    items: ids(&builds, &["Maw of Malmortius"]),
                },
            ],
        );
        assert_eq!(
            callout(&builds, "yasuo", LaneOverride::Ad, &shield_items)
                .unwrap()
                .0,
            "Vs Shields"
        );
        let one = with_enemies(&[], enemies(&["lulu", "garen"]));
        assert!(callout(&builds, "yasuo", LaneOverride::Ad, &one).is_none());
    }

    #[test]
    fn tank_shred_callout_vs_heartsteel_and_armor_stackers() {
        let builds = Builds::load();
        let stackers = with_enemies(
            &[],
            vec![
                Enemy {
                    champion: "garen".to_string(),
                    items: ids(&builds, &["Heartsteel", "Warmog's Armor", "Sunfire Aegis"]),
                },
                Enemy {
                    champion: "ashe".to_string(),
                    items: ids(&builds, &["Randuin's Omen", "Thornmail"]),
                },
            ],
        );
        let (label, items) = callout(&builds, "yasuo", LaneOverride::Ad, &stackers).unwrap();
        assert_eq!(label, "Vs Tanks");
        assert!(!items.is_empty() && items.len() <= 2);
        for name in &items {
            assert!(AD_TANK_SHRED.contains(&name.as_str()), "{name}");
        }

        let (label, items) = callout(&builds, "lux", LaneOverride::Ap, &stackers).unwrap();
        assert_eq!(label, "Vs Tanks");
        for name in &items {
            assert!(AP_TANK_SHRED.contains(&name.as_str()), "{name}");
        }

        // Tank champions with no items yet count through their profile.
        let by_profile = with_enemies(&[], enemies(&["alistar", "leona", "ashe"]));
        let plan = builds
            .plan_with_lane("yasuo", &by_profile, LaneOverride::Ad)
            .unwrap();
        assert_eq!(plan.situational.as_ref().map(|s| s.label), Some("Vs Tanks"));

        // One tank is not enough, and owning a shredder hides the callout.
        let one = with_enemies(&[], enemies(&["alistar", "ashe"]));
        assert!(callout(&builds, "yasuo", LaneOverride::Ad, &one).is_none());
        let owned = with_enemies(&["Black Cleaver"], stackers.enemies.clone());
        assert!(callout(&builds, "yasuo", LaneOverride::Ad, &owned).is_none());
    }

    #[test]
    fn situational_callouts_stay_to_one_row_by_priority() {
        let builds = Builds::load();
        // Healers, shielders, and tanks together: healing wins, then shields, then tanks.
        let mixed = vec![
            Enemy {
                champion: "soraka".to_string(),
                items: ids(&builds, &["Heartsteel", "Warmog's Armor"]),
            },
            Enemy {
                champion: "lulu".to_string(),
                items: ids(&builds, &["Randuin's Omen", "Thornmail"]),
            },
            Enemy {
                champion: "sona".to_string(),
                items: Vec::new(),
            },
            Enemy {
                champion: "janna".to_string(),
                items: Vec::new(),
            },
        ];
        let loadout = with_enemies(&[], mixed.clone());
        assert_eq!(
            callout(&builds, "yasuo", LaneOverride::Ad, &loadout)
                .unwrap()
                .0,
            "Vs Healing"
        );
        // Mortal Reminder answers healing (and also shreds), so shields come next.
        let loadout = with_enemies(&["Chempunk Chainsword"], mixed.clone());
        assert_eq!(
            callout(&builds, "yasuo", LaneOverride::Ad, &loadout)
                .unwrap()
                .0,
            "Vs Shields"
        );
        let loadout = with_enemies(&["Chempunk Chainsword", "Serpent's Fang"], mixed.clone());
        assert_eq!(
            callout(&builds, "yasuo", LaneOverride::Ad, &loadout)
                .unwrap()
                .0,
            "Vs Tanks"
        );
        // On AP, shields never show, so tanks follow healing.
        let loadout = with_enemies(&["Morellonomicon"], mixed);
        assert_eq!(
            callout(&builds, "lux", LaneOverride::Ap, &loadout)
                .unwrap()
                .0,
            "Vs Tanks"
        );
        // No enemy info, no callout.
        assert!(
            builds
                .plan("yasuo", &Loadout::default())
                .unwrap()
                .situational
                .is_none()
        );
    }

    #[test]
    fn escapade_surfaces_ap_to_ad_synergy_items_and_stat_inference() {
        let builds = Builds::load();
        let trist = Loadout {
            items: ids(&builds, &["Yun Tal Wildarrows", "Infinity Edge"]),
            ..Default::default()
        };
        let picked = vec!["escapade".to_string()];
        let plan = builds
            .plan_with_augments("tristana", &trist, LaneOverride::Auto, &picked)
            .unwrap();
        let tip = plan.augment_tip.expect("escAPADe should show build tip");
        assert!(tip.label.contains("escAPADe"));
        assert!(tip.items.contains(&"Hextech Gunblade"));
        assert!(tip.items.contains(&"Zhonya's Hourglass"));

        // Stat cross-check: holding Zhonya's with 0 AP infers escAPADe automatically.
        let inferred = Loadout {
            items: ids(&builds, &["Yun Tal Wildarrows", "Zhonya's Hourglass"]),
            ability_power: 0.0,
            attack_damage: 250.0,
            ..Default::default()
        };
        assert!(builds.infers_escapade(&inferred));
        let auto_plan = builds.plan("tristana", &inferred).unwrap();
        let auto_tip = auto_plan.augment_tip.expect("inferred escAPADe tip");
        assert!(!auto_tip.items.contains(&"Zhonya's Hourglass"));
        assert!(auto_tip.items.contains(&"Hextech Gunblade"));
    }

    #[test]
    fn load_with_override_prefers_valid_override_and_falls_back() {
        let bundled = Builds::load();
        let root = std::env::temp_dir().join(format!("mayhem-builds-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        assert_eq!(Builds::load_with_override(None).games, bundled.games);
        // Missing directory and missing file fall back.
        assert_eq!(
            Builds::load_with_override(Some(&root.join("nope"))).games,
            bundled.games
        );
        assert_eq!(
            Builds::load_with_override(Some(&root)).source_patch,
            bundled.source_patch
        );

        // Invalid JSON falls back.
        std::fs::write(root.join("builds.json"), "{ not json").unwrap();
        assert_eq!(
            Builds::load_with_override(Some(&root)).source_patch,
            bundled.source_patch
        );
        // Valid JSON of the wrong shape falls back.
        std::fs::write(root.join("builds.json"), r#"{"games":1}"#).unwrap();
        assert_eq!(Builds::load_with_override(Some(&root)).games, bundled.games);

        // A valid override wins.
        std::fs::write(
            root.join("builds.json"),
            r#"{"source_patch":"override","games":7,"items":{},"champions":{}}"#,
        )
        .unwrap();
        let loaded = Builds::load_with_override(Some(&root));
        assert_eq!(
            (loaded.source_patch.as_str(), loaded.games),
            ("override", 7)
        );
        assert!(loaded.plan("yasuo", &Loadout::default()).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
