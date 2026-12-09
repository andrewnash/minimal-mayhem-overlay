//! Item suggestions from bundled ARAM Mayhem statistics (`data/builds.json`), adjusted to the items
//! you already hold and the enemy team's damage mix.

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
    win: f64,
    #[serde(default)]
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

/// What the Live Client Data API reports for the local player.
#[derive(Default, PartialEq)]
pub struct Loadout {
    pub items: Vec<u32>,
    pub enemies: Vec<String>,
}

pub struct Plan<'a> {
    pub route_win: f64,
    pub route_games: u32,
    /// Core route in build order, with whether each item is already held.
    pub core: Vec<(&'a str, bool)>,
    pub next: Option<Pick<'a>>,
    pub options: Vec<&'a str>,
    pub defense: Option<Defense<'a>>,
    pub boots: Option<&'a str>,
    /// How many finished items the suggestions took into account.
    pub owned: usize,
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
];

/// Stat families used to tell which way a build is leaning.
const STYLES: &[&str] = &[
    "CriticalStrike",
    "OnHit",
    "AttackSpeed",
    "SpellDamage",
    "LifeSteal",
    "Mana",
    "Health",
    "Armor",
    "SpellBlock",
    "ArmorPenetration",
    "MagicPenetration",
];

/// Mayhem reports some items under six-digit mode IDs (123430 is Rite of Ruin, 3430).
pub fn item_key(id: u32) -> u32 {
    id % 10_000
}

impl Builds {
    pub fn load() -> Self {
        serde_json::from_str(include_str!("../data/builds.json")).expect("bundled build dataset")
    }

    pub fn is_ap(&self, champion: &str) -> bool {
        self.champions.get(champion).is_some_and(|entry| entry.ap)
    }

