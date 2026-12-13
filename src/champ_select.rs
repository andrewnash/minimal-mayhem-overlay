//! Lite Champ Select overlay data source and planner: reads the local League Client (LCU)
//! `lockfile` and polls `GET /lol-champ-select/v1/session` over loopback HTTPS (WinHTTP, zero
//! extra crates) only while the League Client window (`RCLIENT`) is focused.

use crate::{builds::Builds, tiers::Dataset};
use serde::Deserialize;
use std::{
    collections::HashMap,
    ffi::c_void,
    path::{Path, PathBuf},
    ptr,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND},
        Networking::WinHttp::*,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    },
    core::{PCWSTR, PWSTR, w},
};

/// Maximum number of bench champions shown in the lite panel (sorted highest WR first).
const MAX_BENCH_ROWS: usize = 8;

/// Result of one [`LcuClient::poll`].
#[derive(Debug, PartialEq, Eq)]
pub enum ChampSelectPoll {
    /// Session state is identical to the previous poll.
    Unchanged,
    /// Player is in Champ Select with updated picks or bench.
    Updated(ChampSelectState),
    /// League Client is not in Champ Select (or unreachable).
    NotInChampSelect,
}

/// Minimal Champ Select snapshot needed for the lite win-rate panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChampSelectState {
    pub local_champion_id: u32,
    pub team_champion_ids: Vec<u32>,
    pub bench_champion_ids: Vec<u32>,
    pub bench_enabled: bool,
    /// Optional fallback map from numeric champion ID to `(lowercase_key, display_name)` fetched
    /// from the local LCU assets endpoint only when `Dataset::champions` lacks numeric IDs.
    pub extra_names: Vec<(u32, String, String)>,
}

/// Visual tone for one row of the Champ Select lite panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowTone {
    Header,
    You,
    Upgrade,
    Normal,
    Muted,
}

/// One pre-formatted line ready for GDI rendering in the Champ Select overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChampSelectRow {
    pub tier: Option<char>,
    pub tone: RowTone,
    pub text: Vec<u16>,
}

/// Parsed League Client `lockfile` (`LeagueClient:<pid>:<port>:<password>:<protocol>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lockfile {
    pub port: u16,
    pub password: String,
}

pub fn parse_lockfile(content: &str) -> Option<Lockfile> {
    let mut parts = content.trim().split(':');
    let _name = parts.next()?;
    let _pid = parts.next()?;
    let port: u16 = parts.next()?.parse().ok()?;
    let password = parts.next()?;
    let protocol = parts.next()?;
    if port == 0 || password.is_empty() || !protocol.eq_ignore_ascii_case("https") {
        return None;
    }
    Some(Lockfile {
        port,
        password: password.to_string(),
    })
}

/// Standard RFC 4648 Base64 encoder for the LCU `Basic` auth header (`riot:<password>`).
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn auth_header_wide(password: &str) -> Vec<u16> {
    let encoded = base64_encode(format!("riot:{password}").as_bytes());
    format!("Authorization: Basic {encoded}\r\n")
        .encode_utf16()
        .collect()
}

