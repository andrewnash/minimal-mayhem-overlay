use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Deserialize)]
pub struct Dataset {
    pub patch: String,
    pub stats_date: Option<String>,
    augments: Vec<Augment>,
    #[serde(default)]
    combo_hints: HashMap<String, HashMap<String, String>>,
    #[serde(default)]
    pub champions: HashMap<String, Champion>,
    #[serde(default)]
    champion_augments: HashMap<String, ChampionAugmentTable>,
}

/// Per-champion AramHex augment results: the champion's baseline win rate and, for each augment,
/// `[win-rate delta in percentage points, games]`.
#[derive(Deserialize)]
pub struct ChampionAugmentTable {
    win: f64,
    augments: HashMap<String, (f64, u32)>,
}

#[derive(Deserialize)]
pub struct Champion {
    #[serde(default)]
    pub id: u32,
    pub name: String,
}

#[derive(Deserialize)]
pub struct ChampionPicks {
    patch: String,
    champion: String,
    games: u32,
    picks: HashMap<String, u32>,
    #[serde(default)]
    weapon_items: Vec<String>,
}

impl ChampionPicks {
    pub fn load(patch: &str, champion: &str) -> Option<Self> {
        let path = std::env::current_exe()
            .ok()?
            .with_file_name("champion-picks.json");
        let data: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (data.patch == patch && data.champion == champion && data.games > 0).then_some(data)
    }

    pub fn match_share(&self, data: &Dataset, card: CardStats) -> Option<(f64, u32)> {
        let id = &data.augments.get(card.augment_index)?.id;
        let count = *self.picks.get(id)?;
        (count <= self.games).then_some((100.0 * f64::from(count) / f64::from(self.games), count))
    }

    pub fn weapon_items(&self, data: &Dataset, card: CardStats) -> Option<&[String]> {
        let id = &data.augments.get(card.augment_index)?.id;
        (id == "weapon_of_destiny" && !self.weapon_items.is_empty())
            .then_some(self.weapon_items.as_slice())
    }
}

#[derive(Deserialize)]
struct Augment {
    #[serde(default)]
    id: String,
    name: String,
    rarity: String,
    pick_rate: f64,
    pick_change: Option<f64>,
    rank_change: Option<i32>,
    #[serde(default)]
    new_in_data: bool,
}

pub struct Tiers {
    entries: Vec<(String, CardStats)>,
    exact: HashMap<String, CardStats>,
    by_id: HashMap<String, CardStats>,
    ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardStats {
    pub tier: char,
    pub pick_rate: f64,
    pub rarity_rank: usize,
    pub rarity_count: usize,
    pub pick_change: Option<f64>,
    pub rank_change: Option<i32>,
    pub new_in_data: bool,
    pub augment_index: usize,
}

/// How a champion performs with an augment compared with that champion's own baseline win rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChampionAugmentStats {
    pub tier: char,
    /// Estimated augment win rate in percent (`champion baseline + win_delta`).
    pub win_rate: f64,
    /// Win-rate change in percentage points versus the champion's baseline.
    pub win_delta: f64,
    pub games: u32,
}

/// What to do with a set of offered cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfferVerdict {
    pub best_index: Option<usize>,
    pub recommend_reroll: bool,
}

