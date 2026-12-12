use strsim::normalized_levenshtein;

/// Every Stat Anvil shard in Riot's ARAM Mayhem / Arena catalog (exact titles from `lol.stringtable.json`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AnvilShard {
    AttackDamage,
    AbilityPower,
    AttackSpeed,
    AbilityHaste,
    CritChance,
    CritDamage,
    Lethality,
    ArmorPen,
    MagicPen,
    Health,
    HealthAndSize,
    Armor,
    MagicResist,
    MoveSpeed,
    Omnivamp,
    HealShieldPower,
    Tenacity,
    /// Attack Speed + Ability Haste (`cherry_statanvil_hybrid1_name`).
    Swiftness,
    /// Attack Damage + Ability Power (`cherry_statanvil_hybrid2_name`).
    Might,
    /// Armor + Magic Resist (`cherry_statanvil_hybrid3_name`).
    Unbreakable,
    TwoRandom,
    Fortune,
    CarePackage,
    Shardholder,
}

impl AnvilShard {
    pub fn name(self) -> &'static str {
        match self {
            Self::AttackDamage => "Attack Damage Shard",
            Self::AbilityPower => "Ability Power Shard",
            Self::AttackSpeed => "Attack Speed Shard",
            Self::AbilityHaste => "Ability Haste Shard",
            Self::CritChance => "Critical Strike Shard",
            Self::CritDamage => "Critical Damage Shard",
            Self::Lethality => "Lethality Shard",
            Self::ArmorPen => "Armor Penetration Shard",
            Self::MagicPen => "Magic Penetration Shard",
            Self::Health => "Health Shard",
            Self::HealthAndSize => "Health and Size Shard",
            Self::Armor => "Armor Shard",
            Self::MagicResist => "Magic Resistance Shard",
            Self::MoveSpeed => "Move Speed Shard",
            Self::Omnivamp => "Omnivamp Shard",
            Self::HealShieldPower => "Heal & Shield Power Shard",
            Self::Tenacity => "Tenacity Shard",
            Self::Swiftness => "Swiftness Shard",
            Self::Might => "Might Shard",
            Self::Unbreakable => "Unbreakable Shard",
            Self::TwoRandom => "Two Random Shards",
            Self::Fortune => "Fortune Shard",
            Self::CarePackage => "Care Package",
            Self::Shardholder => "Shardholder Value Shard",
        }
    }

    pub fn short_stat(self) -> &'static str {
        match self {
            Self::AttackDamage => "AD",
            Self::AbilityPower => "AP",
            Self::AttackSpeed => "AS",
            Self::AbilityHaste => "Haste",
            Self::CritChance => "Crit",
            Self::CritDamage => "Crit Dmg",
            Self::Lethality => "Lethality",
            Self::ArmorPen => "Armor Pen",
            Self::MagicPen => "Magic Pen",
            Self::Health => "HP",
            Self::HealthAndSize => "%HP + Size",
            Self::Armor => "Armor",
            Self::MagicResist => "MR",
            Self::MoveSpeed => "Move Spd",
            Self::Omnivamp => "Omnivamp",
            Self::HealShieldPower => "H&S Power",
            Self::Tenacity => "Tenacity",
            Self::Swiftness => "AS + Haste",
            Self::Might => "AD + AP",
            Self::Unbreakable => "Armor + MR",
            Self::TwoRandom => "2x Random",
            Self::Fortune => "Gold+",
            Self::CarePackage => "Gold Burst",
            Self::Shardholder => "Shard Amp",
        }
    }

    /// Typical Silver/baseline magnitude for comparing rolled numbers (Gold/Prismatic roll higher).
    fn baseline_roll(self, percent: bool) -> Option<f64> {
        Some(match self {
            Self::AttackDamage => 22.0,
            Self::AbilityPower => 35.0,
            Self::AttackSpeed => 20.0,
            Self::AbilityHaste => 18.0,
            Self::CritChance => 20.0,
            Self::CritDamage => 35.0,
            Self::Lethality => 12.0,
            Self::ArmorPen => 18.0,
            Self::MagicPen => {
                if percent {
                    18.0
                } else {
                    12.0
                }
            }
            Self::Health => 260.0,
            Self::HealthAndSize => 25.0,
            Self::Armor => 20.0,
            Self::MagicResist => 20.0,
            Self::MoveSpeed => 10.0,
            Self::Omnivamp => 8.0,
            Self::HealShieldPower => 14.0,
            Self::Tenacity => 18.0,
            Self::Swiftness => 16.0,
            Self::Might => 20.0,
            Self::Unbreakable => 16.0,
            _ => return None,
        })
    }
}

