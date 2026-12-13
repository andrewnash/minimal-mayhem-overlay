//! Self-refreshing patch data: downloads the latest ARAM Mayhem statistics over HTTPS (WinHTTP, no
//! extra crates) and rebuilds the `augments.json` and `builds.json` override files in
//! `%LOCALAPPDATA%\MinimalMayhemOverlay\data`. The transformation logic mirrors
//! `scripts/update-augments.ps1`, `scripts/update-builds.ps1` and
//! `scripts/update-champion-picks.ps1`, but is split into pure functions so it can be tested
//! without a network.
//!
//! `refresh_patch_data` blocks (it performs a dozen downloads), so call it from a worker thread.

use crate::{builds::Builds, tiers::Dataset};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};
use windows::{
    Win32::Networking::WinHttp::*,
    core::{Error, PCWSTR, w},
};

const AUGMENTS_FILE: &str = "augments.json";
const BUILDS_FILE: &str = "builds.json";
const MAYHEM_BASE: &str = "https://arammayhem.com/data/v1/latest";
const ARAMHEX_BASE: &str = "https://raw.githubusercontent.com/czgreat/aramhex-data/main";
const DRAGON_BASE: &str = "https://ddragon.leagueoflegends.com/cdn";
const ATTRIBUTION: &str = "ARAM Mayhem statistics (https://github.com/czgreat/aramhex-data), CC BY-NC 4.0 (https://creativecommons.org/licenses/by-nc/4.0/)";

/// Fewer champions than this means the sources are broken or incomplete.
const MIN_CHAMPIONS: usize = 150;
const TIMEOUT_MS: i32 = 30_000;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_BODY: usize = 64 * 1024 * 1024;

/// What a successful refresh produced.
#[derive(Debug, Clone, PartialEq)]
pub struct RefreshReport {
    /// Game patch of the augment pick rates (arammayhem.com numbering, e.g. `26.23`).
    pub patch: String,
    /// Day of play the augment statistics cover (`YYYY-MM-DD`).
    pub stats_date: String,
    /// AramHex patch the per-champion data came from (e.g. `16.23`).
    pub source_patch: String,
    /// Active augments written to `augments.json`.
    pub augments: usize,
    /// Champions with build data written to `builds.json`.
    pub champions: usize,
}

/// `%LOCALAPPDATA%\MinimalMayhemOverlay\data`, where refreshed data overrides the bundled files.
pub fn data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty())?;
    Some(
        PathBuf::from(base)
            .join("MinimalMayhemOverlay")
            .join("data"),
    )
}

// ---------------------------------------------------------------------------------------------
// HTTPS
// ---------------------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct HttpsUrl {
    pub host: String,
    pub port: u16,
    /// Path and query, always starting with `/`.
    pub path: String,
}

/// Accepts only plain `https://host[:port]/path` URLs.
pub fn parse_https_url(url: &str) -> std::result::Result<HttpsUrl, String> {
    if url.is_empty() || !url.is_ascii() || url.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err("URL must be non-empty ASCII without whitespace".into());
    }
    let scheme = "https://";
    if url.len() < scheme.len() || !url[..scheme.len()].eq_ignore_ascii_case(scheme) {
        return Err(format!("only https:// URLs are supported: {url}"));
    }
    let rest = &url[scheme.len()..];
    let rest = rest.split('#').next().unwrap_or_default();
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') || authority.contains('[') {
        return Err(format!("unsupported URL authority: {url}"));
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => {
            let port = Some(port)
                .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|port| *port != 0)
                .ok_or_else(|| format!("invalid port in URL: {url}"))?;
            (host, port)
        }
        None => (authority, 443),
    };
    let valid_host = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !valid_host {
        return Err(format!("invalid host in URL: {url}"));
    }
    let path = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    Ok(HttpsUrl {
        host: host.to_ascii_lowercase(),
        port,
        path,
    })
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void, what: &str) -> std::result::Result<Self, String> {
        if raw.is_null() {
            Err(format!("{what} failed: {}", Error::from_thread()))
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Downloads an `https://` URL with the system's TLS stack and certificate store, following
/// redirects (never to plain HTTP). Fails unless the final status is 200 and the body fits in
/// 64 MB.
pub fn https_get(url: &str) -> std::result::Result<Vec<u8>, String> {
    let target = parse_https_url(url)?;
    let host = wide(&target.host);
    let path = wide(&target.path);
    let started = Instant::now();
    let err = |what: &str, error: Error| format!("{what} {url}: {error}");
    unsafe {
        let session = Handle::new(
            WinHttpOpen(
                w!("Minimal Mayhem Overlay"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen",
        )?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)
            .map_err(|e| err("set timeouts for", e))?;
        // Prefer TLS 1.2 and 1.3. Older Windows builds reject the 1.3 flag, which is harmless.
        const TLS12_TLS13: u32 = 0x0000_0800 | 0x0000_2000;
        let _ = WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&TLS12_TLS13.to_ne_bytes()),
        );
        let connection = Handle::new(
            WinHttpConnect(session.0, PCWSTR(host.as_ptr()), target.port, 0),
            "WinHttpConnect",
        )?;
        let request = Handle::new(
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            "WinHttpOpenRequest",
        )?;
        let disabled = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
        let _ = WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled.to_ne_bytes()),
        );
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| err("request", e))?;
        WinHttpReceiveResponse(request.0, ptr::null_mut()).map_err(|e| err("response from", e))?;
        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(ptr::from_mut(&mut status).cast()),
            &mut size,
            ptr::null_mut(),
        )
        .map_err(|e| err("status of", e))?;
        if status != 200 {
            return Err(format!("HTTP {status} from {url}"));
        }
        let mut body = Vec::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            if started.elapsed() > TOTAL_TIMEOUT {
                return Err(format!("download of {url} took too long"));
            }
            let mut read = 0;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
            .map_err(|e| err("read from", e))?;
            if read == 0 {
                return Ok(body);
            }
            if body.len() + read as usize > MAX_BODY {
                return Err(format!("{url} is larger than {} MB", MAX_BODY >> 20));
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
    }
}

fn fetch_json(url: &str) -> std::result::Result<Value, String> {
    let body = https_get(url)?;
    serde_json::from_slice(&body).map_err(|e| format!("{url} is not valid JSON: {e}"))
}

// ---------------------------------------------------------------------------------------------
// Atomic file replacement
// ---------------------------------------------------------------------------------------------

/// Writes `bytes` to a temporary file next to `path`, flushes it, then replaces `path` with it, so
/// readers see either the old or the new file, never a partial one. Creates missing directories.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} has no file name", path.display()))?
        .to_string_lossy();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temp = dir.join(format!("{name}.{}.{nonce}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace(&temp, path)
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("write {}: {error}", path.display()));
    }
    Ok(())
}

