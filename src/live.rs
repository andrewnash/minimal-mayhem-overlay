use serde::Deserialize;
use std::{ffi::c_void, ptr};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{PCWSTR, w},
};

use crate::{
    builds::{Enemy, Loadout},
    tiers::Dataset,
};

/// Result of one [`LiveClient::poll`].
#[derive(Debug, PartialEq)]
pub enum PollSnapshot<'a> {
    /// The Live Client response is byte-identical to the previous successful one.
    Unchanged,
    /// A fresh snapshot of the local player's champion and loadout.
    Updated(&'a str, Loadout),
    /// No game is reachable, or the local player could not be identified.
    NoGame,
}

/// Live Client Data API poller that keeps its WinHTTP session and connection open between polls.
#[derive(Default)]
pub struct LiveClient {
    // Declared before `session` so the connection closes first.
    connection: Option<Handle>,
    session: Option<Handle>,
    last_raw: Vec<u8>,
    last_state: Option<(String, Loadout)>,
}

impl LiveClient {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fetch the game state, skipping UI updates when neither the raw response nor build-relevant
    /// game state changed (e.g. only `gameTime` or `currentGold` ticked).
    pub fn poll<'a>(&mut self, data: &'a Dataset) -> PollSnapshot<'a> {
        match self.fetch() {
            Some(raw) => self.ingest(data, raw),
            None => {
                self.last_raw.clear();
                self.last_state = None;
                PollSnapshot::NoGame
            }
        }
    }

    /// True when the last successful snapshot was inside a shop window (dead or opening 45s),
    /// used by the live-poller thread to switch to a faster 500 ms cadence.
    pub fn in_shop_window(&self) -> bool {
        self.last_state
            .as_ref()
            .is_some_and(|(_, loadout)| loadout.in_shop_window())
    }

    /// Forget the previous response so the next poll parses afresh.
    pub fn reset(&mut self) {
        self.last_raw.clear();
        self.last_state = None;
    }

    fn ingest<'a>(&mut self, data: &'a Dataset, raw: Vec<u8>) -> PollSnapshot<'a> {
        if !self.last_raw.is_empty() && raw == self.last_raw {
            return PollSnapshot::Unchanged;
        }
        match snapshot_from_response(data, &raw) {
            Some((champion, loadout)) => {
                self.last_raw = raw;
                let unchanged = self.last_state.as_ref().is_some_and(|(prev_champ, prev)| {
                    prev_champ == champion
                        && prev.same_build_inputs(&loadout)
                        && prev.in_shop_window() == loadout.in_shop_window()
                        && (prev.game_time > 0.0) == (loadout.game_time > 0.0)
                });
                self.last_state = Some((champion.to_string(), loadout.clone()));
                if unchanged {
                    PollSnapshot::Unchanged
                } else {
                    PollSnapshot::Updated(champion, loadout)
                }
            }
            None => {
                self.last_raw.clear();
                self.last_state = None;
                PollSnapshot::NoGame
            }
        }
    }

    fn drop_handles(&mut self) {
        self.connection = None;
        self.session = None;
    }

    fn ensure_connection(&mut self) -> Option<&Handle> {
        if self.connection.is_none() {
            let null = PCWSTR::null();
            unsafe {
                let session = Handle::new(WinHttpOpen(
                    w!("Minimal Mayhem Overlay"),
                    WINHTTP_ACCESS_TYPE_NO_PROXY,
                    null,
                    null,
                    0,
                ))?;
                WinHttpSetTimeouts(session.0, 250, 250, 250, 250).ok()?;
                let connection = Handle::new(WinHttpConnect(session.0, w!("127.0.0.1"), 2999, 0))?;
                self.session = Some(session);
                self.connection = Some(connection);
            }
        }
        self.connection.as_ref()
    }

    /// The response body, or `None` when no game answers (including a non-200 status).
    fn fetch(&mut self) -> Option<Vec<u8>> {
        let reused = self.connection.is_some();
        match request(self.ensure_connection()?) {
            Ok(body) => body,
            Err(()) => {
                self.drop_handles();
                if !reused {
                    return None;
                }
                // The kept-alive connection may have gone stale: retry once on a fresh one.
                match request(self.ensure_connection()?) {
                    Ok(body) => body,
                    Err(()) => {
                        self.drop_handles();
                        None
                    }
                }
            }
        }
    }
}

