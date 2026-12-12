use crate::anvils::AnvilLane;

/// Standard Q/W/E max priority (indices: 0=Q, 1=W, 2=E).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    QWE,
    QEW,
    WQE,
    WEQ,
    EQW,
    EWQ,
    /// Aphelios levels stats instead of Q/W/E ranks.
    Aphelios,
    /// Udyr levels Q/W/E/R stances up to rank 6 without a lvl 6/11/16 ult gate.
    UdyrApTank,
    UdyrAd,
}

impl Order {
    pub fn label(self) -> &'static str {
        match self {
            Self::QWE => "Q > W > E",
            Self::QEW => "Q > E > W",
            Self::WQE => "W > Q > E",
            Self::WEQ => "W > E > Q",
            Self::EQW => "E > Q > W",
            Self::EWQ => "E > W > Q",
            Self::Aphelios => "AD > AS > Lethality",
            Self::UdyrApTank => "R > W > E",
            Self::UdyrAd => "Q > E > W",
        }
    }

    fn priority(self) -> [usize; 3] {
        match self {
            Self::QWE => [0, 1, 2],
            Self::QEW => [0, 2, 1],
            Self::WQE => [1, 0, 2],
            Self::WEQ => [1, 2, 0],
            Self::EQW => [2, 0, 1],
            Self::EWQ => [2, 1, 0],
            Self::UdyrApTank => [3, 1, 2],
            Self::UdyrAd => [0, 2, 1],
            Self::Aphelios => [0, 1, 2],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillAdvice {
    /// Human-readable max order, e.g. `"Q > E > W"`.
    pub order: &'static str,
    /// Recommended next key to level up (`'Q'`, `'W'`, `'E'`, `'R'`), if applicable.
    pub next: Option<char>,
    /// True when `activePlayer` currently has an unspent skill point (`spent < level`).
    pub unspent: bool,
}

const KEYS: [char; 4] = ['Q', 'W', 'E', 'R'];

/// Champions that start with rank 1 in R for free at level 1 (so total spent basic+R = level + 1).
fn free_level_one_r(champion: &str) -> bool {
    matches!(champion, "elise" | "jayce" | "karma" | "nidalee")
}

/// ARAM skill max order for all 173 champions in the bundled dataset, with lane-aware overrides
/// for dual-build champions (e.g. AP vs AD Malphite, Miss Fortune, Kai'Sa, Kog'Maw, Nasus, Shyvana).
pub fn skill_order(champion: &str, lane: AnvilLane) -> Option<Order> {
    use AnvilLane::*;
    use Order::*;

    // Lane-specific overrides for dual-build ARAM champions.
    match (champion, lane) {
        ("aphelios", _) => return Some(Aphelios),
        ("udyr", Ad) => return Some(UdyrAd),
        ("udyr", _) => return Some(UdyrApTank),
        ("malphite", Ap) => return Some(QEW),
        ("malphite", _) => return Some(EWQ),
        ("missfortune", Ap) => return Some(EQW),
        ("missfortune", _) => return Some(QWE),
        ("kogmaw", Ap) => return Some(EQW),
        ("kogmaw", _) => return Some(WQE),
        ("kaisa", Ap) => return Some(WQE),
        ("kaisa", _) => return Some(QEW),
        ("nasus", Ap) => return Some(EQW),
        ("nasus", _) => return Some(QWE),
        ("shyvana", Ap) => return Some(EWQ),
        ("shyvana", _) => return Some(QWE),
        ("twitch", Ap) => return Some(EWQ),
        ("twitch", _) => return Some(EQW),
        ("shaco", Ap) => return Some(WQE),
        ("shaco", _) => return Some(EQW),
        ("maokai", Ap) => return Some(EQW),
        ("maokai", _) => return Some(QWE),
        ("lucian", Ap) => return Some(WQE),
        ("lucian", _) => return Some(QEW),
        ("varus", Ap) => return Some(WQE),
        ("varus", _) => return Some(QWE),
        ("jarvaniv", Ap) => return Some(EQW),
        ("jarvaniv", _) => return Some(QEW),
        ("blitzcrank", Ap) => return Some(QEW),
        ("blitzcrank", _) => return Some(QWE),
        ("nunu", Ap) => return Some(WQE),
        ("nunu", _) => return Some(QWE),
        ("trundle", _) => return Some(QWE),
        _ => {}
    }

    // Complete 173-champion ARAM default skill max order table.
    Some(match champion {
        "aatrox" => QEW,
        "ahri" => QWE,
        "akali" => QEW,
        "akshan" => QEW,
        "alistar" => QWE,
        "ambessa" => QEW,
        "amumu" => EQW,
        "anivia" => EQW,
        "annie" => QWE,
        "ashe" => WQE,
        "aurelionsol" => QEW,
        "aurora" => QEW,
        "azir" => QWE,
        "bard" => QWE,
        "belveth" => QEW,
        "brand" => WQE,
        "braum" => QEW,
        "briar" => WQE,
        "caitlyn" => QWE,
        "camille" => QEW,
        "cassiopeia" => EQW,
        "chogath" => QWE,
        "corki" => QEW,
        "darius" => QEW,
        "diana" => QWE,
        "draven" => QWE,
        "drmundo" => QEW,
        "ekko" => QEW,
        "elise" => QWE,
        "evelynn" => QEW,
        "ezreal" => QEW,
        "fiddlesticks" => WQE,
        "fiora" => QEW,
        "fizz" => EQW,
        "galio" => QWE,
        "gangplank" => QEW,
        "garen" => EQW,
        "gnar" => QWE,
        "gragas" => QEW,
        "graves" => QEW,
        "gwen" => QEW,
        "hecarim" => QEW,
        "heimerdinger" => WQE,
        "hwei" => QEW,
        "illaoi" => QEW,
        "irelia" => QEW,
        "ivern" => EQW,
        "janna" => EQW,
        "jax" => WQE,
        "jayce" => QWE,
        "jhin" => QWE,
        "jinx" => QWE,
        "kalista" => EQW,
        "karma" => QEW,
        "karthus" => QEW,
        "kassadin" => EQW,
        "katarina" => QEW,
        "kayle" => EQW,
        "kayn" => QWE,
        "kennen" => QWE,
        "khazix" => QWE,
        "kindred" => QWE,
        "kled" => QWE,
        "ksante" => QWE,
        "leblanc" => WQE,
        "leesin" => QWE,
        "leona" => WQE,
        "lillia" => QWE,
        "lissandra" => QWE,
        "locke" => QWE,
        "lulu" => EQW,
        "lux" => EQW,
        "malzahar" => EQW,
        "masteryi" => QEW,
        "mel" => QEW,
        "milio" => EQW,
        "monkeyking" => QEW,
        "mordekaiser" => QEW,
        "morgana" => WQE,
        "naafiri" => QEW,
        "nami" => WEQ,
        "nautilus" => WQE,
        "neeko" => QEW,
        "nidalee" => QEW,
        "nilah" => QEW,
        "nocturne" => QEW,
        "olaf" => QEW,
        "orianna" => QWE,
        "ornn" => WQE,
        "pantheon" => QEW,
        "poppy" => QEW,
        "pyke" => QEW,
        "qiyana" => QEW,
        "quinn" => QWE,
        "rakan" => WQE,
        "rammus" => QWE,
        "reksai" => QEW,
        "rell" => WQE,
        "renata" => EQW,
        "renekton" => QEW,
        "rengar" => QWE,
        "riven" => QEW,
        "rumble" => QEW,
        "ryze" => QEW,
        "samira" => QEW,
        "sejuani" => WQE,
        "senna" => QWE,
        "seraphine" => QEW,
        "sett" => WQE,
        "shen" => QEW,
        "singed" => QEW,
        "sion" => QWE,
        "sivir" => QWE,
        "skarner" => QWE,
        "smolder" => QWE,
        "sona" => QWE,
        "soraka" => WQE,
        "swain" => QEW,
        "sylas" => WQE,
        "syndra" => QEW,
        "tahmkench" => QEW,
        "taliyah" => QEW,
        "talon" => WQE,
        "taric" => EWQ,
        "teemo" => EQW,
        "thresh" => QEW,
        "tristana" => EQW,
        "tryndamere" => QEW,
        "twistedfate" => QWE,
        "urgot" => WQE,
        "vayne" => WQE,
        "veigar" => QWE,
        "velkoz" => QWE,
        "vex" => QEW,
        "vi" => QEW,
        "viego" => QEW,
        "viktor" => EQW,
        "vladimir" => QEW,
        "volibear" => WQE,
        "warwick" => QWE,
        "xayah" => EQW,
        "xerath" => QWE,
        "xinzhao" => WQE,
        "yasuo" => QEW,
        "yone" => QEW,
        "yorick" => QEW,
        "yunara" => QEW,
        "yuumi" => EQW,
        "zaahen" => QEW,
        "zac" => EQW,
        "zed" => QEW,
        "zeri" => QEW,
        "ziggs" => QEW,
        "zilean" => QWE,
        "zoe" => QEW,
        "zyra" => EQW,
        _ => return None,
    })
}

/// Computes the skill max order AND the exact next key (`Q`/`W`/`E`/`R`) to level up based on
/// the player's live champion level (`1..=18`) and current `[Q, W, E, R]` ability ranks.
pub fn advice(champion: &str, lane: AnvilLane, level: u8, ranks: [u8; 4]) -> Option<SkillAdvice> {
    let order = skill_order(champion, lane)?;
    if level == 0 || level > 18 {
        return Some(SkillAdvice {
            order: order.label(),
            next: None,
            unspent: false,
        });
    }
    if order == Order::Aphelios {
        let spent = ranks[0].saturating_add(ranks[1]).saturating_add(ranks[2]);
        return Some(SkillAdvice {
            order: order.label(),
            next: None,
            unspent: spent < level,
        });
    }

    let total_ranks: u8 = ranks.iter().copied().fold(0u8, u8::saturating_add);
    let expected_ranks = if free_level_one_r(champion) {
        level.saturating_add(1)
    } else {
        level
    };
    let unspent = total_ranks < expected_ranks;
    let next_level = (total_ranks + 1).min(18);
    // Use current `level` when the player already has an unspent point; otherwise preview what to
    // click on the upcoming level-up.
    let eval_level = if unspent { level } else { next_level };

    if matches!(order, Order::UdyrApTank | Order::UdyrAd) {
        let next = order
            .priority()
            .into_iter()
            .chain(0..4)
            .find(|&slot| ranks[slot] < 6 && ranks[slot] < ((eval_level + 1) / 2).min(6))
            .map(|slot| KEYS[slot]);
        return Some(SkillAdvice {
            order: order.label(),
            next,
            unspent,
        });
    }

    let free_r = free_level_one_r(champion);
    let max_basic = if champion == "jayce" { 6 } else { 5 };
    let basic_cap = ((eval_level + 1) / 2).min(max_basic);

    // 1. Ultimate (R) at 6 / 11 / 16 (except champions with free lvl-1 R whose R caps at 4).
    let r_target = if free_r {
        if eval_level >= 16 {
            4
        } else if eval_level >= 11 {
            3
        } else if eval_level >= 6 {
            2
        } else {
            1
        }
    } else if eval_level >= 16 {
        3
    } else if eval_level >= 11 {
        2
    } else if eval_level >= 6 {
        1
    } else {
        0
    };
    if ranks[3] < r_target {
        return Some(SkillAdvice {
            order: order.label(),
            next: Some('R'),
            unspent,
        });
    }

    // 2. Get 1 point in every basic ability (Q, W, E) first (ARAM starts at level 3).
    let prio = order.priority();
    if let Some(&missing) = prio.iter().find(|&&slot| ranks[slot] == 0) {
        return Some(SkillAdvice {
            order: order.label(),
            next: Some(KEYS[missing]),
            unspent,
        });
    }

    // 3. Follow max priority respecting the per-level rank cap.
    let next = prio
        .into_iter()
        .find(|&slot| ranks[slot] < basic_cap)
        .map(|slot| KEYS[slot]);

    Some(SkillAdvice {
        order: order.label(),
        next,
        unspent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_champion_has_a_skill_order() {
        let data = crate::tiers::Dataset::load();
        for id in data.champions.keys() {
            assert!(
                skill_order(id, AnvilLane::Hybrid).is_some(),
                "missing skill order for champion {id}"
            );
        }
    }

    #[test]
    fn lane_overrides_flip_dual_build_skill_orders() {
        assert_eq!(
            skill_order("malphite", AnvilLane::Ap).unwrap().label(),
            "Q > E > W"
        );
        assert_eq!(
            skill_order("malphite", AnvilLane::Tank).unwrap().label(),
            "E > W > Q"
        );
        assert_eq!(
            skill_order("missfortune", AnvilLane::Ap).unwrap().label(),
            "E > Q > W"
        );
        assert_eq!(
            skill_order("missfortune", AnvilLane::Ad).unwrap().label(),
            "Q > W > E"
        );
        assert_eq!(
            skill_order("kaisa", AnvilLane::Ap).unwrap().label(),
            "W > Q > E"
        );
        assert_eq!(
            skill_order("kaisa", AnvilLane::Ad).unwrap().label(),
            "Q > E > W"
        );
    }

    #[test]
    fn live_level_up_respects_r_gates_aram_start_and_rank_caps() {
        // ARAM level 3 start with 0 points spent on Ashe (W > Q > E): take W, then Q, then E.
        let a = advice("ashe", AnvilLane::Ad, 3, [0, 0, 0, 0]).unwrap();
        assert_eq!(a.next, Some('W'));
        assert!(a.unspent);

        let b = advice("ashe", AnvilLane::Ad, 3, [0, 1, 0, 0]).unwrap();
        assert_eq!(b.next, Some('Q'));
        assert!(b.unspent);

        // Level 6 with 5 points spent: R takes priority immediately.
        let c = advice("ashe", AnvilLane::Ad, 6, [1, 3, 1, 0]).unwrap();
        assert_eq!(c.next, Some('R'));
        assert!(c.unspent);

        // Level 7 after taking R: W can now go to rank 4 ((7+1)/2 = 4).
        let d = advice("ashe", AnvilLane::Ad, 7, [1, 3, 1, 1]).unwrap();
        assert_eq!(d.next, Some('W'));
        assert!(d.unspent);

        // Level 6 with all 6 points already spent: unspent=false, previews level 7 (W).
        let e = advice("ashe", AnvilLane::Ad, 6, [1, 3, 1, 1]).unwrap();
        assert!(!e.unspent);
        assert_eq!(e.next, Some('W'));
    }
}