/// `std::fs::rename` replaces an existing file on Windows; retry briefly if a reader (antivirus,
/// indexer) has the destination open, then fall back to delete-and-rename.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = None;
    for attempt in 0..5 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => last = Some(error),
        }
        std::thread::sleep(Duration::from_millis(40 * (attempt + 1)));
    }
    if to.exists() && std::fs::remove_file(to).is_ok() {
        return std::fs::rename(from, to);
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

// ---------------------------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------------------------

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key)?.as_f64()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn round_to(value: f64, scale: f64) -> f64 {
    let rounded = (value * scale).round() / scale;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn js<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

/// `{`, one row per line indented by four spaces, then `  }` (or `{}` when empty).
fn block(open: char, close: char, rows: &[String]) -> String {
    if rows.is_empty() {
        return format!("{open}{close}");
    }
    let rows: Vec<String> = rows.iter().map(|row| format!("    {row}")).collect();
    format!("{open}\n{}\n  {close}", rows.join(",\n"))
}

fn is_patch(patch: &str) -> bool {
    patch.split_once('.').is_some_and(|(major, minor)| {
        major.len() == 2
            && (1..=2).contains(&minor.len())
            && major
                .bytes()
                .chain(minor.bytes())
                .all(|b| b.is_ascii_digit())
    })
}

fn is_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// Validates AramHex `meta.json` and returns its patch.
fn check_meta(meta: &Value) -> std::result::Result<String, String> {
    let patch = text(meta, "patch").unwrap_or_default();
    if meta.get("schema_version").and_then(Value::as_u64) != Some(1)
        || text(meta, "mode") != Some("normal")
        || !is_patch(patch)
    {
        return Err("unexpected AramHex metadata".into());
    }
    Ok(patch.to_string())
}

/// Data Dragon names champions "16.23.1" for AramHex patch "16.23".
fn dragon_patch(source_patch: &str) -> String {
    format!("{source_patch}.1")
}

/// arammayhem.com numbers patches 10 higher than Riot's 16.x season numbering.
fn mayhem_patch(source_patch: &str) -> Option<String> {
    let (major, minor) = source_patch.split_once('.')?;
    Some(format!("{}.{minor}", major.parse::<u32>().ok()? + 10))
}

fn dragon_champions<'a>(
    document: &'a Value,
    source_patch: &str,
) -> std::result::Result<&'a serde_json::Map<String, Value>, String> {
    let expected = dragon_patch(source_patch);
    if text(document, "version") != Some(expected.as_str()) {
        return Err(format!(
            "unexpected Data Dragon champion export, wanted {expected}"
        ));
    }
    document
        .get("data")
        .and_then(Value::as_object)
        .filter(|data| !data.is_empty())
        .ok_or_else(|| "Data Dragon champion export is empty".to_string())
}

// ---------------------------------------------------------------------------------------------
// augments.json
// ---------------------------------------------------------------------------------------------

/// Parsed downloads that `build_augments_json` combines.
pub struct AugmentSources<'a> {
    /// `arammayhem.com/data/v1/latest/augments.json`
    pub export: &'a Value,
    /// `arammayhem.com/data/v1/latest/combos.json`
    pub combos: &'a Value,
    /// AramHex `meta.json`
    pub meta: &'a Value,
    /// AramHex `augments.json` (numeric id -> Chinese name and rarity)
    pub names: &'a Value,
    /// AramHex `heroes.json`
    pub heroes: &'a Value,
    /// AramHex `hero_augments.json`
    pub hero_augments: &'a Value,
    /// AramHex `bands/high/heroes.json` and `bands/high/hero_augments.json`, when available
    pub high: Option<(&'a Value, &'a Value)>,
    /// Data Dragon `champion.json`
    pub champions: &'a Value,
}

#[derive(Debug)]
pub struct BuiltAugments {
    pub json: String,
    pub patch: String,
    pub stats_date: String,
    pub source_patch: String,
    pub augments: usize,
    pub champions: usize,
}

#[derive(Serialize)]
struct AugmentRow {
    id: String,
    name: String,
    rarity: String,
    pick_rate: f64,
    pick_change: Option<f64>,
    rank_change: Option<i64>,
    new_in_data: bool,
}

#[derive(Serialize)]
struct ChampionRow {
    id: u32,
    name: String,
    role: String,
}

#[derive(Serialize)]
struct ChampionAugments {
    win: f64,
    /// Augment id -> [win rate difference in percentage points, games].
    augments: BTreeMap<String, (f64, u64)>,
}

/// Minimum sample for an augment to count: high-rated players first, everyone otherwise.
/// Empirical-Bayes shrinkage (`games / (games + AUGMENT_SHRINK_GAMES)`) stabilizes smaller samples.
const HIGH_BAND_MIN_AUGMENT_GAMES: f64 = 150.0;
const HIGH_BAND_MIN_HERO_GAMES: f64 = 5000.0;
const OVERALL_MIN_AUGMENT_GAMES: f64 = 150.0;
const AUGMENT_SHRINK_GAMES: f64 = 200.0;