/// Finds candidate `lockfile` paths from the focused League Client window's executable path,
/// falling back to the standard Riot Games install directories.
fn lockfile_candidates(client_hwnd: HWND) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(exe) = process_exe_path(client_hwnd) {
        if let Some(dir) = exe.parent() {
            paths.push(dir.join("lockfile"));
            if let Some(parent) = dir.parent() {
                paths.push(parent.join("lockfile"));
            }
        }
    }
    for fallback in [
        r"C:\Riot Games\League of Legends\lockfile",
        r"D:\Riot Games\League of Legends\lockfile",
    ] {
        let path = PathBuf::from(fallback);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn process_exe_path(hwnd: HWND) -> Option<PathBuf> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn read_lockfile(client_hwnd: HWND) -> Option<Lockfile> {
    for path in lockfile_candidates(client_hwnd) {
        if let Some(lock) = read_lockfile_at(&path) {
            return Some(lock);
        }
    }
    None
}

fn read_lockfile_at(path: &Path) -> Option<Lockfile> {
    let content = std::fs::read_to_string(path).ok()?;
    parse_lockfile(&content)
}

struct Handle(*mut c_void);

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

/// Loopback WinHTTP client for the League Client Update (LCU) API.
#[derive(Default)]
pub struct LcuClient {
    // Declared before `session` so the connection closes first.
    connection: Option<Handle>,
    session: Option<Handle>,
    port: u16,
    auth_header: Vec<u16>,
    summary_cache: HashMap<u32, (String, String)>,
    summary_fetched: bool,
    last_state: Option<ChampSelectState>,
    was_in_champ_select: bool,
}

impl LcuClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn in_champ_select(&self) -> bool {
        self.was_in_champ_select
    }

    /// Releases WinHTTP handles and resets cached state when League Client loses focus.
    pub fn reset(&mut self) {
        self.connection = None;
        self.session = None;
        self.port = 0;
        self.auth_header.clear();
        self.summary_cache.clear();
        self.summary_fetched = false;
        self.last_state = None;
        self.was_in_champ_select = false;
    }

    /// Polls `/lol-champ-select/v1/session` and reports changes only when picks or bench change.
    pub fn poll(&mut self, client_hwnd: HWND, data: &Dataset) -> ChampSelectPoll {
        let raw = match self.fetch_session(client_hwnd) {
            Some(body) => body,
            None => {
                let changed = self.was_in_champ_select || self.last_state.is_some();
                self.was_in_champ_select = false;
                self.last_state = None;
                return if changed {
                    ChampSelectPoll::NotInChampSelect
                } else {
                    ChampSelectPoll::Unchanged
                };
            }
        };
        let Some(mut state) = parse_session(&raw) else {
            let changed = self.was_in_champ_select || self.last_state.is_some();
            self.was_in_champ_select = false;
            self.last_state = None;
            return if changed {
                ChampSelectPoll::NotInChampSelect
            } else {
                ChampSelectPoll::Unchanged
            };
        };

        // If any champion ID isn't present in `data.champions` (e.g. an older override snapshot),
        // load LCU's local `champion-summary.json` once so every ID still resolves cleanly.
        let any_missing = state
            .all_ids()
            .any(|id| id > 0 && data.champion_by_id(id).is_none());
        if any_missing && !self.summary_fetched {
            self.summary_fetched = true;
            if let Some(summary_bytes) =
                self.get_path(w!("/lol-game-data/assets/v1/champion-summary.json"))
            {
                self.summary_cache = parse_champion_summary(&summary_bytes);
            }
        }
        if any_missing && !self.summary_cache.is_empty() {
            let mut extra = Vec::new();
            for id in state.all_ids() {
                if id > 0
                    && data.champion_by_id(id).is_none()
                    && !extra.iter().any(|(seen, _, _)| *seen == id)
                    && let Some((key, name)) = self.summary_cache.get(&id)
                {
                    extra.push((id, key.clone(), name.clone()));
                }
            }
            state.extra_names = extra;
        }

        self.was_in_champ_select = true;
        if self.last_state.as_ref() == Some(&state) {
            return ChampSelectPoll::Unchanged;
        }
        self.last_state = Some(state.clone());
        ChampSelectPoll::Updated(state)
    }

    fn ensure_connected(&mut self, client_hwnd: HWND) -> bool {
        if self.connection.is_some() {
            return true;
        }
        let Some(lock) = read_lockfile(client_hwnd) else {
            return false;
        };
        let null = PCWSTR::null();
        unsafe {
            let Some(session) = Handle::new(WinHttpOpen(
                w!("Minimal Mayhem Overlay"),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null,
                null,
                0,
            )) else {
                return false;
            };
            if WinHttpSetTimeouts(session.0, 250, 250, 250, 250).is_err() {
                return false;
            }
            let Some(connection) =
                Handle::new(WinHttpConnect(session.0, w!("127.0.0.1"), lock.port, 0))
            else {
                return false;
            };
            self.session = Some(session);
            self.connection = Some(connection);
            self.port = lock.port;
            self.auth_header = auth_header_wide(&lock.password);
            self.summary_cache.clear();
            self.summary_fetched = false;
            true
        }
    }

    fn drop_connection(&mut self) {
        self.connection = None;
        self.session = None;
        self.port = 0;
        self.auth_header.clear();
    }

    fn fetch_session(&mut self, client_hwnd: HWND) -> Option<Vec<u8>> {
        let reused = self.connection.is_some();
        if !self.ensure_connected(client_hwnd) {
            return None;
        }
        let path = w!("/lol-champ-select/v1/session");
        match lcu_request(self.connection.as_ref()?, path, &self.auth_header) {
            Ok(body) => body,
            Err(()) => {
                self.drop_connection();
                if !reused || !self.ensure_connected(client_hwnd) {
                    return None;
                }
                match lcu_request(self.connection.as_ref()?, path, &self.auth_header) {
                    Ok(body) => body,
                    Err(()) => {
                        self.drop_connection();
                        None
                    }
                }
            }
        }
    }

    fn get_path(&mut self, path: PCWSTR) -> Option<Vec<u8>> {
        lcu_request(self.connection.as_ref()?, path, &self.auth_header)
            .ok()
            .flatten()
    }
}