fn normalize(text: &str) -> String {
    // Quest augments are listed as "Quest: Steel Your Heart" but the card title omits the prefix.
    let text = text.strip_prefix("Quest: ").unwrap_or(text);
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

impl Dataset {
    #[cfg(test)]
    pub fn load() -> Self {
        Self::load_with_override(None)
    }

    /// Loads `augments.json` from `override_dir` when it holds a valid dataset, otherwise the
    /// bundled copy.
    pub fn load_with_override(override_dir: Option<&Path>) -> Self {
        override_dir
            .and_then(|dir| std::fs::read(dir.join("augments.json")).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|data| !data.augments.is_empty())
            .unwrap_or_else(|| {
                serde_json::from_str(include_str!("../data/augments.json"))
                    .expect("bundled tier dataset")
            })
    }

    pub fn champion_by_id(&self, id: u32) -> Option<(&str, &Champion)> {
        if id == 0 {
            return None;
        }
        self.champions
            .iter()
            .find(|(_, champ)| champ.id == id)
            .map(|(key, champ)| (key.as_str(), champ))
    }

    /// Champion's AramHex baseline win rate in percent (0.0..=100.0).
    pub fn champion_win_rate(&self, champion: &str) -> Option<f64> {
        let win = self.champion_augments.get(champion)?.win;
        (win > 0.0).then_some((win * 100.0).clamp(0.0, 100.0))
    }

    pub fn champion_stats(&self, champion: &str, card: CardStats) -> Option<ChampionAugmentStats> {
        let id = &self.augments.get(card.augment_index)?.id;
        let table = self.champion_augments.get(champion)?;
        let &(win_delta, games) = table.augments.get(id)?;
        let win_rate = (table.win * 100.0 + win_delta).clamp(0.0, 100.0);
        let tier = match win_delta {
            d if d >= 2.5 => 'S',
            d if d >= 1.0 => 'A',
            d if d >= -0.5 => 'B',
            d if d >= -2.0 => 'C',
            _ => 'D',
        };
        Some(ChampionAugmentStats {
            tier,
            win_rate,
            win_delta,
            games,
        })
    }

    /// Picks the best offered card and flags offers where every recognized card underperforms
    /// for this champion. `None` entries are cards that could not be recognized.
    pub fn evaluate_offer(
        &self,
        champion: Option<&str>,
        cards: &[Option<CardStats>],
    ) -> OfferVerdict {
        let recognized: Vec<_> = cards
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                let card = (*card)?;
                let stats = champion.and_then(|champion| self.champion_stats(champion, card));
                Some((index, card, stats))
            })
            .collect();
        let recommend_reroll = recognized.len() >= 2
            && recognized
                .iter()
                .all(|(_, _, stats)| stats.is_some_and(|stats| stats.win_delta < -1.0));
        let best_known = recognized
            .iter()
            .filter_map(|&(index, card, stats)| Some((index, card.pick_rate, stats?.win_delta)))
            .max_by(|a, b| {
                a.2.total_cmp(&b.2)
                    .then(a.1.total_cmp(&b.1))
                    .then(b.0.cmp(&a.0))
            });
        let all_known = recognized.iter().all(|(_, _, stats)| stats.is_some());
        let best_index = match best_known {
            Some((index, _, delta)) if all_known || delta > 0.0 => Some(index),
            // Without usable champion data, cards compete on global pick rate, skipping cards
            // known to lose for this champion unless nothing else is left.
            _ => {
                let viable = |stats: &Option<ChampionAugmentStats>| {
                    stats.is_none_or(|stats| stats.win_delta >= 0.0)
                };
                let any_viable = recognized.iter().any(|(_, _, stats)| viable(stats));
                recognized
                    .iter()
                    .filter(|(_, _, stats)| !any_viable || viable(stats))
                    .max_by(|a, b| a.1.pick_rate.total_cmp(&b.1.pick_rate).then(b.0.cmp(&a.0)))
                    .map(|&(index, ..)| index)
            }
        };
        OfferVerdict {
            best_index,
            recommend_reroll,
        }
    }

    /// Items worth planning around for augments that change how a build scales.
    pub fn augment_item_hint(
        &self,
        card: CardStats,
    ) -> Option<(&'static str, &'static [&'static str])> {
        let id = self.augment_id(card)?;
        Self::augment_hint_by_id(id)
    }

    pub fn augment_hint_by_id(id: &str) -> Option<(&'static str, &'static [&'static str])> {
        // Quest augments carry a `quest_` prefix in the dataset.
        Some(match id.strip_prefix("quest_").unwrap_or(id) {
            "jeweled_gauntlet" => (
                "Spell crit",
                &["Infinity Edge", "Shadowflame", "Rite of Ruin"][..],
            ),
            "draw_your_sword" => (
                "Melee ADC",
                &["Death's Dance", "Blade of The Ruined King"][..],
            ),
            "tank_engine" => (
                "Stack HP",
                &["Heartsteel", "Warmog's Armor", "Overlord's Bloodmail"][..],
            ),
            "steel_your_heart" => ("Quest", &["Heartsteel"][..]),
            "wooglets_witchcap" => ("Quest", &["Rabadon's Deathcap", "Zhonya's Hourglass"][..]),
            "urfs_champion" => ("Takedowns", &["The Collector", "Axiom Arc"][..]),
            "adapt" => (
                "AD→AP",
                &["Hextech Gunblade", "Death's Dance", "Maw of Malmortius"][..],
            ),
            "escapade" => (
                "AP→AD",
                &["Hextech Gunblade", "Zhonya's Hourglass", "Banshee's Veil"][..],
            ),
            "apex_inventor" => (
                "Item haste",
                &["Heartsteel", "Unending Despair", "Eclipse"][..],
            ),
            "dual_wield" => (
                "On-hit AS",
                &[
                    "Blade of The Ruined King",
                    "Guinsoo's Rageblade",
                    "Kraken Slayer",
                ][..],
            ),
            _ => return None,
        })
    }

    pub fn augment_id(&self, card: CardStats) -> Option<&str> {
        self.augments
            .get(card.augment_index)
            .map(|augment| augment.id.as_str())
    }

    pub fn augment_name(&self, card: CardStats) -> &str {
        &self.augments[card.augment_index].name
    }

    pub fn is_weapon_of_destiny(&self, card: CardStats) -> bool {
        self.augments
            .get(card.augment_index)
            .is_some_and(|augment| augment.id == "weapon_of_destiny")
    }

    pub fn combo_hint(&self, champion: &str, card: CardStats) -> Option<&str> {
        let id = &self.augments.get(card.augment_index)?.id;
        self.combo_hints.get(champion)?.get(id).map(String::as_str)
    }

    pub fn tiers(&self) -> Tiers {
        let mut entries = Vec::with_capacity(self.augments.len());
        let mut exact_counts: HashMap<String, usize> = HashMap::with_capacity(self.augments.len());
        let mut by_id = HashMap::with_capacity(self.augments.len());
        let mut ids = Vec::with_capacity(self.augments.len());
        for (augment_index, augment) in self.augments.iter().enumerate() {
            let peers = self
                .augments
                .iter()
                .filter(|peer| peer.rarity == augment.rarity);
            let count = peers.clone().count();
            let rank = peers
                .filter(|peer| peer.pick_rate > augment.pick_rate)
                .count();
            let tier = ['S', 'A', 'B', 'C', 'D'][rank * 5 / count];
            let stats = CardStats {
                tier,
                pick_rate: augment.pick_rate,
                rarity_rank: rank + 1,
                rarity_count: count,
                pick_change: augment.pick_change,
                rank_change: augment.rank_change,
                new_in_data: augment.new_in_data,
                augment_index,
            };
            let normalized = normalize(&augment.name);
            *exact_counts.entry(normalized.clone()).or_insert(0) += 1;
            if !augment.id.is_empty() {
                by_id.insert(augment.id.clone(), stats);
            }
            ids.push(augment.id.clone());
            entries.push((normalized, stats));
        }
        let mut exact = HashMap::with_capacity(entries.len());
        for (name, stats) in &entries {
            if exact_counts.get(name) == Some(&1) {
                exact.insert(name.clone(), *stats);
            }
        }
        Tiers {
            entries,
            exact,
            by_id,
            ids,
        }
    }
}

impl Tiers {
    /// Looks up card stats by stable augment ID (used by the title-hash cache).
    pub fn by_id(&self, id: &str) -> Option<CardStats> {
        self.by_id.get(id).copied()
    }

    /// Stable augment ID for a recognized card, if present in the dataset.
    pub fn id_of(&self, card: CardStats) -> Option<&str> {
        self.ids
            .get(card.augment_index)
            .filter(|id| !id.is_empty())
            .map(String::as_str)
    }

    pub fn recognize(&self, text: &str) -> Option<(CardStats, f64)> {
        let name = normalize(text);
        if name.is_empty() {
            return None;
        }
        // O(1) exact match fast path for unambiguous normalized titles.
        if let Some(&stats) = self.exact.get(&name) {
            return Some((stats, 1.0));
        }
        let mut best = None;
        let mut runner_up: f64 = 0.0;
        for (candidate, stats) in &self.entries {
            let score = strsim::normalized_levenshtein(&name, candidate);
            if best.is_none_or(|(_, previous)| score > previous) {
                runner_up = best.map_or(0.0, |(_, score)| score);
                best = Some((*stats, score));
            } else {
                runner_up = runner_up.max(score);
            }
        }
        best.filter(|(_, score)| {
            (*score == 1.0 && runner_up < 1.0)
                || (name.len() >= 6 && *score >= 0.83 && *score - runner_up >= 0.08)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_ocr_errors_and_unknown_titles() {
        let data: Dataset = serde_json::from_str(
            r#"{"patch":"test","augments":[
                {"id":"transmute_prismatic","name":"Transmute: Prismatic","rarity":"gold","pick_rate":10},
                {"name":"Transmute: Gold","rarity":"silver","pick_rate":20},
                {"id":"weapon_of_destiny","name":"Weapon of Destiny","rarity":"gold","pick_rate":15},
                {"id":"quest_steel_your_heart","name":"Quest: Steel Your Heart","rarity":"prismatic","pick_rate":25}
            ],"combo_hints":{"lucian":{"transmute_prismatic":"Mystic Punch"}}}"#,
        )
        .unwrap();
        let tiers = data.tiers();
        let (exact, _) = tiers.recognize("Transmute: Prismatic").unwrap();
        assert_eq!(
            exact,
            CardStats {
                tier: 'B',
                pick_rate: 10.0,
                rarity_rank: 2,
                rarity_count: 2,
                pick_change: None,
                rank_change: None,
                new_in_data: false,
                augment_index: 0,
            }
        );
        assert_eq!(tiers.recognize("Transmute Prismatlc").unwrap().0, exact);
        assert!(tiers.recognize("This is not a card title").is_none());
        assert_eq!(
            tiers.recognize("Steel Your Heart").unwrap().0.augment_index,
            3
        );
        assert_eq!(data.combo_hint("lucian", exact), Some("Mystic Punch"));
        assert_eq!(data.combo_hint("ashe", exact), None);
        let picks: ChampionPicks = serde_json::from_str(
            r#"{"patch":"test","champion":"lucian","games":500,"picks":{"transmute_prismatic":75},
                "weapon_items":["Serpent's Fang","The Collector"]}"#,
        )
        .unwrap();
        assert_eq!(picks.match_share(&data, exact), Some((15.0, 75)));
        assert_eq!(picks.weapon_items(&data, exact), None);
        let (weapon, _) = tiers.recognize("Weapon of Destiny").unwrap();
        assert_eq!(
            picks.weapon_items(&data, weapon).unwrap(),
            ["Serpent's Fang", "The Collector"]
        );
    }

    /// Augments `a`..`g` with falling pick rates and zed deltas; `h` has no champion data.
    fn graded_dataset() -> Dataset {
        serde_json::from_str(
            r#"{"patch":"test","augments":[
                {"id":"a","name":"Alpha Augment","rarity":"gold","pick_rate":70},
                {"id":"b","name":"Bravo Augment","rarity":"gold","pick_rate":60},
                {"id":"c","name":"Charlie Augment","rarity":"gold","pick_rate":50},
                {"id":"d","name":"Delta Augment","rarity":"gold","pick_rate":40},
                {"id":"e","name":"Echo Augment","rarity":"gold","pick_rate":30},
                {"id":"f","name":"Foxtrot Augment","rarity":"gold","pick_rate":20},
                {"id":"g","name":"Golf Augment","rarity":"gold","pick_rate":10},
                {"id":"h","name":"Hotel Augment","rarity":"gold","pick_rate":80}
            ],"champion_augments":{"zed":{"win":0.52,"augments":{
                "a":[2.5,900],"b":[1.0,800],"c":[-0.5,700],"d":[-0.6,600],
                "e":[-2.0,500],"f":[-2.1,400],"g":[-1.1,300]}}}}"#,
        )
        .unwrap()
    }

    fn card(data: &Dataset, id: &str) -> CardStats {
        let index = data.augments.iter().position(|a| a.id == id).unwrap();
        data.tiers().entries[index].1
    }

    #[test]
    fn grades_champion_augments_against_the_champion_baseline() {
        let data = graded_dataset();
        let grade = |id: &str| data.champion_stats("zed", card(&data, id));
        assert_eq!(
            grade("a"),
            Some(ChampionAugmentStats {
                tier: 'S',
                win_rate: 54.5,
                win_delta: 2.5,
                games: 900
            })
        );
        let tiers: String = "abcdefg"
            .chars()
            .map(|c| grade(&c.to_string()).unwrap().tier)
            .collect();
        assert_eq!(tiers, "SABCCDC");
        assert_eq!(grade("h"), None);
        assert_eq!(data.champion_stats("ahri", card(&data, "a")), None);
    }

    #[test]
    fn picks_the_best_offer_and_rerolls_only_when_every_card_loses() {
        let data = graded_dataset();
        let zed = Some("zed");
        let offer = |champion: Option<&str>, ids: &[Option<&str>]| {
            let cards: Vec<_> = ids.iter().map(|id| id.map(|id| card(&data, id))).collect();
            data.evaluate_offer(champion, &cards)
        };
        let verdict = |best_index, recommend_reroll| OfferVerdict {
            best_index,
            recommend_reroll,
        };
        // The highest champion delta wins even against a more popular card.
        assert_eq!(
            offer(zed, &[Some("c"), Some("a"), Some("b")]),
            verdict(Some(1), false)
        );
        assert_eq!(
            offer(zed, &[None, Some("b"), None]),
            verdict(Some(1), false)
        );
        // Every recognized card is below -1.0: reroll, still naming the least bad card.
        assert_eq!(offer(zed, &[Some("f"), Some("g")]), verdict(Some(1), true));
        assert_eq!(
            offer(zed, &[Some("f"), None, Some("e")]),
            verdict(Some(2), true)
        );
        // -0.6 is not below -1.0, so one acceptable card blocks the reroll.
        assert_eq!(offer(zed, &[Some("f"), Some("d")]), verdict(Some(1), false));
        // A single recognized card, or one without champion data, never recommends a reroll.
        assert_eq!(offer(zed, &[Some("f"), None]), verdict(Some(0), false));
        assert_eq!(offer(zed, &[Some("f"), Some("h")]), verdict(Some(1), false));
        // Unknown champions and unrecognized offers fall back to global pick rate or nothing.
        assert_eq!(
            offer(None, &[Some("c"), Some("a")]),
            verdict(Some(1), false)
        );
        assert_eq!(
            offer(Some("ahri"), &[Some("f"), Some("g")]),
            verdict(Some(0), false)
        );
        assert_eq!(offer(zed, &[None, None]), verdict(None, false));
        assert_eq!(offer(zed, &[]), verdict(None, false));
        // Unknown cards beat known losers on pick rate, but not known winners.
        assert_eq!(offer(zed, &[Some("d"), Some("h")]), verdict(Some(1), false));
        assert_eq!(offer(zed, &[Some("b"), Some("h")]), verdict(Some(0), false));
    }

    #[test]
    fn bundled_data_has_champion_win_rates() {
        let data = Dataset::load();
        assert!(data.champion_augments.len() > 150);
        for champion in ["yasuo", "ahri", "jinx"] {
            let table = &data.champion_augments[champion];
            assert!((0.3..0.7).contains(&table.win), "{champion} {}", table.win);
            assert!(table.augments.len() > 100, "{champion}");
        }
        let tiers = data.tiers();
        let mut seen = String::new();
        for (_, card) in &tiers.entries {
            let Some(stats) = data.champion_stats("yasuo", *card) else {
                continue;
            };
            assert!(stats.games >= 150);
            let expected = match stats.win_delta {
                d if d >= 2.5 => 'S',
                d if d >= 1.0 => 'A',
                d if d >= -0.5 => 'B',
                d if d >= -2.0 => 'C',
                _ => 'D',
            };
            assert_eq!(stats.tier, expected);
            if !seen.contains(stats.tier) {
                seen.push(stats.tier);
            }
        }
        assert!(seen.len() >= 4, "yasuo tiers seen: {seen}");
        let (card, _) = tiers.recognize("Jeweled Gauntlet").unwrap();
        assert!(data.champion_stats("jinx", card).is_some());
    }

    #[test]
    fn build_warping_augments_hint_at_items_with_icons() {
        let data = Dataset::load();
        let tiers = data.tiers();
        let hint = |title: &str| data.augment_item_hint(tiers.recognize(title).unwrap().0);
        assert_eq!(
            hint("Jeweled Gauntlet"),
            Some((
                "Spell crit",
                &["Infinity Edge", "Shadowflame", "Rite of Ruin"][..]
            ))
        );
        assert_eq!(
            hint("escAPADe"),
            Some((
                "AP→AD",
                &["Hextech Gunblade", "Zhonya's Hourglass", "Banshee's Veil"][..]
            ))
        );
        assert_eq!(
            hint("ADAPt"),
            Some((
                "AD→AP",
                &["Hextech Gunblade", "Death's Dance", "Maw of Malmortius"][..]
            ))
        );
        assert_eq!(
            hint("Steel Your Heart"),
            Some(("Quest", &["Heartsteel"][..]))
        );
        assert_eq!(hint("Weapon of Destiny"), None);
        let mut hinted = 0;
        for (index, augment) in data.augments.iter().enumerate() {
            let card = tiers.entries[index].1;
            let Some((label, items)) = data.augment_item_hint(card) else {
                continue;
            };
            hinted += 1;
            assert!(!label.is_empty() && !items.is_empty());
            for item in items {
                assert!(
                    crate::icons::find(item).is_some(),
                    "{} -> {item}",
                    augment.id
                );
            }
        }
        assert_eq!(hinted, 10);
    }

    #[test]
    fn dataset_override_falls_back_to_the_bundled_copy() {
        let dir = std::env::temp_dir().join(format!("mayhem-tiers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bundled = Dataset::load().patch;
        assert_eq!(Dataset::load_with_override(None).patch, bundled);
        assert_eq!(Dataset::load_with_override(Some(&dir)).patch, bundled);
        let file = dir.join("augments.json");
        for corrupt in ["{not json", r#"{"patch":"x","augments":[]}"#, "[]"] {
            std::fs::write(&file, corrupt).unwrap();
            assert_eq!(Dataset::load_with_override(Some(&dir)).patch, bundled);
        }
        std::fs::write(
            &file,
            r#"{"patch":"override","augments":[
                {"id":"a","name":"Alpha","rarity":"gold","pick_rate":1}]}"#,
        )
        .unwrap();
        let loaded = Dataset::load_with_override(Some(&dir));
        assert_eq!(loaded.patch, "override");
        assert!(loaded.champion_augments.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