fn snapshot_from_response<'a>(data: &'a Dataset, response: &[u8]) -> Option<(&'a str, Loadout)> {
    let game: Game = serde_json::from_slice(response).ok()?;
    let active = &game.active_player;
    let active_id = active.riot_id.as_deref().filter(|id| !id.is_empty());
    let player = active_id
        .and_then(|id| {
            game.all_players
                .iter()
                .find(|player| player.riot_id.as_deref() == Some(id))
        })
        .or_else(|| {
            let name = active
                .summoner_name
                .as_deref()
                .filter(|name| !name.is_empty())?;
            game.all_players.iter().find(|player| {
                let player_id = player.riot_id.as_deref().filter(|id| !id.is_empty());
                (active_id.is_none() || player_id.is_none())
                    && player.summoner_name.as_deref() == Some(name)
            })
        })?;

    let champion = champion_key(data, player)?;
    let enemies = game
        .all_players
        .iter()
        .filter(|other| other.team.is_some() && player.team.is_some() && other.team != player.team)
        .filter_map(|other| {
            Some(Enemy {
                champion: champion_key(data, other)?.to_string(),
                items: other.items.iter().map(|item| item.item_id).collect(),
            })
        })
        .collect();
    let items = player.items.iter().map(|item| item.item_id).collect();
    Some((
        champion,
        Loadout {
            items,
            enemies,
            is_dead: player.is_dead,
            game_time: game.game_data.game_time,
            current_gold: active.current_gold,
            ability_power: active.champion_stats.ability_power,
            attack_damage: active.champion_stats.attack_damage,
            level: active.level,
            skill_levels: [
                active.abilities.q.ability_level,
                active.abilities.w.ability_level,
                active.abilities.e.ability_level,
                active.abilities.r.ability_level,
            ],
        },
    ))
}