/// Official title aliases (all normalized lowercase alphanumeric).
const SHARD_ALIASES: &[(&str, AnvilShard)] = &[
    ("attackdamageshard", AnvilShard::AttackDamage),
    ("abilitypowershard", AnvilShard::AbilityPower),
    ("attackspeedshard", AnvilShard::AttackSpeed),
    ("abilityhasteshard", AnvilShard::AbilityHaste),
    ("criticalstrikeshard", AnvilShard::CritChance),
    ("criticalshard", AnvilShard::CritChance),
    ("critchanceshard", AnvilShard::CritChance),
    ("criticaldamageshard", AnvilShard::CritDamage),
    ("critdamageshard", AnvilShard::CritDamage),
    ("lethalityshard", AnvilShard::Lethality),
    ("armorpenetrationshard", AnvilShard::ArmorPen),
    ("magicpenetrationshard", AnvilShard::MagicPen),
    ("healthshard", AnvilShard::Health),
    ("healthandsizeshard", AnvilShard::HealthAndSize),
    ("armorshard", AnvilShard::Armor),
    ("magicresistanceshard", AnvilShard::MagicResist),
    ("magicresistshard", AnvilShard::MagicResist),
    ("movespeedshard", AnvilShard::MoveSpeed),
    ("movementspeedshard", AnvilShard::MoveSpeed),
    ("omnivampshard", AnvilShard::Omnivamp),
    ("healandshieldpowershard", AnvilShard::HealShieldPower),
    ("healshieldpowershard", AnvilShard::HealShieldPower),
    ("tenacityshard", AnvilShard::Tenacity),
    ("swiftnessshard", AnvilShard::Swiftness),
    ("mightshard", AnvilShard::Might),
    ("unbreakableshard", AnvilShard::Unbreakable),
    ("tworandomshards", AnvilShard::TwoRandom),
    ("fortuneshard", AnvilShard::Fortune),
    ("carepackage", AnvilShard::CarePackage),
    ("shardholdervalueshard", AnvilShard::Shardholder),
];

/// A recognized Stat Anvil card plus its rolled numeric value (if OCR captured the tooltip line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnvilCard {
    pub shard: AnvilShard,
    /// Primary numeric roll read from the card tooltip (e.g. `35` for `+35 Attack Damage`).
    pub roll: Option<u16>,
    /// True when the rolled value had a `%` suffix (distinguishes Prismatic `% Magic Pen` from flat).
    pub percent: bool,
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Recognizes a Stat Anvil shard from OCR lines (trying single lines and adjacent joined pairs).
/// Returns `(AnvilCard, confidence)` when a known shard title matches cleanly.
pub fn recognize_lines(lines: &[String]) -> Option<(AnvilCard, f64)> {
    let joined = lines.windows(2).map(|pair| pair.join(" "));
    let mut best: Option<(AnvilShard, f64)> = None;
    for text in lines.iter().cloned().chain(joined) {
        if let Some((shard, score)) = recognize_title(&text)
            && best.is_none_or(|(_, prev)| score > prev)
        {
            best = Some((shard, score));
        }
    }
    let (shard, score) = best?;
    let (roll, percent) = parse_roll(lines);
    Some((
        AnvilCard {
            shard,
            roll,
            percent,
        },
        score,
    ))
}

fn recognize_title(text: &str) -> Option<(AnvilShard, f64)> {
    let norm = normalize(text);
    if norm.len() < 8 {
        return None;
    }
    // Exact match first, then unique prefix match for hover-clipped titles ("Attack Damage Sh").
    if let Some(&(_, shard)) = SHARD_ALIASES.iter().find(|&&(alias, _)| alias == norm) {
        return Some((shard, 1.0));
    }
    if norm.len() >= 11 {
        let mut prefix_hit: Option<AnvilShard> = None;
        let mut ambiguous = false;
        for &(alias, shard) in SHARD_ALIASES {
            if alias.starts_with(&norm) {
                match prefix_hit {
                    None => prefix_hit = Some(shard),
                    Some(prev) if prev == shard => {}
                    Some(_) => {
                        ambiguous = true;
                        break;
                    }
                }
            }
        }
        if let Some(shard) = prefix_hit
            && !ambiguous
        {
            return Some((shard, 0.95));
        }
    }
    let mut best: Option<(AnvilShard, f64)> = None;
    let mut runner_up = 0.0f64;
    for &(alias, shard) in SHARD_ALIASES {
        let score = normalized_levenshtein(&norm, alias);
        if best.is_none_or(|(_, prev)| score > prev) {
            if let Some((prev_shard, prev_score)) = best
                && prev_shard != shard
            {
                runner_up = runner_up.max(prev_score);
            }
            best = Some((shard, score));
        } else if best.is_some_and(|(best_shard, _)| best_shard != shard) {
            runner_up = runner_up.max(score);
        }
    }
    best.filter(|(_, score)| {
        (*score == 1.0 && runner_up < 1.0) || (*score >= 0.85 && *score - runner_up >= 0.08)
    })
}