/// One authenticated loopback GET on an open LCU connection.
/// `Err(())` indicates a transport failure (client restarted / stale socket); `Ok(None)` means
/// the client answered with a non-200 status (e.g. 404 outside Champ Select).
fn lcu_request(
    connection: &Handle,
    path: PCWSTR,
    auth_header: &[u16],
) -> Result<Option<Vec<u8>>, ()> {
    let null = PCWSTR::null();
    unsafe {
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            path,
            null,
            null,
            ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))
        .ok_or(())?;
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
        WinHttpSendRequest(request.0, Some(auth_header), None, 0, 0, 0).map_err(|_| ())?;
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
        let mut buffer = [0u8; 8192];
        while body.len() < 2 * 1024 * 1024 {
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

impl ChampSelectState {
    fn all_ids(&self) -> impl Iterator<Item = u32> + '_ {
        std::iter::once(self.local_champion_id)
            .chain(self.team_champion_ids.iter().copied())
            .chain(self.bench_champion_ids.iter().copied())
    }

    fn resolve_champion<'a>(&'a self, data: &'a Dataset, id: u32) -> Option<(&'a str, &'a str)> {
        if id == 0 {
            return None;
        }
        if let Some((key, champ)) = data.champion_by_id(id) {
            return Some((key, champ.name.as_str()));
        }
        self.extra_names
            .iter()
            .find(|(entry_id, _, _)| *entry_id == id)
            .map(|(_, key, name)| (key.as_str(), name.as_str()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LcuSession {
    #[serde(default = "default_cell")]
    local_player_cell_id: i64,
    #[serde(default)]
    my_team: Vec<TeamMember>,
    #[serde(default)]
    bench_enabled: bool,
    #[serde(default)]
    bench_champions: Vec<BenchEntry>,
}

fn default_cell() -> i64 {
    -1
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamMember {
    #[serde(default = "default_cell")]
    cell_id: i64,
    #[serde(default)]
    champion_id: u32,
    #[serde(default)]
    champion_pick_intent: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BenchEntry {
    #[serde(default)]
    champion_id: u32,
}

#[derive(Deserialize)]
struct SummaryEntry {
    #[serde(default)]
    id: i32,
    #[serde(default)]
    alias: String,
    #[serde(default)]
    name: String,
}

pub fn parse_session(bytes: &[u8]) -> Option<ChampSelectState> {
    let session: LcuSession = serde_json::from_slice(bytes).ok()?;
    let pick_of = |member: &TeamMember| {
        if member.champion_id > 0 {
            member.champion_id
        } else {
            member.champion_pick_intent
        }
    };
    let local_champion_id = session
        .my_team
        .iter()
        .find(|m| m.cell_id == session.local_player_cell_id)
        .map(pick_of)
        .unwrap_or(0);
    let team_champion_ids: Vec<u32> = session
        .my_team
        .iter()
        .map(pick_of)
        .filter(|&id| id > 0)
        .collect();
    let mut bench_champion_ids = Vec::new();
    for entry in session.bench_champions {
        if entry.champion_id > 0 && !bench_champion_ids.contains(&entry.champion_id) {
            bench_champion_ids.push(entry.champion_id);
        }
    }
    if local_champion_id == 0 && team_champion_ids.is_empty() && bench_champion_ids.is_empty() {
        return None;
    }
    Some(ChampSelectState {
        local_champion_id,
        team_champion_ids,
        bench_champion_ids,
        bench_enabled: session.bench_enabled,
        extra_names: Vec::new(),
    })
}

fn parse_champion_summary(bytes: &[u8]) -> HashMap<u32, (String, String)> {
    let Ok(entries) = serde_json::from_slice::<Vec<SummaryEntry>>(bytes) else {
        return HashMap::new();
    };
    entries
        .into_iter()
        .filter(|e| e.id > 0 && !e.alias.is_empty())
        .map(|e| (e.id as u32, (e.alias.to_ascii_lowercase(), e.name)))
        .collect()
}

/// Grades a champion's ARAM Mayhem win rate into S–D (calibrated to the 173-champion distribution).
pub fn champion_tier(win_rate: f64) -> char {
    match win_rate {
        w if w >= 53.0 => 'S',
        w if w >= 51.0 => 'A',
        w if w >= 49.0 => 'B',
        w if w >= 47.0 => 'C',
        _ => 'D',
    }
}

struct ChampEntry<'a> {
    id: u32,
    name: &'a str,
    win_rate: Option<f64>,
    tag: &'static str,
}

fn lookup_entry<'a>(
    state: &'a ChampSelectState,
    data: &'a Dataset,
    builds: &'a Builds,
    id: u32,
) -> Option<ChampEntry<'a>> {
    let (key, name) = state.resolve_champion(data, id)?;
    let overview = builds.champion_overview(key);
    let win_rate = data
        .champion_win_rate(key)
        .or_else(|| overview.map(|(win, _, _)| win));
    let tag = overview.map_or("", |(_, _, tag)| tag);
    Some(ChampEntry {
        id,
        name,
        win_rate,
        tag,
    })
}

fn row(tier: Option<char>, tone: RowTone, text: String) -> ChampSelectRow {
    ChampSelectRow {
        tier,
        tone,
        text: text.encode_utf16().collect(),
    }
}

fn format_tag(tag: &str) -> String {
    if tag.is_empty() {
        String::new()
    } else {
        format!("  ({tag})")
    }
}

/// Builds the compact Champ Select win-rate panel rows.
pub fn build_rows(
    state: &ChampSelectState,
    data: &Dataset,
    builds: &Builds,
) -> Option<Vec<ChampSelectRow>> {
    let local = lookup_entry(state, data, builds, state.local_champion_id);
    let mut bench: Vec<ChampEntry<'_>> = state
        .bench_champion_ids
        .iter()
        .filter_map(|&id| lookup_entry(state, data, builds, id))
        .collect();
    bench.sort_by(|a, b| {
        b.win_rate
            .unwrap_or(-1.0)
            .total_cmp(&a.win_rate.unwrap_or(-1.0))
            .then_with(|| a.name.cmp(b.name))
    });
    let team: Vec<ChampEntry<'_>> = state
        .team_champion_ids
        .iter()
        .filter_map(|&id| lookup_entry(state, data, builds, id))
        .collect();
    if local.is_none() && bench.is_empty() && team.is_empty() {
        return None;
    }

    let mut rows = Vec::new();
    let header = if state.bench_enabled {
        format!("ARAM Mayhem  ·  Patch {}", data.patch)
    } else {
        format!("Champ Select  ·  Mayhem WR ({})", data.patch)
    };
    rows.push(row(None, RowTone::Header, header));

    let local_wr = local.as_ref().and_then(|c| c.win_rate);
    let best_bench_wr = bench.first().and_then(|c| c.win_rate);

    if let Some(me) = &local {
        let holding_best = !bench.is_empty()
            && local_wr.is_some_and(|mine| best_bench_wr.is_none_or(|best| mine >= best));
        let prefix = if holding_best { "★ YOU" } else { "YOU" };
        let wr_text = me
            .win_rate
            .map_or_else(|| "—".into(), |w| format!("{w:.1}%"));
        rows.push(row(
            me.win_rate.map(champion_tier),
            RowTone::You,
            format!("{prefix}  {wr_text}  {}{}", me.name, format_tag(me.tag)),
        ));
    }

    if !bench.is_empty() {
        rows.push(row(None, RowTone::Muted, "Bench  ·  best WR first".into()));
        for entry in bench.iter().take(MAX_BENCH_ROWS) {
            let delta = entry
                .win_rate
                .zip(local_wr)
                .map(|(bench_wr, mine)| bench_wr - mine);
            let is_upgrade = delta.is_some_and(|d| d >= 0.5);
            let wr_text = match (entry.win_rate, delta, is_upgrade) {
                (Some(w), Some(d), true) => format!("★ {w:.1}% ({d:+.1})"),
                (Some(w), _, _) => format!("{w:.1}%"),
                (None, _, _) => "—".into(),
            };
            rows.push(row(
                entry.win_rate.map(champion_tier),
                if is_upgrade {
                    RowTone::Upgrade
                } else {
                    RowTone::Normal
                },
                format!("{wr_text}  {}{}", entry.name, format_tag(entry.tag)),
            ));
        }
    } else {
        // Before anyone rerolls (or in modes without a bench), show teammates' WRs directly.
        let mut teammates_shown = 0;
        for entry in &team {
            if Some(entry.id) == local.as_ref().map(|m| m.id) {
                continue;
            }
            let wr_text = entry
                .win_rate
                .map_or_else(|| "—".into(), |w| format!("{w:.1}%"));
            rows.push(row(
                entry.win_rate.map(champion_tier),
                RowTone::Normal,
                format!("{wr_text}  {}{}", entry.name, format_tag(entry.tag)),
            ));
            teammates_shown += 1;
            if teammates_shown >= 4 {
                break;
            }
        }
    }

    if !team.is_empty() {
        rows.push(row(None, RowTone::Muted, team_summary(&team)));
    }
    Some(rows)
}

fn team_summary(team: &[ChampEntry<'_>]) -> String {
    let mut ad = 0usize;
    let mut ap = 0usize;
    let mut tank = 0usize;
    let mut supp = 0usize;
    let mut wr_sum = 0.0;
    let mut wr_count = 0usize;
    for entry in team {
        match entry.tag {
            "AD" => ad += 1,
            "AP" => ap += 1,
            "Tank" => tank += 1,
            "Supp" => supp += 1,
            _ => {}
        }
        if let Some(w) = entry.win_rate {
            wr_sum += w;
            wr_count += 1;
        }
    }
    let mut parts = Vec::new();
    if ad > 0 {
        parts.push(format!("{ad} AD"));
    }
    if ap > 0 {
        parts.push(format!("{ap} AP"));
    }
    if tank > 0 {
        parts.push(format!("{tank} Tank"));
    }
    if supp > 0 {
        parts.push(format!("{supp} Supp"));
    }
    let warn = if ad >= 4 || ap >= 4 { " (!)" } else { "" };
    let comp = if parts.is_empty() {
        format!("Team ({})", team.len())
    } else {
        format!("Team: {}{warn}", parts.join(" · "))
    };
    if wr_count > 0 {
        format!("{comp}  ·  Avg {:.1}%", wr_sum / wr_count as f64)
    } else {
        comp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lockfile_and_encodes_basic_auth() {
        let lock = parse_lockfile("LeagueClient:12345:54321:abcDEF_123:https\r\n").unwrap();
        assert_eq!(lock.port, 54321);
        assert_eq!(lock.password, "abcDEF_123");
        assert!(parse_lockfile("bad:line").is_none());
        assert!(parse_lockfile("LeagueClient:1:0:pass:https").is_none());
        assert!(parse_lockfile("LeagueClient:1:1234:pass:http").is_none());
        assert_eq!(base64_encode(b"riot:secret"), "cmlvdDpzZWNyZXQ=");
        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"ab"), "YWI=");
    }

    #[test]
    fn parses_lcu_session_and_ranks_bench_upgrades() {
        let data = Dataset::load();
        let builds = Builds::load();
        // Ashe (22, ~43.9%) on player, Yasuo (157, ~59.1%) + Ahri (103, ~51.9%) on bench.
        let json = br#"{
            "localPlayerCellId": 1,
            "benchEnabled": true,
            "myTeam": [
                {"cellId": 0, "championId": 103},
                {"cellId": 1, "championId": 22},
                {"cellId": 2, "championId": 222},
                {"cellId": 3, "championId": 555},
                {"cellId": 4, "championId": 4}
            ],
            "benchChampions": [
                {"championId": 103},
                {"championId": 157},
                {"championId": 157}
            ]
        }"#;
        let state = parse_session(json).unwrap();
        assert_eq!(state.local_champion_id, 22);
        assert_eq!(state.bench_champion_ids, vec![103, 157]);

        let rows = build_rows(&state, &data, &builds).unwrap();
        let texts: Vec<String> = rows
            .iter()
            .map(|r| String::from_utf16_lossy(&r.text))
            .collect();
        assert!(texts[0].starts_with("ARAM Mayhem"), "{texts:?}");
        assert!(
            texts[1].contains("YOU") && texts[1].contains("Ashe"),
            "{texts:?}"
        );
        assert_eq!(rows[1].tone, RowTone::You);
        assert_eq!(texts[2], "Bench  ·  best WR first");
        // Yasuo (~59.1%) must be ranked above Ahri (~51.9%) and flagged as an upgrade over Ashe.
        assert!(
            texts[3].starts_with("★ ") && texts[3].contains("Yasuo"),
            "{texts:?}"
        );
        assert_eq!(rows[3].tier, Some('S'));
        assert_eq!(rows[3].tone, RowTone::Upgrade);
        assert!(texts[4].contains("Ahri"), "{texts:?}");
        assert!(
            texts.last().unwrap().starts_with("Team:") && texts.last().unwrap().contains("Avg "),
            "{texts:?}"
        );
    }

    #[test]
    fn empty_bench_shows_teammates_and_marks_heavy_damage_comp() {
        let data = Dataset::load();
        let builds = Builds::load();
        // 4 AP champions + 1 AD champion, no bench yet.
        let json = br#"{
            "localPlayerCellId": 0,
            "benchEnabled": true,
            "myTeam": [
                {"cellId": 0, "championId": 103},
                {"cellId": 1, "championId": 99},
                {"cellId": 2, "championId": 134},
                {"cellId": 3, "championId": 7},
                {"cellId": 4, "championId": 222}
            ],
            "benchChampions": []
        }"#;
        let state = parse_session(json).unwrap();
        let rows = build_rows(&state, &data, &builds).unwrap();
        let texts: Vec<String> = rows
            .iter()
            .map(|r| String::from_utf16_lossy(&r.text))
            .collect();
        // Header + YOU + 4 teammates + Team summary = 7 rows.
        assert_eq!(rows.len(), 7, "{texts:?}");
        assert!(
            texts.last().unwrap().contains("4 AP") && texts.last().unwrap().contains("(!)"),
            "{texts:?}"
        );
    }

    #[test]
    fn bundled_dataset_has_numeric_ids_for_every_champion() {
        let data = Dataset::load();
        assert!(data.champions.len() > 150);
        for (key, champ) in &data.champions {
            assert!(champ.id > 0, "missing numeric id for {key}");
        }
        assert_eq!(data.champion_by_id(103).map(|(k, _)| k), Some("ahri"));
        assert_eq!(data.champion_by_id(157).map(|(k, _)| k), Some("yasuo"));
    }
}