pub fn build_augments_json(
    src: &AugmentSources,
    min_champions: usize,
) -> std::result::Result<BuiltAugments, String> {
    let export = src.export;
    let meta = export.get("meta").unwrap_or(&Value::Null);
    let patch = text(meta, "patch").unwrap_or_default().to_string();
    let stats_date = text(meta, "statsDate").unwrap_or_default().to_string();
    if number(export, "schemaVersion") != Some(1.0) || !is_patch(&patch) || !is_date(&stats_date) {
        return Err("unexpected augment export metadata".into());
    }

    let mut augments = Vec::new();
    for row in export
        .get("rows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !row.get("retiredPatch").is_none_or(Value::is_null) {
            continue;
        }
        let Some(pick_rate) = row.get("pickRate").filter(|rate| !rate.is_null()) else {
            continue;
        };
        let id = text(row, "augmentId").unwrap_or_default();
        let name = row
            .get("name")
            .and_then(|name| text(name, "en"))
            .map(str::trim)
            .unwrap_or_default();
        let rarity = text(row, "rarity").unwrap_or_default();
        let rate = pick_rate
            .as_f64()
            .filter(|rate| (0.0..=100.0).contains(rate));
        let (false, false, true, Some(rate)) = (
            id.is_empty(),
            name.is_empty(),
            ["silver", "gold", "prismatic"].contains(&rarity),
            rate,
        ) else {
            return Err(format!("invalid augment row ({id})"));
        };
        augments.push(AugmentRow {
            id: id.to_string(),
            name: name.to_string(),
            rarity: rarity.to_string(),
            pick_rate: rate,
            pick_change: number(row, "pickRateChange"),
            rank_change: row.get("pickRateRankChange").and_then(Value::as_i64),
            new_in_data: text(row, "presence") == Some("new"),
        });
    }
    augments.sort_by(|a, b| a.id.cmp(&b.id));
    let mut rarities: Vec<&str> = augments.iter().map(|a| a.rarity.as_str()).collect();
    rarities.sort_unstable();
    rarities.dedup();
    if rarities.len() != 3 {
        return Err("augment export is missing a rarity".into());
    }

    // Combo hints: for each augment in a champion's non-joke combo, name one partner.
    let combos = src.combos;
    let combo_rows = combos.get("rows").and_then(Value::as_array);
    if number(combos, "schemaVersion") != Some(1.0) || combo_rows.is_none_or(|rows| rows.is_empty())
    {
        return Err("unexpected combo export".into());
    }
    let active: HashMap<&str, &str> = augments
        .iter()
        .map(|a| (a.id.as_str(), a.name.as_str()))
        .collect();
    let mut combos: Vec<&Value> = combo_rows.into_iter().flatten().collect();
    combos.sort_by_key(|combo| {
        combo
            .get("comboId")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX)
    });
    let mut hints: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for combo in combos {
        let Some(champion) = text(combo, "championId").filter(|id| !id.is_empty()) else {
            continue;
        };
        let types: Vec<&str> = combo
            .get("types")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let ids: Vec<&str> = combo
            .get("augmentIds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if types.iter().any(|t| ["trap", "entertainment"].contains(t))
            || ids.len() < 2
            || ids.iter().any(|id| !active.contains_key(id))
        {
            continue;
        }
        let entry = hints.entry(champion.to_lowercase()).or_default();
        for id in &ids {
            if let Some(partner) = ids.iter().find(|other| *other != id) {
                entry
                    .entry((*id).to_string())
                    .or_insert_with(|| active[partner].to_string());
            }
        }
    }

    // Champions come from Data Dragon (same document as the build data).
    let source_patch = check_meta(src.meta)?;
    let dragon = dragon_champions(src.champions, &source_patch)?;
    let mut roster: Vec<(String, &Value)> = dragon
        .iter()
        .map(|(name, champion)| (name.to_lowercase(), champion))
        .collect();
    roster.sort_by(|a, b| a.0.cmp(&b.0));
    let champions: Vec<(String, ChampionRow)> = roster
        .iter()
        .map(|(key, champion)| {
            let row = ChampionRow {
                id: text(champion, "key")
                    .and_then(|id| id.parse::<u32>().ok())
                    .unwrap_or(0),
                name: text(champion, "name").unwrap_or(key).to_string(),
                role: champion
                    .get("tags")
                    .and_then(Value::as_array)
                    .and_then(|tags| tags.first())
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            };
            (key.clone(), row)
        })
        .collect();
    if champions.len() < min_champions {
        return Err(format!("only {} champions in Data Dragon", champions.len()));
    }

    // Per-champion augment win rates need AramHex and arammayhem to describe the same patch.
    let mut champion_augments: BTreeMap<String, ChampionAugments> = BTreeMap::new();
    if mayhem_patch(&source_patch).as_deref() == Some(patch.as_str()) {
        // "rarity|Chinese name" is unique for nearly every augment; ambiguous names are skipped.
        let mut by_name: HashMap<String, Vec<&str>> = HashMap::new();
        for (numeric, entry) in src.names.as_object().into_iter().flatten() {
            if let (Some(name), Some(rarity)) = (text(entry, "name"), text(entry, "rarity")) {
                by_name
                    .entry(format!("{rarity}|{name}"))
                    .or_default()
                    .push(numeric);
            }
        }
        let mut numeric_ids: Vec<(&str, &str)> = Vec::new();
        for row in export
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = text(row, "augmentId").unwrap_or_default();
            let name = row.get("name").and_then(|name| text(name, "zh-CN"));
            let rarity = text(row, "rarity").unwrap_or_default();
            if !active.contains_key(id) {
                continue;
            }
            if let Some([numeric]) = name
                .and_then(|name| by_name.get(&format!("{rarity}|{name}")))
                .map(Vec::as_slice)
            {
                numeric_ids.push((id, numeric));
            }
        }
        for (key, champion) in &roster {
            let Some(hero) = text(champion, "key") else {
                continue;
            };
            let Some(overall) = src.heroes.get(hero) else {
                continue;
            };
            let Some(overall_win) = number(overall, "win_rate") else {
                continue;
            };
            let high_hero = src
                .high
                .and_then(|(heroes, augments)| Some((heroes.get(hero)?, augments.get(hero)?)))
                .filter(|(heroes, _)| {
                    number(heroes, "games").unwrap_or(0.0) >= HIGH_BAND_MIN_HERO_GAMES
                })
                .and_then(|(heroes, augments)| Some((number(heroes, "win_rate")?, augments)));
            let overall_augments = src.hero_augments.get(hero);
            let mut picked = BTreeMap::new();
            for (id, numeric) in &numeric_ids {
                let high = high_hero.and_then(|(win, augments)| {
                    let stats = augments.get(*numeric)?;
                    let games = number(stats, "games")?;
                    (games >= HIGH_BAND_MIN_AUGMENT_GAMES)
                        .then(|| (number(stats, "win_rate").map(|rate| rate - win), games))
                });
                let (delta, games) = match high {
                    Some((Some(delta), games)) => (delta, games),
                    _ => {
                        let Some(stats) = overall_augments.and_then(|a| a.get(*numeric)) else {
                            continue;
                        };
                        let games = number(stats, "games").unwrap_or(0.0);
                        let Some(rate) = number(stats, "win_rate") else {
                            continue;
                        };
                        if games < OVERALL_MIN_AUGMENT_GAMES {
                            continue;
                        }
                        (rate - overall_win, games)
                    }
                };
                let weight = games / (games + AUGMENT_SHRINK_GAMES);
                picked.insert(
                    (*id).to_string(),
                    (round_to(delta * 100.0 * weight, 10.0), games as u64),
                );
            }
            if !picked.is_empty() {
                let baseline_win = high_hero.map_or(overall_win, |(win, _)| win);
                champion_augments.insert(
                    key.clone(),
                    ChampionAugments {
                        win: round_to(baseline_win, 1e4),
                        augments: picked,
                    },
                );
            }
        }
    }

    let rows: Vec<String> = augments.iter().map(js).collect();
    let combo_rows: Vec<String> = hints
        .iter()
        .map(|(champion, hints)| format!("{}: {}", js(champion), js(hints)))
        .collect();
    let champion_rows: Vec<String> = champions
        .iter()
        .map(|(key, row)| format!("{}: {}", js(key), js(row)))
        .collect();
    let pick_rows: Vec<String> = champion_augments
        .iter()
        .map(|(key, row)| format!("{}: {}", js(key), js(row)))
        .collect();
    let json = format!(
        "{{\n  \"patch\": {},\n  \"stats_date\": {},\n  \"augments\": {},\n  \"combo_hints\": {},\n  \"champions\": {},\n  \"champion_augments\": {}\n}}\n",
        js(&patch),
        js(&stats_date),
        block('[', ']', &rows),
        block('{', '}', &combo_rows),
        block('{', '}', &champion_rows),
        block('{', '}', &pick_rows),
    );
    Ok(BuiltAugments {
        json,
        patch,
        stats_date,
        source_patch,
        augments: augments.len(),
        champions: champions.len(),
    })
}