/// Extracts the first `+N` / `+N%` or standalone leading `N` / `N%` stat roll from OCR tooltip
/// lines (e.g. `+35 Attack Damage`, `45`, `20 Ability`).
fn parse_roll(lines: &[String]) -> (Option<u16>, bool) {
    for line in lines {
        let bytes = line.as_bytes();
        for i in 0..bytes.len() {
            if bytes[i] == b'+' {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b' ' {
                    j += 1;
                }
                let start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start
                    && let Ok(val) = line[start..j].parse::<u16>()
                    && (1..=2000).contains(&val)
                {
                    let percent = bytes.get(j) == Some(&b'%');
                    return (Some(val), percent);
                }
            }
        }
    }
    // Fallback: Windows OCR often drops the leading `+` next to stat icons ("45", "20 Ability").
    for line in lines {
        let trimmed = line.trim_start();
        let bytes = trimmed.as_bytes();
        let mut j = 0;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > 0
            && (j == bytes.len() || bytes[j] == b'%' || bytes[j] == b' ')
            && let Ok(val) = trimmed[..j].parse::<u16>()
            && (1..=2000).contains(&val)
        {
            let percent = bytes.get(j) == Some(&b'%');
            return (Some(val), percent);
        }
    }
    (None, false)
}

/// Champion + live match context used to grade Stat Anvil shards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnvilLane {
    Ad,
    Ap,
    Tank,
    Hybrid,
}

#[derive(Clone, Copy, Debug)]
pub struct AnvilProfile {
    pub lane: AnvilLane,
    pub wants_crit: bool,
    pub crit_capped: bool,
    pub wants_as: bool,
    pub wants_lethality: bool,
    pub is_enchanter: bool,
    pub ap_to_ad: bool,
    pub ad_to_ap: bool,
    pub hp_stacker: bool,
    pub spell_crit: bool,
    pub dual_wield: bool,
    pub enemy_ap: usize,
    pub enemy_ad: usize,
    pub enemy_tanks: usize,
    pub early_game: bool,
    pub full_build: bool,
}