    fn name(&self, id: u32) -> Option<&str> {
        self.items.get(&id).map(|item| item.name.as_str())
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

    /// Items Weapon of Destiny players on this champion did best with as their first legendary.
    pub fn weapon(&self, champion: &str) -> Vec<&str> {
        let Some(entry) = self.champions.get(champion) else {
            return Vec::new();
        };
        let ids = if entry.weapon.is_empty() {
            entry
                .routes
                .first()
                .map_or(&[][..], |route| &route.items[..1])
        } else {
            &entry.weapon[..]
        };
        ids.iter().filter_map(|&id| self.name(id)).collect()
    }

    pub fn plan(&self, champion: &str, loadout: &Loadout) -> Option<Plan<'_>> {
        let entry = self.champions.get(champion)?;
        let owned: Vec<u32> = loadout
            .items
            .iter()
            .map(|&id| item_key(id))
            .filter(|id| self.items.contains_key(id))
            .collect();
        let boots: Vec<u32> = entry.boots.iter().map(|&(id, ..)| id).collect();
        let legendaries: Vec<u32> = owned
            .iter()
            .copied()
            .filter(|id| !boots.contains(id))
            .collect();
        let has = |id: u32| owned.contains(&id);
        let blocked = |id: u32| owned.iter().any(|&held| self.conflicts(id, held));

        // Follow the published route that shares the most items with the build so far.
        let (route, matched) = entry
            .routes
            .iter()
            .map(|route| (route, route.items.iter().filter(|&&id| has(id)).count()))
            .rev()
            .max_by_key(|&(_, matched)| matched)?;
        let core = route
            .items
            .iter()
            .filter_map(|&id| Some((self.name(id)?, has(id))))
            .collect();

        // How far each candidate fits the stat families the build already leans on.
        let lean = |id: u32| -> f64 {
            if legendaries.is_empty() {
                return 0.0;
            }
            let tagged = |id: u32, style: &str| {
                self.items
                    .get(&id)
                    .is_some_and(|item| item.tags.iter().any(|tag| tag == style))
            };
            let matches = STYLES
                .iter()
                .filter(|style| {
                    let holders = legendaries.iter().filter(|&&held| tagged(held, style));
                    tagged(id, style) && holders.count() * 2 >= legendaries.len()
                })
                .count();
            match matches {
                0 if legendaries.len() >= 2 => -1.5,
                matches => matches.min(2) as f64,
            }
        };
        let edge = |games: u32, win: f64| -> f64 {
            // Shrink small samples toward the champion's own win rate.
            let smoothed =
                (win * f64::from(games) + entry.win * 300.0) / (f64::from(games) + 300.0);
            (smoothed - entry.win) * 100.0
        };
        let mut ranked: Vec<(u32, f64, f64)> = entry
            .items
            .iter()
            .filter(|&&(id, ..)| !boots.contains(&id) && !has(id) && !blocked(id))
            .map(|&(id, games, win)| (id, edge(games, win), edge(games, win) + lean(id)))
            .collect();
        ranked.sort_by(|a, b| b.2.total_cmp(&a.2));

        // Stay on the route unless the build has already left it.
        let on_route = matched + 1 >= legendaries.len();
        let route_next = route
            .items
            .iter()
            .copied()
            .find(|&id| !has(id) && !blocked(id))
            .filter(|_| on_route);
        let next_id = route_next.or_else(|| ranked.first().map(|&(id, ..)| id));
        let next = next_id.and_then(|id| {
            let edge = entry
                .items
                .iter()
                .find(|&&(item, ..)| item == id)
                .map_or(0.0, |&(_, games, win)| edge(games, win));
            Some(Pick {
                name: self.name(id)?,
                edge,
            })
        });
        let options = ranked
            .iter()
            .filter(|&&(id, ..)| {
                Some(id) != next_id
                    && !route.items.contains(&id)
                    && next_id.is_none_or(|next| !self.conflicts(id, next))
            })
            .filter_map(|&(id, ..)| self.name(id))
            .take(3)
            .collect();

        let magic = loadout
            .enemies
            .iter()
            .filter(|enemy| self.is_ap(enemy))
            .count();
        let physical = loadout.enemies.len() - magic;
        let threat = if magic >= 3 && magic >= physical {
            Some((magic, true))
        } else if physical >= 3 && physical > magic {
            Some((physical, false))
        } else {
            None
        };
        let defense = threat.map(|(threat, magic)| {
            let stat = if magic { "SpellBlock" } else { "Armor" };
            let mut picks: Vec<(u32, f64)> = entry
                .items
                .iter()
                .filter(|&&(id, ..)| {
                    !has(id)
                        && !blocked(id)
                        && self
                            .items
                            .get(&id)
                            .is_some_and(|item| item.tags.iter().any(|tag| tag == stat))
                })
                .map(|&(id, games, win)| (id, edge(games, win)))
                .collect();
            picks.sort_by(|a, b| b.1.total_cmp(&a.1));
            Defense {
                threat,
                magic,
                items: picks
                    .iter()
                    .filter_map(|&(id, _)| self.name(id))
                    .take(2)
                    .collect(),
            }
        });

        let boots = if owned.iter().any(|id| boots.contains(id)) {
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
                        let score = |&(_, games, win): &(u32, u32, f64)| edge(games, win);
                        score(a).total_cmp(&score(b))
                    })
                });
            picked.and_then(|&(id, ..)| self.name(id))
        };

        Some(Plan {
            route_win: route.win,
            route_games: route.games,
            core,
            next,
            options,
            defense: defense.filter(|defense| !defense.items.is_empty()),
            boots,
            owned: legendaries.len(),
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

    #[test]
    fn every_champion_has_a_route_with_icons() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let builds = Builds::load();
        for key in data.champions.keys() {
            let plan = builds
                .plan(key, &Loadout::default())
                .unwrap_or_else(|| panic!("{key}"));
            assert_eq!(plan.core.len(), 3, "{key}");
            assert!(plan.next.is_some(), "{key}");
        }
        for item in builds.items.values() {
            assert!(crate::icons::find(&item.name).is_some(), "{}", item.name);
        }
        // Group names must be real item names (the icon atlas holds every catalog item).
        for name in GROUPS.iter().copied().flatten() {
            assert!(crate::icons::find(name).is_some(), "{name}");
        }
    }

    #[test]
    fn follows_the_build_in_progress() {
        let builds = Builds::load();
        let fresh = builds.plan("yasuo", &Loadout::default()).unwrap();
        assert_eq!(fresh.next.as_ref().unwrap().name, fresh.core[0].0);
        assert!(fresh.core.iter().all(|&(_, held)| !held));

        // Holding the route's first item moves the suggestion along the route. Mayhem's
        // six-digit item IDs count as the normal item.
        let first = ids(&builds, &[fresh.core[0].0])[0];
        let started = Loadout {
            items: vec![first + 120_000],
            enemies: Vec::new(),
        };
        let plan = builds.plan("yasuo", &started).unwrap();
        assert!(plan.core[0].1);
        assert_eq!(plan.next.as_ref().unwrap().name, plan.core[1].0);

        // Off-route items steer the options, and conflicting items are never offered.
        let off_route = Loadout {
            items: ids(&builds, &["Lord Dominik's Regards", "Infinity Edge"]),
            enemies: Vec::new(),
        };
        let plan = builds.plan("yasuo", &off_route).unwrap();
        assert_eq!(plan.owned, 2);
        for name in plan
            .options
            .iter()
            .chain(plan.next.as_ref().map(|next| &next.name))
        {
            assert_ne!(*name, "Mortal Reminder");
            assert_ne!(*name, "Infinity Edge");
        }
    }

    #[test]
    fn answers_a_magic_heavy_enemy_team() {
        let builds = Builds::load();
        let enemies = ["lux", "brand", "zyra", "garen", "ashe"];
        assert!(builds.is_ap("lux") && !builds.is_ap("garen"));
        let loadout = Loadout {
            items: Vec::new(),
            enemies: enemies.map(String::from).to_vec(),
        };
        let plan = builds.plan("yasuo", &loadout).unwrap();
        let defense = plan.defense.unwrap();
        assert!(defense.magic && defense.threat == 3);
        for name in defense.items {
            let id = ids(&builds, &[name])[0];
            assert!(builds.items[&id].tags.iter().any(|tag| tag == "SpellBlock"));
        }
    }
}