// ---------------------------------------------------------------------------------------------
// builds.json
// ---------------------------------------------------------------------------------------------

/// Parsed downloads that `build_builds_json` combines.
pub struct BuildSources<'a> {
    /// AramHex `meta.json`
    pub meta: &'a Value,
    /// AramHex `core_builds.json`
    pub routes: &'a Value,
    /// AramHex `hero_items.json`
    pub hero_items: &'a Value,
    /// AramHex `hero_item_holdings.json`
    pub holdings: &'a Value,
    /// AramHex `equipment_heroes.json`
    pub holders: &'a Value,
    /// AramHex `equipment_recommendation_heroes.json`
    pub recommended_holders: &'a Value,
    /// AramHex `hero_augment_items.json`, when the patch has one
    pub weapon_table: Option<&'a Value>,
    /// Data Dragon `champion.json`
    pub champions: &'a Value,
    /// Data Dragon `item.json`
    pub dragon_items: &'a Value,
    /// `arammayhem.com/data/v1/latest/items.json`
    pub catalog: &'a Value,
}

#[derive(Debug)]
pub struct BuiltBuilds {
    pub json: String,
    pub source_patch: String,
    pub champions: usize,
    pub items: usize,
}

#[derive(Serialize)]
struct ItemRow {
    name: String,
    tags: Vec<String>,
}

#[derive(Serialize)]
struct RouteRow {
    items: Vec<u32>,
    games: u32,
    win: f64,
}

#[derive(Serialize)]
struct BuildRow {
    games: u32,
    win: f64,
    ap: bool,
    routes: Vec<RouteRow>,
    items: Vec<(u32, u32, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    boots: Option<Vec<(u32, u32, f64)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    boot_games: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weapon: Option<Vec<u32>>,
}

enum Keep {
    All,
    Boots,
}

/// Collects the item names/tags the overlay needs while the champion rows are built.
struct ItemBook<'a> {
    catalog: HashMap<String, &'a Value>,
    dragon: &'a Value,
    items: BTreeMap<u32, ItemRow>,
}

impl<'a> ItemBook<'a> {
    fn new(catalog: &'a Value, dragon_items: &'a Value) -> Self {
        let catalog = catalog
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|row| row.get("name").and_then(|name| text(name, "en")).is_some())
            .filter_map(|row| {
                let id = match row.get("gameItemId")? {
                    Value::String(id) if !id.is_empty() => id.clone(),
                    Value::Number(id) => id.to_string(),
                    _ => return None,
                };
                Some((id, row))
            })
            .collect();
        Self {
            catalog,
            dragon: dragon_items.get("data").unwrap_or(&Value::Null),
            items: BTreeMap::new(),
        }
    }

    /// Mayhem reports some items under six-digit mode ids (123430 is Rite of Ruin, 3430); both
    /// forms fold to the last four digits.
    fn add(&mut self, id: &str) -> Option<u32> {
        let key = u32::try_from(id.parse::<u64>().ok()? % 10_000).ok()?;
        if self.items.contains_key(&key) {
            return Some(key);
        }
        let short = key.to_string();
        let row = self.catalog.get(id).or_else(|| self.catalog.get(&short));
        let dragon = self.dragon.get(id).or_else(|| self.dragon.get(&short));
        let name = row
            .and_then(|row| row.get("name"))
            .and_then(|name| text(name, "en"))
            .or_else(|| dragon.and_then(|item| text(item, "name")))
            .filter(|name| !name.is_empty())?;
        let tags = dragon
            .and_then(|item| item.get("tags"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect();
        self.items.insert(
            key,
            ItemRow {
                name: name.to_string(),
                tags,
            },
        );
        Some(key)
    }

    fn is_boots(&self, id: &str) -> bool {
        self.catalog
            .get(id)
            .is_some_and(|row| text(row, "category") == Some("boots_tier2"))
    }

    /// (item, games, win rate) rows with at least `min_share` of `games`, most played first.
    fn stats(
        &mut self,
        table: &Value,
        hero: &str,
        games: f64,
        min_share: f64,
        keep: Keep,
    ) -> Vec<(u32, u32, f64)> {
        let mut list = Vec::new();
        for (id, stats) in table
            .get(hero)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let played = number(stats, "games").unwrap_or(0.0);
            let kept = match keep {
                Keep::All => true,
                Keep::Boots => self.is_boots(id),
            };
            if flag(stats, "low_sample") || played < games * min_share || !kept {
                continue;
            }
            let (Some(key), Some(win)) = (self.add(id), number(stats, "win_rate")) else {
                continue;
            };
            list.push((key, played as u32, round_to(win, 1e4)));
        }
        list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        list
    }
}