fn champion_key<'a>(data: &'a Dataset, player: &Player) -> Option<&'a str> {
    let raw_key = player
        .raw_champion_name
        .as_deref()
        .and_then(|name| name.strip_prefix("game_character_displayname_"))
        .map(str::to_ascii_lowercase);
    raw_key
        .as_deref()
        .and_then(|key| data.champions.get_key_value(key))
        .or_else(|| {
            let name = player.champion_name.as_deref()?;
            data.champions
                .iter()
                .find(|(_, entry)| entry.name.eq_ignore_ascii_case(name))
        })
        .map(|(key, _)| key.as_str())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Game {
    active_player: Player,
    all_players: Vec<Player>,
    #[serde(default)]
    game_data: GameData,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct GameData {
    #[serde(default)]
    game_time: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    riot_id: Option<String>,
    summoner_name: Option<String>,
    champion_name: Option<String>,
    raw_champion_name: Option<String>,
    team: Option<String>,
    #[serde(default)]
    items: Vec<LiveItem>,
    #[serde(default)]
    is_dead: bool,
    #[serde(default)]
    current_gold: f64,
    #[serde(default)]
    champion_stats: ChampionStats,
    #[serde(default)]
    level: u8,
    #[serde(default)]
    abilities: Abilities,
}

#[derive(Deserialize, Default)]
struct Abilities {
    #[serde(rename = "Q", default)]
    q: AbilityRank,
    #[serde(rename = "W", default)]
    w: AbilityRank,
    #[serde(rename = "E", default)]
    e: AbilityRank,
    #[serde(rename = "R", default)]
    r: AbilityRank,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AbilityRank {
    #[serde(default)]
    ability_level: u8,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ChampionStats {
    #[serde(default)]
    ability_power: f64,
    #[serde(default)]
    attack_damage: f64,
}

#[derive(Deserialize)]
struct LiveItem {
    #[serde(rename = "itemID")]
    item_id: u32,
}

struct Handle(*mut c_void);

// WinHTTP handles are thread-safe; a `LiveClient` is only ever used by one thread at a time.
unsafe impl Send for Handle {}

impl Handle {
    fn new(raw: *mut c_void) -> Option<Self> {
        (!raw.is_null()).then(|| Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// One GET on an open connection. `Err` means the transport failed (worth reconnecting);
/// `Ok(None)` means the server answered without a usable game state.
fn request(connection: &Handle) -> Result<Option<Vec<u8>>, ()> {
    let null = PCWSTR::null();
    unsafe {
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            w!("/liveclientdata/allgamedata"),
            null,
            null,
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))
        .ok_or(())?;
        // League uses a self-signed cert. Keep the exception on this one loopback request.
        let local_cert = SECURITY_FLAG_IGNORE_UNKNOWN_CA | SECURITY_FLAG_IGNORE_CERT_CN_INVALID;
        let disabled =
            WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled.to_ne_bytes()),
        )
        .map_err(|_| ())?;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_SECURITY_FLAGS,
            Some(&local_cert.to_ne_bytes()),
        )
        .map_err(|_| ())?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| ())?;
        WinHttpReceiveResponse(request.0, ptr::null_mut()).map_err(|_| ())?;
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null,
            Some(ptr::from_mut(&mut status).cast()),
            &mut size,
            ptr::null_mut(),
        )
        .map_err(|_| ())?;
        if status != 200 {
            return Ok(None);
        }
        let mut body = Vec::new();
        let mut buffer = [0; 8192];
        while body.len() < 1024 * 1024 {
            let mut read = 0;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
            .map_err(|_| ())?;
            if read == 0 {
                return Ok(Some(body));
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_local_players_champion_using_riot_id() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let response = br#"{
            "activePlayer":{"riotId":"Local#NA1","summonerName":"Local"},
            "allPlayers":[
                {"summonerName":"Local","rawChampionName":"game_character_displayname_Ashe"},
                {"riotId":"Other#NA1","summonerName":"Local","rawChampionName":"game_character_displayname_Gwen"},
                {"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Lucian","team":"ORDER",
                 "items":[{"itemID":123430,"displayName":"Rite of Ruin"},{"itemID":3006}]},
                {"riotId":"Enemy#NA1","rawChampionName":"game_character_displayname_Lux","team":"CHAOS",
                 "items":[{"itemID":6655}]}
            ]
        }"#;
        let (champion, loadout) = snapshot_from_response(&data, response).unwrap();
        assert_eq!(champion, "lucian");
        assert_eq!(loadout.items, [123430, 3006]);
        assert_eq!(
            loadout.enemies,
            [Enemy {
                champion: "lux".to_string(),
                items: vec![6655],
            }]
        );
        assert!(snapshot_from_response(&data, b"{}").is_none());
    }

    #[test]
    fn supports_legacy_identity_and_champion_display_name() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let response = br#"{
            "activePlayer":{"summonerName":"Local"},
            "allPlayers":[{"summonerName":"Local","championName":"Wukong"}]
        }"#;
        let (champion, loadout) = snapshot_from_response(&data, response).unwrap();
        assert_eq!(champion, "monkeyking");
        assert!(loadout.items.is_empty() && loadout.enemies.is_empty());
    }

    #[test]
    fn parses_live_game_state() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let response = br#"{
            "activePlayer":{"riotId":"Local#NA1","currentGold":1234.5},
            "gameData":{"gameTime":61.25},
            "allPlayers":[
                {"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Lucian","team":"ORDER","isDead":true},
                {"riotId":"Enemy#NA1","rawChampionName":"game_character_displayname_Lux","team":"CHAOS","isDead":false}
            ]
        }"#;
        let (_, loadout) = snapshot_from_response(&data, response).unwrap();
        assert!(loadout.is_dead);
        assert_eq!(loadout.game_time, 61.25);
        assert_eq!(loadout.current_gold, 1234.5);
        assert!(loadout.in_shop_window());

        let alive = br#"{
            "activePlayer":{"riotId":"Local#NA1","currentGold":10},
            "gameData":{"gameTime":300.0},
            "allPlayers":[{"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Lucian","team":"ORDER"}]
        }"#;
        let (_, loadout) = snapshot_from_response(&data, alive).unwrap();
        assert!(!loadout.is_dead && !loadout.in_shop_window());
    }

    #[test]
    fn live_state_defaults_when_omitted() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let response = br#"{
            "activePlayer":{"summonerName":"Local"},
            "allPlayers":[{"summonerName":"Local","championName":"Ashe"}]
        }"#;
        let (_, loadout) = snapshot_from_response(&data, response).unwrap();
        assert!(!loadout.is_dead);
        assert_eq!(loadout.game_time, 0.0);
        assert_eq!(loadout.current_gold, 0.0);
    }

    #[test]
    fn identical_responses_are_skipped_until_reset() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let response = br#"{
            "activePlayer":{"riotId":"Local#NA1"},
            "allPlayers":[{"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Ashe","team":"ORDER"}]
        }"#
        .to_vec();
        let mut client = LiveClient::new();
        assert!(matches!(
            client.ingest(&data, response.clone()),
            PollSnapshot::Updated("ashe", _)
        ));
        assert_eq!(
            client.ingest(&data, response.clone()),
            PollSnapshot::Unchanged
        );
        assert_eq!(
            client.ingest(&data, response.clone()),
            PollSnapshot::Unchanged
        );
        client.reset();
        assert!(matches!(
            client.ingest(&data, response.clone()),
            PollSnapshot::Updated("ashe", _)
        ));
        // An unusable body reports no game and forgets the last response.
        assert_eq!(client.ingest(&data, b"{}".to_vec()), PollSnapshot::NoGame);
        assert!(matches!(
            client.ingest(&data, response),
            PollSnapshot::Updated("ashe", _)
        ));
    }

    #[test]
    fn semantic_diff_ignores_ticking_clock_and_gold_but_catches_buys_and_death() {
        let data: Dataset = serde_json::from_str(include_str!("../data/augments.json")).unwrap();
        let mut client = LiveClient::new();
        let tick1 = br#"{
            "activePlayer":{"riotId":"Local#NA1","currentGold":500.0},
            "gameData":{"gameTime":100.0},
            "allPlayers":[{"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Ashe","team":"ORDER","isDead":false,"items":[{"itemID":3006}]}]
        }"#
        .to_vec();
        let tick2 = br#"{
            "activePlayer":{"riotId":"Local#NA1","currentGold":535.2},
            "gameData":{"gameTime":103.4},
            "allPlayers":[{"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Ashe","team":"ORDER","isDead":false,"items":[{"itemID":3006}]}]
        }"#
        .to_vec();
        let bought = br#"{
            "activePlayer":{"riotId":"Local#NA1","currentGold":100.0},
            "gameData":{"gameTime":106.0},
            "allPlayers":[{"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Ashe","team":"ORDER","isDead":false,"items":[{"itemID":3006},{"itemID":3031}]}]
        }"#
        .to_vec();
        let died = br#"{
            "activePlayer":{"riotId":"Local#NA1","currentGold":100.0},
            "gameData":{"gameTime":110.0},
            "allPlayers":[{"riotId":"Local#NA1","rawChampionName":"game_character_displayname_Ashe","team":"ORDER","isDead":true,"items":[{"itemID":3006},{"itemID":3031}]}]
        }"#
        .to_vec();
        assert!(matches!(
            client.ingest(&data, tick1),
            PollSnapshot::Updated("ashe", _)
        ));
        assert!(!client.in_shop_window());
        assert_eq!(client.ingest(&data, tick2), PollSnapshot::Unchanged);
        assert!(matches!(
            client.ingest(&data, bought),
            PollSnapshot::Updated("ashe", _)
        ));
        assert!(matches!(
            client.ingest(&data, died),
            PollSnapshot::Updated("ashe", _)
        ));
        assert!(client.in_shop_window());
    }

    #[test]
    fn live_client_can_move_to_a_worker_thread() {
        fn assert_send<T: Send>() {}
        assert_send::<LiveClient>();
    }
}