impl Default for AnvilProfile {
    fn default() -> Self {
        Self {
            lane: AnvilLane::Hybrid,
            wants_crit: false,
            crit_capped: false,
            wants_as: false,
            wants_lethality: false,
            is_enchanter: false,
            ap_to_ad: false,
            ad_to_ap: false,
            hp_stacker: false,
            spell_crit: false,
            dual_wield: false,
            enemy_ap: 0,
            enemy_ad: 0,
            enemy_tanks: 0,
            early_game: false,
            full_build: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredAnvil {
    pub grade: char,
    pub score: f64,
    pub reason: String,
    pub is_best: bool,
}

/// Grades one Stat Anvil card for the player's live champion, build, augments, and enemy team.
pub fn score_card(card: AnvilCard, p: &AnvilProfile) -> (f64, String) {
    let (base, mut reason): (f64, String) = match card.shard {
        AnvilShard::Shardholder => (110.0, "Huge anvil multiplier".into()),
        AnvilShard::AttackDamage => {
            if p.ad_to_ap {
                (92.0, "AD→AP (ADAPt)".into())
            } else {
                match p.lane {
                    AnvilLane::Ad => (88.0, "Core AD".into()),
                    AnvilLane::Hybrid => (74.0, "AD damage".into()),
                    AnvilLane::Tank => (46.0, "Low value on Tank".into()),
                    AnvilLane::Ap => (16.0, "Off-lane AD".into()),
                }
            }
        }
        AnvilShard::AbilityPower => {
            if p.ap_to_ad {
                (94.0, "AP→AD (escAPADe)".into())
            } else if p.is_enchanter {
                (82.0, "Scales heals & shields".into())
            } else {
                match p.lane {
                    AnvilLane::Ap => (88.0, "Core AP".into()),
                    AnvilLane::Hybrid => (76.0, "AP damage".into()),
                    AnvilLane::Tank => (42.0, "Low value on Tank".into()),
                    AnvilLane::Ad => (14.0, "Off-lane AP".into()),
                }
            }
        }
        AnvilShard::AttackSpeed => {
            if p.dual_wield {
                (96.0, "Synergy (Dual Wield)".into())
            } else if p.wants_as {
                (90.0, "Core Attack Speed".into())
            } else if p.lane == AnvilLane::Ad || p.lane == AnvilLane::Hybrid {
                (68.0, "DPS stat".into())
            } else {
                (22.0, "Low value".into())
            }
        }
        AnvilShard::AbilityHaste => {
            if p.is_enchanter {
                (90.0, "Core Haste".into())
            } else {
                match p.lane {
                    AnvilLane::Ap => (84.0, "Core Haste".into()),
                    AnvilLane::Tank => (80.0, "More CC & rotations".into()),
                    AnvilLane::Hybrid => (76.0, "Strong Haste".into()),
                    AnvilLane::Ad => {
                        if p.wants_as {
                            (64.0, "Utility Haste".into())
                        } else {
                            (80.0, "Core AD caster Haste".into())
                        }
                    }
                }
            }
        }
        AnvilShard::CritChance => {
            if p.crit_capped {
                (18.0, "Crit capped (100%)".into())
            } else if p.spell_crit {
                (94.0, "Spell crit (Jeweled)".into())
            } else if p.wants_crit {
                (86.0, "Core Crit".into())
            } else if p.lane == AnvilLane::Ad {
                (62.0, "Crit DPS".into())
            } else {
                (12.0, "Off-lane Crit".into())
            }
        }
        AnvilShard::CritDamage => {
            if p.spell_crit {
                (98.0, "Prismatic Spell Crit".into())
            } else if p.wants_crit {
                (96.0, "Prismatic Crit Dmg".into())
            } else if p.lane == AnvilLane::Ad {
                (60.0, "Needs crit items".into())
            } else {
                (10.0, "No crit scaling".into())
            }
        }
        AnvilShard::Lethality => {
            if p.lane == AnvilLane::Ap || p.lane == AnvilLane::Tank {
                (14.0, "Off-lane Lethality".into())
            } else if p.enemy_tanks >= 2 {
                (66.0, "Flat pen (vs tanks)".into())
            } else if p.wants_lethality {
                (90.0, "Core Lethality".into())
            } else {
                (76.0, "Strong vs squishies".into())
            }
        }
        AnvilShard::ArmorPen => {
            if p.lane == AnvilLane::Ap || p.lane == AnvilLane::Tank {
                (16.0, "Off-lane Armor Pen".into())
            } else if p.enemy_tanks >= 2 || p.enemy_ad >= 3 {
                (96.0, format!("Shreds tanks ({})", p.enemy_tanks.max(1)))
            } else {
                (88.0, "Prismatic % Armor Pen".into())
            }
        }
        AnvilShard::MagicPen => {
            if p.lane == AnvilLane::Ad && !p.ad_to_ap {
                (16.0, "Off-lane Magic Pen".into())
            } else if p.lane == AnvilLane::Tank {
                (38.0, "Low value on Tank".into())
            } else if card.percent {
                if p.enemy_tanks >= 2 {
                    (
                        96.0,
                        format!("Prismatic % Pen (vs {} tanks)", p.enemy_tanks),
                    )
                } else {
                    (92.0, "Prismatic % Magic Pen".into())
                }
            } else if p.enemy_tanks >= 2 {
                (72.0, "Flat Magic Pen".into())
            } else {
                (86.0, "Core Magic Pen".into())
            }
        }
        AnvilShard::Health => {
            if p.hp_stacker {
                (92.0, "Core HP stacking".into())
            } else if p.lane == AnvilLane::Tank {
                (86.0, "Core Tank HP".into())
            } else {
                (58.0, "Survivability".into())
            }
        }
        AnvilShard::HealthAndSize => {
            if p.hp_stacker || p.lane == AnvilLane::Tank {
                (98.0, "Prismatic %HP Tank".into())
            } else {
                (52.0, "Bigger hitbox on carry".into())
            }
        }
        AnvilShard::Armor => {
            let mut s = if p.lane == AnvilLane::Tank {
                82.0
            } else {
                52.0
            };
            let r = if p.enemy_ad >= 3 {
                s += 22.0;
                format!("Vs {} AD", p.enemy_ad)
            } else if p.lane == AnvilLane::Tank {
                "Core Armor".into()
            } else {
                "Defensive Armor".into()
            };
            (s, r)
        }
        AnvilShard::MagicResist => {
            let mut s = if p.lane == AnvilLane::Tank {
                82.0
            } else {
                52.0
            };
            let r = if p.enemy_ap >= 3 {
                s += 22.0;
                format!("Vs {} AP", p.enemy_ap)
            } else if p.lane == AnvilLane::Tank {
                "Core MR".into()
            } else {
                "Defensive MR".into()
            };
            (s, r)
        }
        AnvilShard::MoveSpeed => (74.0, "Kiting & dodging".into()),
        AnvilShard::Omnivamp => {
            if p.lane == AnvilLane::Tank || p.is_enchanter {
                (54.0, "Light sustain".into())
            } else {
                (80.0, "ARAM sustain".into())
            }
        }
        AnvilShard::HealShieldPower => {
            if p.is_enchanter {
                (94.0, "Core Enchanter stat".into())
            } else if p.lane == AnvilLane::Tank {
                (44.0, "Self-heal only".into())
            } else {
                (16.0, "Enchanter stat".into())
            }
        }
        AnvilShard::Tenacity => {
            if p.lane == AnvilLane::Tank {
                (78.0, "Frontline Tenacity".into())
            } else {
                (62.0, "Anti-CC".into())
            }
        }
        AnvilShard::Swiftness => {
            if p.dual_wield || p.wants_as {
                (90.0, "Core AS + Haste".into())
            } else if p.lane == AnvilLane::Ap || p.is_enchanter {
                (70.0, "Haste + AS".into())
            } else {
                (76.0, "Strong dual stat".into())
            }
        }
        AnvilShard::Might => {
            if p.ap_to_ad {
                (98.0, "Double-dips escAPADe".into())
            } else if p.ad_to_ap {
                (98.0, "Double-dips ADAPt".into())
            } else if p.lane == AnvilLane::Hybrid {
                (90.0, "Core Hybrid AD + AP".into())
            } else if p.lane == AnvilLane::Ad || p.lane == AnvilLane::Ap {
                (74.0, "Half off-lane stat".into())
            } else {
                (40.0, "Low value on Tank".into())
            }
        }
        AnvilShard::Unbreakable => {
            if p.lane == AnvilLane::Tank {
                (92.0, "Core Armor + MR".into())
            } else if p.enemy_ap >= 3 || p.enemy_ad >= 3 {
                (76.0, "Dual resists".into())
            } else {
                (64.0, "Survivability".into())
            }
        }
        AnvilShard::TwoRandom => {
            if p.ap_to_ad || p.ad_to_ap || p.lane == AnvilLane::Hybrid || p.lane == AnvilLane::Tank
            {
                (84.0, "2x shards (high flex)".into())
            } else {
                (70.0, "2x shards (RNG)".into())
            }
        }
        AnvilShard::Fortune => {
            if p.full_build {
                (28.0, "Late (full build)".into())
            } else if p.early_game {
                (96.0, "Prismatic Gold snowballs".into())
            } else {
                (82.0, "Extra gold income".into())
            }
        }
        AnvilShard::CarePackage => {
            if p.full_build {
                (24.0, "Late (full build)".into())
            } else {
                (74.0, "Instant gold burst".into())
            }
        }
    };

    // Scale by rolled stat magnitude when OCR captured a number (rewards Gold/Prismatic high-rolls
    // over weak Silver rolls, without ever rescuing a dead off-lane stat).
    let mut score = base;
    if base >= 45.0
        && let (Some(roll), Some(baseline)) = (card.roll, card.shard.baseline_roll(card.percent))
    {
        let ratio = (roll as f64 / baseline).clamp(0.70, 1.85);
        score += (ratio - 1.0) * 18.0;
        let suffix = if card.percent { "%" } else { "" };
        reason = format!("+{roll}{suffix} {}  ·  {reason}", card.shard.short_stat());
    } else {
        reason = format!("{}  ·  {reason}", card.shard.short_stat());
    }
    (score, reason)
}

fn grade_for(score: f64) -> char {
    if score >= 88.0 {
        'S'
    } else if score >= 76.0 {
        'A'
    } else if score >= 62.0 {
        'B'
    } else if score >= 44.0 {
        'C'
    } else {
        'D'
    }
}

/// Evaluates an Anvil offer, returning a `ScoredAnvil` per slot and marking the best slot.
pub fn evaluate_offer(
    cards: &[Option<AnvilCard>],
    profile: &AnvilProfile,
) -> Vec<Option<ScoredAnvil>> {
    let mut scored: Vec<Option<ScoredAnvil>> = cards
        .iter()
        .map(|slot| {
            let card = (*slot)?;
            let (score, reason) = score_card(card, profile);
            Some(ScoredAnvil {
                grade: grade_for(score),
                score,
                reason,
                is_best: false,
            })
        })
        .collect();
    let best_idx = scored
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s.as_ref()?.score)))
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(i, _)| i);
    if let Some(i) = best_idx
        && let Some(best) = scored[i].as_mut()
        && best.score >= 55.0
    {
        best.is_best = true;
    }
    scored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_official_anvil_titles_and_rolled_stats() {
        let lines = vec![
            "Attack Damage Shard".to_string(),
            "+35 Attack Damage".to_string(),
        ];
        let (card, score) = recognize_lines(&lines).unwrap();
        assert_eq!(card.shard, AnvilShard::AttackDamage);
        assert_eq!(card.roll, Some(35));
        assert!(!card.percent);
        assert_eq!(score, 1.0);

        let pris_pen = vec![
            "Magic Penetration Shard".to_string(),
            "+18% Magic Penetration".to_string(),
        ];
        let (card, _) = recognize_lines(&pris_pen).unwrap();
        assert_eq!(card.shard, AnvilShard::MagicPen);
        assert_eq!(card.roll, Some(18));
        assert!(card.percent);

        // Fuzzy OCR resilience on split/clipped lines & bare numbers without leading '+'.
        let split = vec!["Heal & Shield".to_string(), "Power Shard".to_string()];
        let (card, _) = recognize_lines(&split).unwrap();
        assert_eq!(card.shard, AnvilShard::HealShieldPower);

        let clipped = vec!["Attack Damage Sh".to_string(), "35".to_string()];
        let (card, _) = recognize_lines(&clipped).unwrap();
        assert_eq!(card.shard, AnvilShard::AttackDamage);
        assert_eq!(card.roll, Some(35));

        // Random text is rejected.
        assert!(recognize_lines(&["Gain Move Sp".to_string(), "ward.".to_string()]).is_none());
    }

    #[test]
    fn scores_crit_cap_escapade_and_enemy_threats_accurately() {
        // Crit-capped ADC: Crit Chance drops to D while Crit Damage is S BEST.
        let adc = AnvilProfile {
            lane: AnvilLane::Ad,
            wants_crit: true,
            crit_capped: true,
            wants_as: true,
            ..Default::default()
        };
        let offer = [
            Some(AnvilCard {
                shard: AnvilShard::CritChance,
                roll: Some(25),
                percent: true,
            }),
            Some(AnvilCard {
                shard: AnvilShard::CritDamage,
                roll: Some(40),
                percent: true,
            }),
            Some(AnvilCard {
                shard: AnvilShard::AbilityPower,
                roll: Some(40),
                percent: false,
            }),
        ];
        let res = evaluate_offer(&offer, &adc);
        assert_eq!(res[0].as_ref().unwrap().grade, 'D');
        assert!(res[0].as_ref().unwrap().reason.contains("Crit capped"));
        assert_eq!(res[1].as_ref().unwrap().grade, 'S');
        assert!(res[1].as_ref().unwrap().is_best);
        assert_eq!(res[2].as_ref().unwrap().grade, 'D');

        // escAPADe: Might Shard (AD + AP) double-dips into S BEST!
        let escapade = AnvilProfile {
            lane: AnvilLane::Ad,
            ap_to_ad: true,
            ..Default::default()
        };
        let (might_score, might_reason) = score_card(
            AnvilCard {
                shard: AnvilShard::Might,
                roll: None,
                percent: false,
            },
            &escapade,
        );
        assert!(might_score >= 95.0, "{might_score}");
        assert!(might_reason.contains("escAPADe"), "{might_reason}");

        // High-rolled Gold AD beats low-rolled Silver AD.
        let (silver, _) = score_card(
            AnvilCard {
                shard: AnvilShard::AttackDamage,
                roll: Some(18),
                percent: false,
            },
            &adc,
        );
        let (gold, _) = score_card(
            AnvilCard {
                shard: AnvilShard::AttackDamage,
                roll: Some(40),
                percent: false,
            },
            &adc,
        );
        assert!(gold > silver + 10.0, "gold={gold} silver={silver}");
    }
}