pub fn build_builds_json(
    src: &BuildSources,
    min_champions: usize,
) -> std::result::Result<BuiltBuilds, String> {
    let source_patch = check_meta(src.meta)?;
    let files = src.meta.get("files");
    for file in [
        "core_builds.json",
        "hero_items.json",
        "hero_item_holdings.json",
        "equipment_heroes.json",
        "equipment_recommendation_heroes.json",
    ] {
        if files.and_then(|files| files.get(file)).is_none() {
            return Err(format!("AramHex {source_patch} has no {file}"));
        }
    }
    let snapshot = text(src.meta, "snapshot_at")
        .and_then(|at| at.get(..10))
        .filter(|date| is_date(date))
        .ok_or("AramHex metadata has no snapshot date")?;
    let games = src
        .meta
        .get("matches")
        .map(|matches| matches.get("valid").unwrap_or(matches))
        .and_then(Value::as_u64)
        .ok_or("AramHex metadata has no match count")?;
    let dragon = dragon_champions(src.champions, &source_patch)?;
    let mut roster: Vec<(&String, &Value)> = dragon.iter().collect();
    roster.sort_by_key(|(name, _)| name.to_lowercase());

    let mut book = ItemBook::new(src.catalog, src.dragon_items);
    let mut champions: BTreeMap<String, BuildRow> = BTreeMap::new();
    for (name, champion) in roster {
        let Some(hero) = text(champion, "key") else {
            continue;
        };
        let sample = src.recommended_holders.get(hero);
        let sample_games = sample.and_then(|s| number(s, "games")).unwrap_or(0.0);
        let routes = src.routes.get(hero).and_then(Value::as_array);
        let (Some(sample), Some(routes)) = (sample, routes) else {
            continue;
        };
        if sample_games <= 0.0 || routes.is_empty() {
            continue;
        }
        let items = book.stats(src.hero_items, hero, sample_games, 0.01, Keep::All);
        let (mut ap_games, mut ad_games) = (0u64, 0u64);
        for (key, played, _) in &items {
            let tags = &book.items[key].tags;
            let has = |tag: &str| tags.iter().any(|t| t == tag);
            if has("SpellDamage") && !has("Damage") {
                ap_games += u64::from(*played);
            } else if has("Damage") && !has("SpellDamage") {
                ad_games += u64::from(*played);
            }
        }
        let ap = if ap_games + ad_games > 0 {
            ap_games > ad_games
        } else {
            let info = champion.get("info").unwrap_or(&Value::Null);
            number(info, "magic") > number(info, "attack")
        };
        let mut route_rows = Vec::new();
        for route in routes {
            let keys: Vec<Option<u32>> = route
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|id| match id {
                    Value::String(id) => book.add(id),
                    Value::Number(id) => book.add(&id.to_string()),
                    _ => None,
                })
                .collect();
            let (true, Some(played), Some(win)) = (
                keys.len() == 3 && keys.iter().all(Option::is_some),
                number(route, "games"),
                number(route, "win"),
            ) else {
                continue;
            };
            route_rows.push(RouteRow {
                items: keys.into_iter().flatten().collect(),
                games: played as u32,
                win: round_to(win, 1e4),
            });
        }
        if route_rows.is_empty() {
            continue;
        }
        let boot_games = src
            .holders
            .get(hero)
            .and_then(|holder| number(holder, "games"))
            .unwrap_or(0.0);
        let boots = book.stats(src.holdings, hero, boot_games, 0.03, Keep::Boots);
        let mut weapon: Vec<&Value> = src
            .weapon_table
            .and_then(|table| table.get(hero)?.get("3081")?.get("items")?.as_array())
            .into_iter()
            .flatten()
            .filter(|record| !flag(record, "low_sample"))
            .collect();
        weapon.sort_by(|a, b| {
            number(b, "games")
                .unwrap_or(0.0)
                .total_cmp(&number(a, "games").unwrap_or(0.0))
        });
        let weapon: Vec<u32> = weapon
            .into_iter()
            .take(2)
            .filter_map(|record| match record.get("item")? {
                Value::String(id) => book.add(id),
                Value::Number(id) => book.add(&id.to_string()),
                _ => None,
            })
            .collect();
        champions.insert(
            name.to_lowercase(),
            BuildRow {
                games: sample_games as u32,
                win: round_to(number(sample, "win_rate").unwrap_or(0.0), 1e4),
                ap,
                routes: route_rows,
                items,
                boot_games: (!boots.is_empty()).then_some(boot_games as u32),
                boots: (!boots.is_empty()).then_some(boots),
                weapon: (!weapon.is_empty()).then_some(weapon),
            },
        );
    }
    if champions.len() < min_champions {
        return Err(format!(
            "only {} champions had AramHex build data",
            champions.len()
        ));
    }

    let item_rows: Vec<String> = book
        .items
        .iter()
        .map(|(key, row)| format!("\"{key}\": {}", js(row)))
        .collect();
    let champion_rows: Vec<String> = champions
        .iter()
        .map(|(key, row)| format!("{}: {}", js(key), js(row)))
        .collect();
    let json = format!(
        "{{\n  \"source_patch\": {},\n  \"snapshot\": {},\n  \"games\": {games},\n  \"attribution\": {},\n  \"items\": {},\n  \"champions\": {}\n}}\n",
        js(&source_patch),
        js(snapshot),
        js(ATTRIBUTION),
        block('{', '}', &item_rows),
        block('{', '}', &champion_rows),
    );
    Ok(BuiltBuilds {
        json,
        source_patch,
        champions: champions.len(),
        items: book.items.len(),
    })
}

// ---------------------------------------------------------------------------------------------
// Refresh
// ---------------------------------------------------------------------------------------------

/// Downloads the latest statistics and atomically replaces both override files in `data_dir()`.
/// Nothing is written unless every download, transformation and validation succeeded.
pub fn refresh_patch_data() -> std::result::Result<RefreshReport, String> {
    let dir = data_dir().ok_or("LOCALAPPDATA is not set")?;
    let (augments, builds) = download_and_build()?;
    atomic_write(&dir.join(AUGMENTS_FILE), augments.json.as_bytes())?;
    atomic_write(&dir.join(BUILDS_FILE), builds.json.as_bytes())?;
    println!(
        "Wrote patch {} ({} augments, {} champions, AramHex {}) and builds from AramHex {} ({} champions, {} items) to {}",
        augments.patch,
        augments.augments,
        augments.champions,
        augments.source_patch,
        builds.source_patch,
        builds.champions,
        builds.items,
        dir.display()
    );
    Ok(RefreshReport {
        patch: augments.patch,
        stats_date: augments.stats_date,
        source_patch: builds.source_patch,
        augments: augments.augments,
        champions: builds.champions,
    })
}

