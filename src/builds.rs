//! Item suggestions from bundled ARAM Mayhem statistics (`data/builds.json`), adjusted with
//! League-specific build rules: AD/AP build lane lock-in, crit cap, attack-speed needs, late-game
//! stacking avoidance, and live enemy team damage profiles.

use serde::Deserialize;
use std::collections::HashMap;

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
    /// How many finished legendaries the suggestions took into account.
    pub owned: usize,
    pub full_build: bool,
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

const BERSERKERS_GREAVES: u32 = 3006;

/// Mayhem reports some items under six-digit mode IDs (123430 is Rite of Ruin, 3430).
pub fn item_key(id: u32) -> u32 {
    id % 10_000
}

impl Builds {
    pub fn load() -> Self {
        serde_json::from_str(include_str!("../data/builds.json")).expect("bundled build dataset")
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
        let needs_as = lane != BuildLane::Ap && self.champion_needs_as(champion, entry);
        let crit_cap = Self::crit_cap(champion);
        let is_tank_champ = self.champion_threat(champion) == Threat::Tank;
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
                        let mut s = edge + pop * 1.15;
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
        let lane = if owned_ad > 0 && owned_ap == 0 {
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
        let needs_as = lane != BuildLane::Ap && self.champion_needs_as(champion, entry);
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

            (edge, score)
        };

        let mut ranked: Vec<(u32, f64, f64)> = entry
            .items
            .iter()
            .filter(|&&(id, ..)| {
                !boots_pool.contains(&id)
                    && !self.is_boots(id)
                    && !has(id)
                    && !blocked(id)
                    && self.lane_allows(lane, id)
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
            items: Vec::new(),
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
}