/// Everything except writing: download, transform, and check the overlay can load the results.
fn download_and_build() -> std::result::Result<(BuiltAugments, BuiltBuilds), String> {
    let export = fetch_json(&format!("{MAYHEM_BASE}/augments.json"))?;
    let combos = fetch_json(&format!("{MAYHEM_BASE}/combos.json"))?;
    let catalog = fetch_json(&format!("{MAYHEM_BASE}/items.json"))?;

    let latest = fetch_json(&format!("{ARAMHEX_BASE}/latest.json"))?;
    let path = text(&latest, "path")
        .filter(|path| {
            path.starts_with("patches/")
                && !path.contains("..")
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
        })
        .ok_or("unexpected AramHex latest.json")?;
    let base = format!("{ARAMHEX_BASE}/{path}");
    let table = |name: &str| fetch_json(&format!("{base}/{name}"));

    let meta = table("meta.json")?;
    let source_patch = check_meta(&meta)?;
    let names = table("augments.json")?;
    let heroes = table("heroes.json")?;
    let hero_augments = table("hero_augments.json")?;
    // The high-rated band is a refinement; fall back to overall data if it is unavailable.
    let high = table("bands/high/heroes.json")
        .and_then(|heroes| Ok((heroes, table("bands/high/hero_augments.json")?)))
        .ok();
    let routes = table("core_builds.json")?;
    let hero_items = table("hero_items.json")?;
    let holdings = table("hero_item_holdings.json")?;
    let holders = table("equipment_heroes.json")?;
    let recommended_holders = table("equipment_recommendation_heroes.json")?;
    let weapon_table = meta
        .get("files")
        .and_then(|files| files.get("hero_augment_items.json"))
        .and_then(|_| table("hero_augment_items.json").ok());

    let dragon = format!("{DRAGON_BASE}/{}/data/en_US", dragon_patch(&source_patch));
    let champions = fetch_json(&format!("{dragon}/champion.json"))?;
    let dragon_items = fetch_json(&format!("{dragon}/item.json"))?;

    let augments = build_augments_json(
        &AugmentSources {
            export: &export,
            combos: &combos,
            meta: &meta,
            names: &names,
            heroes: &heroes,
            hero_augments: &hero_augments,
            high: high.as_ref().map(|(heroes, augments)| (heroes, augments)),
            champions: &champions,
        },
        MIN_CHAMPIONS,
    )?;
    let builds = build_builds_json(
        &BuildSources {
            meta: &meta,
            routes: &routes,
            hero_items: &hero_items,
            holdings: &holdings,
            holders: &holders,
            recommended_holders: &recommended_holders,
            weapon_table: weapon_table.as_ref(),
            champions: &champions,
            dragon_items: &dragon_items,
            catalog: &catalog,
        },
        MIN_CHAMPIONS,
    )?;

    // The overlay must be able to load exactly what is about to be written.
    serde_json::from_str::<Dataset>(&augments.json)
        .map_err(|e| format!("generated {AUGMENTS_FILE} does not load: {e}"))?;
    serde_json::from_str::<Builds>(&builds.json)
        .map_err(|e| format!("generated {BUILDS_FILE} does not load: {e}"))?;
    Ok((augments, builds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_https_urls() {
        assert_eq!(
            parse_https_url("https://arammayhem.com/data/v1/latest/augments.json").unwrap(),
            HttpsUrl {
                host: "arammayhem.com".into(),
                port: 443,
                path: "/data/v1/latest/augments.json".into(),
            }
        );
        let url = parse_https_url("HTTPS://Example.COM:8443?x=1#frag").unwrap();
        assert_eq!(
            (url.host.as_str(), url.port, url.path.as_str()),
            ("example.com", 8443, "/?x=1")
        );
        assert_eq!(parse_https_url("https://example.com").unwrap().path, "/");
    }

    #[test]
    fn rejects_unsafe_or_malformed_urls() {
        for url in [
            "",
            "http://example.com/a",
            "ftp://example.com/a",
            "example.com/a",
            "https://",
            "https:///path",
            "https://user@example.com/",
            "https://example.com:0/",
            "https://example.com:99999/",
            "https://example.com:abc/",
            "https://exa mple.com/",
            "https://example.com/a b",
            "https://[::1]/",
            "https://-bad.example/",
            "https://bad..example/",
            "https://exämple.com/",
        ] {
            assert!(parse_https_url(url).is_err(), "{url:?} should be rejected");
        }
    }

    #[test]
    fn atomic_write_replaces_existing_files() {
        let dir = std::env::temp_dir().join(format!("mayhem-updater-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("data.json");
        atomic_write(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        atomic_write(&path, b"second, longer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second, longer");
        atomic_write(&path, b"3").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"3");
        let leftovers = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1, "no temp files remain");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Hits the real servers (writes nothing): `cargo test -- --ignored live_download`.
    #[test]
    #[ignore = "needs network access"]
    fn live_download_builds_loadable_data() {
        let (augments, builds) = download_and_build().unwrap();
        eprintln!(
            "{} {} {} augments, {} champions, {} bytes + {} bytes",
            augments.patch,
            augments.source_patch,
            augments.augments,
            builds.champions,
            augments.json.len(),
            builds.json.len()
        );
        let doc: Value = serde_json::from_str(&augments.json).unwrap();
        assert!(doc["champion_augments"].as_object().unwrap().len() > 100);
        assert!(builds.champions >= MIN_CHAMPIONS);
    }

    #[test]
    fn data_dir_lives_under_local_app_data() {
        if let Some(dir) = data_dir() {
            assert!(dir.ends_with(r"MinimalMayhemOverlay\data"));
        }
    }

    fn hero_stats(games: u64, win: f64, low: bool) -> Value {
        json!({"games": games, "low_sample": low, "win_rate": win})
    }

    struct Augments {
        export: Value,
        combos: Value,
        meta: Value,
        names: Value,
        heroes: Value,
        hero_augments: Value,
        high: (Value, Value),
        champions: Value,
    }

    fn augment_fixture() -> Augments {
        let row = |id: &str, zh: &str, rarity: &str, rate: Value| {
            json!({"augmentId": id, "name": {"en": id.to_uppercase(), "zh-CN": zh},
                   "rarity": rarity, "retiredPatch": null, "pickRate": rate,
                   "pickRateChange": 1.5, "pickRateRankChange": -2, "presence": "continuing"})
        };
        let mut retired = row("old", "旧", "gold", json!(5.0));
        retired["retiredPatch"] = json!("26.10");
        let mut fresh = row("fresh", "新", "silver", json!(7.5));
        fresh["presence"] = json!("new");
        Augments {
            export: json!({"schemaVersion": 1,
            "meta": {"patch": "26.23", "statsDate": "2026-12-07"},
            "rows": [
                row("sil", "银", "silver", json!(30.0)), row("gld", "金", "gold", json!(20.0)),
                row("pri", "棱", "prismatic", json!(10.0)), fresh, retired,
                row("unrated", "无", "gold", Value::Null),
                row("twin_a", "双", "gold", json!(1.0)), row("twin_b", "双", "gold", json!(2.0)),
            ]}),
            combos: json!({"schemaVersion": 1, "rows": [
                {"comboId": 2, "championId": "Ahri", "augmentIds": ["sil", "gld"], "types": ["god"]},
                {"comboId": 1, "championId": "Ahri", "augmentIds": ["sil", "pri"], "types": []},
                {"comboId": 3, "championId": "Ahri", "augmentIds": ["pri", "gld"], "types": ["trap"]},
                {"comboId": 4, "championId": "Zed", "augmentIds": ["sil", "missing"], "types": []},
                {"comboId": 5, "championId": "Zed", "augmentIds": ["sil"], "types": []},
            ]}),
            meta: json!({"schema_version": 1, "mode": "normal", "patch": "16.23"}),
            names: json!({
                "1": {"name": "银", "rarity": "silver"}, "2": {"name": "金", "rarity": "gold"},
                "3": {"name": "棱", "rarity": "prismatic"}, "4": {"name": "新", "rarity": "silver"},
                "5": {"name": "双", "rarity": "gold"}, "6": {"name": "双", "rarity": "gold"},
            }),
            heroes: json!({"103": hero_stats(900_000, 0.5, false), "266": hero_stats(900_000, 0.48, false)}),
            hero_augments: json!({
                "103": {"1": hero_stats(5000, 0.55, false), "2": hero_stats(149, 0.6, false),
                        "3": hero_stats(200, 0.56, true), "4": hero_stats(2000, 0.45, false),
                        "5": hero_stats(5000, 0.9, false)},
                "266": {"1": hero_stats(5000, 0.5, false)},
            }),
            high: (
                json!({"103": hero_stats(20_000, 0.52, false), "266": hero_stats(100, 0.4, false)}),
                json!({"103": {"1": hero_stats(400, 0.58, false), "2": hero_stats(149, 0.9, false),
                               "4": hero_stats(100, 0.9, true)},
                       "266": {"1": hero_stats(5000, 0.99, false)}}),
            ),
            champions: json!({"version": "16.23.1", "data": {
                "Ahri": {"key": "103", "name": "Ahri", "tags": ["Mage", "Assassin"]},
                "Aatrox": {"key": "266", "name": "Aatrox", "tags": ["Fighter"]},
                "Zed": {"key": "238", "name": "Zed", "tags": []},
            }}),
        }
    }

    fn augment_sources(a: &Augments) -> AugmentSources<'_> {
        AugmentSources {
            export: &a.export,
            combos: &a.combos,
            meta: &a.meta,
            names: &a.names,
            heroes: &a.heroes,
            hero_augments: &a.hero_augments,
            high: Some((&a.high.0, &a.high.1)),
            champions: &a.champions,
        }
    }

    #[test]
    fn builds_augments_json_matching_dataset_schema() {
        let a = augment_fixture();
        let built = build_augments_json(&augment_sources(&a), 3).unwrap();
        assert_eq!(
            (
                built.patch.as_str(),
                built.stats_date.as_str(),
                built.augments
            ),
            ("26.23", "2026-12-07", 6)
        );
        assert_eq!(built.champions, 3);
        assert!(built.json.ends_with("}\n") && !built.json.contains('\r'));

        let data: Dataset = serde_json::from_str(&built.json).unwrap();
        assert_eq!(data.patch, "26.23");
        assert_eq!(data.stats_date.as_deref(), Some("2026-12-07"));
        assert_eq!(data.champions["ahri"].name, "Ahri");

        let doc: Value = serde_json::from_str(&built.json).unwrap();
        let ids: Vec<&str> = doc["augments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["fresh", "gld", "pri", "sil", "twin_a", "twin_b"]);
        assert_eq!(
            doc["augments"][0],
            json!({"id": "fresh", "name": "FRESH", "rarity": "silver", "pick_rate": 7.5,
                   "pick_change": 1.5, "rank_change": -2, "new_in_data": true})
        );
        assert_eq!(
            doc["champions"]["ahri"],
            json!({"id": 103, "name": "Ahri", "role": "Mage"})
        );
        assert_eq!(doc["champions"]["zed"]["role"], "");
        // Joke, unknown-augment and single-augment combos are dropped; partners are named.
        assert_eq!(
            doc["combo_hints"],
            json!({"ahri": {"sil": "PRI", "pri": "SIL", "gld": "SIL"}})
        );
    }

    #[test]
    fn champion_augments_prefer_high_band_then_overall() {
        let a = augment_fixture();
        let doc: Value =
            serde_json::from_str(&build_augments_json(&augment_sources(&a), 3).unwrap().json)
                .unwrap();
        let picks = &doc["champion_augments"];
        // sil: high band qualifies (400 games), +6.0 * (400/600) = +4.0 pp over high-band win (0.52).
        // gld: too few games in both bands (149 < 150): dropped.
        // pri: overall qualifies at 200 games even with AramHex's low_sample flag: +6.0 * (200/400) = +3.0 pp.
        // fresh: high band too small (100 < 150), so overall applies: -5.0 * (2000/2200) = -4.5 pp.
        // twin_a/b share a name, so they cannot be matched to a numeric id.
        assert_eq!(
            picks["ahri"],
            json!({"win": 0.52, "augments": {"sil": [4.0, 400], "pri": [3.0, 200], "fresh": [-4.5, 2000]}})
        );
        // The high band has too few hero games (100 < 5000): overall data is used (+2.0 * 5000/5200 = +1.9).
        assert_eq!(
            picks["aatrox"],
            json!({"win": 0.48, "augments": {"sil": [1.9, 5000]}})
        );
        assert!(picks.get("zed").is_none());

        // Without the high band everything comes from overall data (+5.0 * 5000/5200 = +4.8).
        let mut sources = augment_sources(&a);
        sources.high = None;
        let doc: Value =
            serde_json::from_str(&build_augments_json(&sources, 3).unwrap().json).unwrap();
        assert_eq!(
            doc["champion_augments"]["ahri"]["augments"]["sil"],
            json!([4.8, 5000])
        );
    }

    #[test]
    fn champion_augments_are_skipped_when_patches_disagree() {
        let mut a = augment_fixture();
        a.meta["patch"] = json!("16.24");
        a.champions["version"] = json!("16.24.1");
        let built = build_augments_json(&augment_sources(&a), 3).unwrap();
        let doc: Value = serde_json::from_str(&built.json).unwrap();
        assert_eq!(doc["champion_augments"], json!({}));
        serde_json::from_str::<Dataset>(&built.json).unwrap();
    }

    #[test]
    fn rejects_bad_augment_data() {
        let a = augment_fixture();
        assert!(
            build_augments_json(&augment_sources(&a), 4).is_err(),
            "too few champions"
        );

        let mut bad = augment_fixture();
        bad.export["schemaVersion"] = json!(2);
        assert!(build_augments_json(&augment_sources(&bad), 3).is_err());

        let mut bad = augment_fixture();
        bad.export["rows"][0]["pickRate"] = json!(120.0);
        assert!(build_augments_json(&augment_sources(&bad), 3).is_err());

        let mut bad = augment_fixture();
        bad.export["rows"] = json!([bad.export["rows"][0].clone()]);
        assert!(
            build_augments_json(&augment_sources(&bad), 3).is_err(),
            "missing rarities"
        );

        let mut bad = augment_fixture();
        bad.combos["rows"] = json!([]);
        assert!(build_augments_json(&augment_sources(&bad), 3).is_err());

        let mut bad = augment_fixture();
        bad.champions["version"] = json!("16.22.1");
        assert!(build_augments_json(&augment_sources(&bad), 3).is_err());
    }

    struct Builds_ {
        meta: Value,
        routes: Value,
        hero_items: Value,
        holdings: Value,
        holders: Value,
        recommended_holders: Value,
        weapon_table: Value,
        champions: Value,
        dragon_items: Value,
        catalog: Value,
    }

    fn build_fixture() -> Builds_ {
        let stats = |games: u64, win: f64| hero_stats(games, win, false);
        Builds_ {
            meta: json!({"schema_version": 1, "mode": "normal", "patch": "16.23",
                "snapshot_at": "2026-12-07T08:00:00+08:00", "matches": {"valid": 12345},
                "files": {"core_builds.json": {}, "hero_items.json": {},
                    "hero_item_holdings.json": {}, "equipment_heroes.json": {},
                    "equipment_recommendation_heroes.json": {}, "hero_augment_items.json": {}}}),
            routes: json!({
                "103": [{"items": ["3089", "4645", "123430"], "games": 100, "win": 0.54321},
                        {"items": ["3089", "9999", "4645"], "games": 5, "win": 0.5}],
                "266": [{"items": ["3074", "3074", "6333"], "games": 50, "win": 0.5}],
            }),
            hero_items: json!({
                "103": {"3089": stats(6000, 0.52), "4645": stats(5000, 0.51), "123430": stats(1000, 0.6),
                        "2065": stats(90, 0.5), "6333": hero_hist(5000)},
                "266": {"6333": stats(3000, 0.5), "3074": stats(2000, 0.5)},
            }),
            holdings: json!({
                "103": {"3020": stats(4000, 0.5126), "3158": stats(100, 0.5), "3009": stats(3000, 0.5),
                        "3089": stats(9000, 0.5)},
                "266": {"3009": stats(1000, 0.5)},
            }),
            holders: json!({"103": stats(10_000, 0.5), "266": stats(5000, 0.5)}),
            recommended_holders: json!({"103": stats(20_000, 0.5169), "266": stats(10_000, 0.49),
                                         "238": stats(0, 0.5)}),
            weapon_table: json!({"103": {"3081": {"items": [
                {"item": "4646", "games": 300, "low_sample": false},
                {"item": "4645", "games": 900, "low_sample": false},
                {"item": "3089", "games": 5000, "low_sample": true},
                {"item": "2065", "games": 100, "low_sample": false}]}}}),
            champions: json!({"version": "16.23.1", "data": {
                "Ahri": {"key": "103", "info": {"attack": 3, "magic": 8}},
                "Aatrox": {"key": "266", "info": {"attack": 8, "magic": 3}},
                "Zed": {"key": "238", "info": {"attack": 9, "magic": 1}},
                "Orphan": {"key": "999", "info": {}},
            }}),
            dragon_items: json!({"data": {
                "3089": {"name": "Rabadon's Deathcap", "tags": ["SpellDamage", ""]},
                "4645": {"name": "Shadowflame", "tags": ["SpellDamage"]},
                "3430": {"name": "Rite of Ruin dd", "tags": ["Health"]},
                "3020": {"name": "Sorcerer's Shoes", "tags": ["Boots"]},
                "3074": {"name": "Ravenous Hydra", "tags": ["Damage"]},
                "6333": {"name": "Death's Dance", "tags": ["Damage", "SpellDamage"]},
                "4646": {"name": "Stormsurge", "tags": ["SpellDamage"]},
                "2065": {"name": "Shurelya's Battlesong", "tags": []},
            }}),
            catalog: json!({"rows": [
                {"gameItemId": "123430", "name": {"en": "Rite of Ruin"}, "category": "legendary"},
                {"gameItemId": "3020", "name": {"en": "Sorcerer's Shoes"}, "category": "boots_tier2"},
                {"gameItemId": "3158", "name": {"en": "Ionian Boots"}, "category": "boots_tier2"},
                {"gameItemId": "3009", "name": {"en": "Boots of Swiftness"}, "category": "boots_tier2"},
                {"gameItemId": "3089", "name": {"en": "Rabadon's Deathcap"}, "category": "legendary"},
                {"gameItemId": "nameless", "category": "legendary"},
            ]}),
        }
    }

    fn hero_hist(games: u64) -> Value {
        hero_stats(games, 0.5, false)
    }

    fn build_sources(b: &Builds_) -> BuildSources<'_> {
        BuildSources {
            meta: &b.meta,
            routes: &b.routes,
            hero_items: &b.hero_items,
            holdings: &b.holdings,
            holders: &b.holders,
            recommended_holders: &b.recommended_holders,
            weapon_table: Some(&b.weapon_table),
            champions: &b.champions,
            dragon_items: &b.dragon_items,
            catalog: &b.catalog,
        }
    }

    #[test]
    fn builds_builds_json_matching_builds_schema() {
        let b = build_fixture();
        let built = build_builds_json(&build_sources(&b), 2).unwrap();
        assert_eq!((built.source_patch.as_str(), built.champions), ("16.23", 2));
        assert!(built.json.ends_with("}\n") && !built.json.contains('\r'));

        let parsed: Builds = serde_json::from_str(&built.json).unwrap();
        assert_eq!(
            (parsed.source_patch.as_str(), parsed.games),
            ("16.23", 12345)
        );
        assert!(parsed.is_ap("ahri"));
        assert!(!parsed.is_ap("aatrox"));
        assert_eq!(parsed.weapon("ahri"), ["Shadowflame", "Stormsurge"]);

        let doc: Value = serde_json::from_str(&built.json).unwrap();
        assert_eq!(doc["snapshot"], "2026-12-07");
        assert!(
            doc["attribution"]
                .as_str()
                .unwrap()
                .contains("CC BY-NC 4.0")
        );
        let ahri = &doc["champions"]["ahri"];
        assert_eq!(ahri["games"], 20_000);
        assert_eq!(ahri["win"], 0.5169);
        assert_eq!(ahri["ap"], true);
        // Six-digit mode ids fold to four digits, and unknown-item routes are skipped.
        assert_eq!(
            ahri["routes"],
            json!([{"items": [3089, 4645, 3430], "games": 100, "win": 0.5432}])
        );
        // At least 1% of 20 000 games and not low-sample; most played first.
        assert_eq!(
            ahri["items"],
            json!([
                [3089, 6000, 0.52],
                [4645, 5000, 0.51],
                [6333, 5000, 0.5],
                [3430, 1000, 0.6]
            ])
        );
        // Boots: at least 3% of 10 000 holder games and category boots_tier2 only.
        assert_eq!(
            ahri["boots"],
            json!([[3020, 4000, 0.5126], [3009, 3000, 0.5]])
        );
        assert_eq!(ahri["boot_games"], 10_000);
        assert_eq!(ahri["weapon"], json!([4645, 4646]));
        assert_eq!(doc["items"]["3430"]["name"], "Rite of Ruin");
        assert_eq!(doc["items"]["3089"]["tags"], json!(["SpellDamage"]));
        assert!(doc["items"].get("9999").is_none());
        // Skipped: no recommendation sample (zed), no data (orphan). Fighters without boots omit them.
        assert!(doc["champions"].get("zed").is_none() && doc["champions"].get("orphan").is_none());
        let aatrox = &doc["champions"]["aatrox"];
        assert_eq!(aatrox["ap"], false);
        assert!(aatrox.get("weapon").is_none());
        assert_eq!(aatrox["boots"], json!([[3009, 1000, 0.5]]));
    }

    #[test]
    fn rejects_bad_build_data() {
        let b = build_fixture();
        assert!(
            build_builds_json(&build_sources(&b), 3).is_err(),
            "too few champions"
        );

        let mut bad = build_fixture();
        bad.meta["mode"] = json!("aram");
        assert!(build_builds_json(&build_sources(&bad), 2).is_err());

        let mut bad = build_fixture();
        bad.meta["files"]
            .as_object_mut()
            .unwrap()
            .remove("core_builds.json");
        assert!(build_builds_json(&build_sources(&bad), 2).is_err());

        let mut bad = build_fixture();
        bad.champions["version"] = json!("16.22.1");
        assert!(build_builds_json(&build_sources(&bad), 2).is_err());
    }

    #[test]
    fn ap_falls_back_to_champion_info_without_item_tags() {
        let mut b = build_fixture();
        b.hero_items = json!({});
        let doc: Value =
            serde_json::from_str(&build_builds_json(&build_sources(&b), 2).unwrap().json).unwrap();
        assert_eq!(doc["champions"]["ahri"]["ap"], true);
        assert_eq!(doc["champions"]["aatrox"]["ap"], false);
        assert_eq!(doc["champions"]["ahri"]["items"], json!([]));
    }
}
