// No console window: the app lives in the notification area and logs to a file.
#![windows_subsystem = "windows"]

mod builds;
mod icons;
mod live;
mod scan;
mod tiers;
mod tray;

use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
                RegisterHotKey, UnregisterHotKey, VIRTUAL_KEY, VK_CONTROL, VK_F8, VK_M, VK_MENU,
                VK_SHIFT,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{Result, w},
};

const SCAN: i32 = 1;
const QUIT: i32 = 2;
const DETAILS: i32 = 3;
const TOGGLE_BUILDS: i32 = 4;
const SHOW_BUILD: i32 = 5;
/// Not a hotkey: the timer found the augment offer on screen.
const AUTO: i32 = 6;
const AUTO_POLL: Duration = Duration::from_millis(1000);
/// Key polling while League is focused, and the slow check for League otherwise.
const ACTIVE_TICK: u32 = 25;
const IDLE_TICK: u32 = 1000;
const CHAMPION_RETRY: Duration = Duration::from_secs(5);
/// Minimum time between saved scan samples, and the most sample files kept on disk.
const SAMPLE_GAP: Duration = Duration::from_secs(2);
const MAX_SAMPLE_FILES: usize = 600;
/// Below League's top-right score and timer readout.
const BUILD_TOP: i32 = 80;
const BUILD_WIDTH: i32 = 446;
const BUILD_HEIGHT: i32 = 144;
const BADGE_HEIGHT: i32 = 34;
const HINT_HEIGHT: i32 = 24;
const HINT_TOP: i32 = BADGE_HEIGHT + 3;
const CHAMPION_TOP: i32 = HINT_HEIGHT + 3;
const HEADER_HEIGHT: i32 = CHAMPION_TOP + HINT_HEIGHT + 3;
/// Inside each card's empty lower area, clear of the text and the reroll tabs below the cards.
const BADGE_CENTER_Y_PERCENT: i32 = 60;
const COLOR_KEY: COLORREF = COLORREF(0x00ff00ff);

thread_local! {
    static BADGES: RefCell<Vec<Badge>> = const { RefCell::new(Vec::new()) };
    static HEADER: RefCell<Option<Vec<u16>>> = const { RefCell::new(None) };
    static SHOW_BUILDS: Cell<bool> = const { Cell::new(true) };
    static BUILD_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static BUILD_ROWS: RefCell<Option<[BuildLine; 5]>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Badge {
    center: i32,
    stats: Option<tiers::CardStats>,
    hint: Option<Vec<u16>>,
    build_hint: Option<BuildLine>,
    champion_pick: Option<Vec<u16>>,
}

struct BuildLine {
    text: Vec<u16>,
    icons: [Option<icons::Icon>; 2],
}

impl BuildLine {
    fn new(label: String, items: &[&str]) -> Self {
        Self {
            text: label.encode_utf16().collect(),
            icons: std::array::from_fn(|i| items.get(i).and_then(|name| icons::find(name))),
        }
    }
}

fn main() {
    let check_ocr = std::env::args().nth(1).as_deref() == Some("--check-ocr");
    if check_ocr {
        tray::use_parent_console();
    } else {
        tray::redirect_logs();
        if tray::already_running() {
            return;
        }
    }
    if let Err(error) = run(check_ocr) {
        eprintln!("Minimal Mayhem Overlay stopped: {error}");
        if !check_ocr {
            tray::alert(&format!("Minimal Mayhem Overlay stopped: {error}"));
        }
    }
}

fn run(check_ocr: bool) -> Result<()> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let engine = scan::english_ocr().inspect_err(|_| {
        let text = "Windows English OCR could not start. Add English (United States) in Settings > Time & language > Language & region.";
        eprintln!("{text}");
        if !check_ocr {
            tray::alert(text);
        }
    })?;
    if check_ocr {
        println!(
            "Windows OCR ready ({})",
            engine.RecognizerLanguage()?.LanguageTag()?
        );
        return Ok(());
    }
    let data: tiers::Dataset =
        serde_json::from_str(include_str!("../data/augments.json")).expect("bundled tier dataset");
    let tiers = data.tiers();
    let champion_override = std::env::args()
        .skip_while(|arg| arg != "--champion")
        .nth(1)
        .map(|name| name.to_ascii_lowercase());
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let overlay = create_overlay()?;
        let mut scan_timer = SetTimer(None, 0, IDLE_TICK, None);
        if scan_timer == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let mut active = false;
        // Kept alive until `run` returns; dropping it removes the tray icon.
        let tray = tray::Tray::new(&format!("Minimal Mayhem Overlay  ·  patch {}", data.patch))
            .inspect_err(|error| eprintln!("No tray icon: {error}"))
            .ok();
        if let Some(tray) = &tray
            && !std::env::args().any(|arg| arg == tray::STARTUP_FLAG)
        {
            tray.notify(
                "Running in the background",
                "Badges appear on their own when an ARAM Mayhem augment offer opens. Right-click the tray icon to quit or start with Windows.",
            );
        }
        println!(
            "Minimal Mayhem Overlay | patch {} | augment offers detected automatically | F8 or Ctrl+Shift+M rescan | Shift+F8 details | Alt+F8 refresh build | Ctrl+F8 toggle builds | Ctrl+Shift+F8 quit",
            data.patch
        );

        let build_overlay = create_overlay()?;
        BUILD_HWND.set(Some(build_overlay));
        let mut displayed = None;
        let mut message = MSG::default();
        let mut scan_held = false;
        let mut auto_shown = false;
        let mut misses = 0u8;
        let mut offer_cards = 3;
        let mut last_poll = Instant::now();
        let mut build_shown = false;
        let mut build_game = None;
        let mut champion: Option<&str> = None;
        let mut champion_checked: Option<Instant> = None;
        let mut last_sample = String::new();
        let mut last_saved: Option<Instant> = None;
        loop {
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread()),
                0 => return Ok(()),
                _ => {}
            }
            let action = if message.message == WM_HOTKEY {
                message.wParam.0 as i32
            } else if message.message == WM_TIMER
                && message.hwnd.0.is_null()
                && message.wParam.0 == scan_timer
            {
                let game = foreground_game();
                if game.is_some() != active {
                    // Poll keys and own the F8 shortcuts only while League is focused.
                    active = game.is_some();
                    set_hotkeys(active);
                    let _ = KillTimer(None, scan_timer);
                    scan_timer =
                        SetTimer(None, 0, if active { ACTIVE_TICK } else { IDLE_TICK }, None);
                }
                let Some(game) = game else {
                    scan_held = false;
                    if build_shown {
                        let _ = ShowWindow(build_overlay, SW_HIDE);
                        build_shown = false;
                    }
                    continue;
                };
                if build_game != Some(game) {
                    build_game = Some(game);
                    champion = None;
                    champion_checked = None;
                }
                if champion.is_none()
                    && champion_checked.is_none_or(|at| at.elapsed() >= CHAMPION_RETRY)
                {
                    champion_checked = Some(Instant::now());
                    champion = champion_override
                        .as_deref()
                        .or_else(|| live::champion(&data));
                }
                if SHOW_BUILDS.get()
                    && !build_shown
                    && let Some(rows) = champion.and_then(|id| build_rows(&data, id))
                {
                    build_shown = show_build(build_overlay, game, rows)?;
                }
                let ctrl = key_down(VK_CONTROL);
                let shift = key_down(VK_SHIFT);
                let held = !key_down(VK_MENU)
                    && if ctrl || shift {
                        ctrl && shift && key_down(VK_M)
                    } else {
                        key_down(VK_F8)
                    };
                let pressed = held && !scan_held;
                scan_held = held;
                if pressed {
                    SCAN
                } else if last_poll.elapsed() >= AUTO_POLL {
                    last_poll = Instant::now();
                    let Ok(area) = game_area(game) else {
                        continue;
                    };
                    if let Some(count) = scan::cards_open(&engine, &tiers, area) {
                        offer_cards = count;
                        misses = 0;
                        AUTO
                    } else {
                        if auto_shown {
                            misses += 1;
                            if misses >= 2 {
                                hide(overlay, &mut displayed);
                                auto_shown = false;
                            }
                        }
                        continue;
                    }
                } else {
                    continue;
                }
            } else {
                0
            };
            match message.message {
                WM_HOTKEY if message.wParam.0 == QUIT as usize => return Ok(()),
                WM_HOTKEY if message.wParam.0 == TOGGLE_BUILDS as usize => {
                    let show = !SHOW_BUILDS.get();
                    SHOW_BUILDS.set(show);
                    if !show && build_shown {
                        let _ = ShowWindow(build_overlay, SW_HIDE);
                        build_shown = false;
                    }
                    let _ = InvalidateRect(Some(overlay), None, false);
                    println!("Build options {}", if show { "on" } else { "off" });
                }
                WM_HOTKEY if message.wParam.0 == SHOW_BUILD as usize => {
                    // Re-detect the champion; the timer shows the panel again once found.
                    champion = None;
                    champion_checked = None;
                    if build_shown {
                        let _ = ShowWindow(build_overlay, SW_HIDE);
                        build_shown = false;
                    }
                    println!("Refreshing champion for the build panel.");
                }
                _ if matches!(action, SCAN | DETAILS | AUTO) => {
                    let auto = action == AUTO;
                    if !auto {
                        hide(overlay, &mut displayed);
                        auto_shown = false;
                    }
                    let Some(game) = foreground_game() else {
                        eprintln!("Scan skipped: focus the League game window first.");
                        continue;
                    };
                    let area = match game_area(game) {
                        Ok(area) => area,
                        Err(error) => {
                            eprintln!("Could not locate the League game area: {error}");
                            continue;
                        }
                    };
                    let width = area.right - area.left;
                    let height = area.bottom - area.top;
                    if !auto {
                        println!("Scanning augment cards in the {width}x{height} game window.");
                    }
                    let count = if auto {
                        offer_cards
                    } else {
                        scan::cards_open(&engine, &tiers, area).unwrap_or(3)
                    };
                    match scan::scan(&engine, &tiers, area, count) {
                        Ok((cards, samples)) if GetForegroundWindow() == game => {
                            let recognized = cards.iter().flatten().count();
                            let read = scan::describe(&samples);
                            if (!auto || (recognized > 0 && read != last_sample))
                                && last_saved.is_none_or(|at| at.elapsed() >= SAMPLE_GAP)
                            {
                                save_samples(&samples, &read);
                                last_saved = Some(Instant::now());
                                last_sample = read;
                            }
                            if auto {
                                if recognized == 0 {
                                    continue;
                                }
                                if !auto_shown {
                                    println!(
                                        "Augment offer detected: recognized {recognized}/{count} titles."
                                    );
                                }
                                auto_shown = true;
                            } else {
                                println!("Recognized {recognized}/{count} augment titles.");
                            }
                            let champion = champion.or_else(|| {
                                (recognized > 0).then(|| live::champion(&data)).flatten()
                            });
                            if GetForegroundWindow() != game {
                                continue;
                            }
                            let champion_picks = champion
                                .and_then(|name| tiers::ChampionPicks::load(&data.patch, name));
                            let centers = scan::card_centers(width, height, count);
                            let details = action == DETAILS;
                            HEADER.replace(if recognized == 0 {
                                Some("No augment cards found".encode_utf16().collect())
                            } else {
                                details.then(|| {
                                    let mut label = format!("Patch {}", data.patch);
                                    if let Some(date) = &data.stats_date {
                                        label.push_str("  ·  Stats ");
                                        label.push_str(date);
                                    }
                                    label.encode_utf16().collect()
                                })
                            });
                            BADGES.replace(
                                (0..count)
                                    .map(|i| Badge {
                                        center: centers[i],
                                        stats: cards[i],
                                        build_hint: cards[i].filter(|_| !details).and_then(
                                            |card| {
                                                champion_picks
                                                    .as_ref()
                                                    .and_then(|picks| {
                                                        picks.weapon_items(&data, card)
                                                    })
                                                    .map(|items| {
                                                        let names: [&str; 2] =
                                                            std::array::from_fn(|i| {
                                                                items
                                                                    .get(i)
                                                                    .map_or("", String::as_str)
                                                            });
                                                        BuildLine::new(items.join(" / "), &names)
                                                    })
                                                    .or_else(|| {
                                                        data.is_weapon_of_destiny(card)
                                                            .then(|| {
                                                                champion.and_then(|id| {
                                                                    weapon_line(&data, id)
                                                                })
                                                            })
                                                            .flatten()
                                                    })
                                            },
                                        ),
                                        champion_pick: champion_picks
                                            .as_ref()
                                            .zip(cards[i])
                                            .and_then(|(picks, card)| {
                                                picks.match_share(&data, card)
                                            })
                                            .map(|(share, count)| {
                                                format!(
                                                    "CN {share:.2}% match share  ·  {count} picks"
                                                )
                                                .encode_utf16()
                                                .collect()
                                            }),
                                        hint: cards[i]
                                            .and_then(|card| {
                                                if details {
                                                    card.rank_change.map(|change| {
                                                        format!("Global rank move {change:+}")
                                                    })
                                                } else {
                                                    champion
                                                        .and_then(|name| {
                                                            data.combo_hint(name, card)
                                                        })
                                                        .map(|partner| {
                                                            format!("Combo with {partner}")
                                                        })
                                                }
                                            })
                                            .map(|label| label.encode_utf16().collect()),
                                    })
                                    .collect(),
                            );
                            SetWindowPos(
                                overlay,
                                Some(HWND_TOPMOST),
                                area.left,
                                area.top + height * BADGE_CENTER_Y_PERCENT / 100
                                    - BADGE_HEIGHT / 2
                                    - HEADER_HEIGHT,
                                width,
                                HEADER_HEIGHT + HINT_TOP + HINT_HEIGHT,
                                SWP_NOACTIVATE | SWP_SHOWWINDOW,
                            )?;
                            report_visibility(overlay);
                            let _ = InvalidateRect(Some(overlay), None, false);
                            displayed = Some((game, Instant::now()));
                            SetTimer(Some(overlay), 1, 200, None);
                        }
                        Ok(_) => {}
                        Err(error) => eprintln!("Could not read card titles: {error}"),
                    }
                }
                WM_TIMER if message.hwnd == overlay => {
                    if displayed.is_some_and(|(game, shown)| {
                        GetForegroundWindow() != game || shown.elapsed() >= Duration::from_secs(6)
                    }) {
                        hide(overlay, &mut displayed);
                    }
                }
                _ => {
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

fn set_hotkeys(on: bool) {
    let keys: [(i32, HOT_KEY_MODIFIERS); 4] = [
        (DETAILS, MOD_SHIFT),
        (SHOW_BUILD, MOD_ALT),
        (TOGGLE_BUILDS, MOD_CONTROL),
        (QUIT, MOD_CONTROL | MOD_SHIFT),
    ];
    for (id, modifiers) in keys {
        unsafe {
            if on {
                if let Err(error) =
                    RegisterHotKey(None, id, MOD_NOREPEAT | modifiers, VK_F8.0 as u32)
                {
                    eprintln!("Shortcut {id} is taken by another app: {error}");
                }
            } else {
                let _ = UnregisterHotKey(None, id);
            }
        }
    }
}

fn key_down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

fn build_rows(data: &tiers::Dataset, id: &str) -> Option<[BuildLine; 5]> {
    let champion = data.champions.get(id)?;
    let build = builds::for_champion(id, &champion.role)?;
    Some([
        BuildLine::new(format!("{}  ·  {}", champion.name, build.name), &[]),
        BuildLine::new(
            format!("Core: {} → {}", build.core[0], build.core[1]),
            &build.core[..2],
        ),
        BuildLine::new(
            format!("Then consider: {}", build.core[2]),
            &build.core[2..],
        ),
        BuildLine::new(
            format!("Options: {} / {}", build.options[0], build.options[1]),
            &build.options,
        ),
        BuildLine::new(
            format!("Curated item options  ·  Patch {}", data.patch),
            &[],
        ),
    ])
}

/// Weapon of Destiny upgrades the first legendary item, so suggest the bundled build's first core
/// item when no per-champion pick data is installed.
fn weapon_line(data: &tiers::Dataset, id: &str) -> Option<BuildLine> {
    let champion = data.champions.get(id)?;
    let first = builds::for_champion(id, &champion.role)?.core[0];
    Some(BuildLine::new(format!("Weapon: {first}"), &[first]))
}

fn foreground_game() -> Option<HWND> {
    unsafe {
        let game = FindWindowW(w!("RiotWindowClass"), w!("League of Legends (TM) Client")).ok()?;
        (GetForegroundWindow() == game).then_some(game)
    }
}

/// Logs what OCR read and keeps the card crops under %LOCALAPPDATA%\MinimalMayhemOverlay\samples
/// so misreads from real games can be inspected later.
fn save_samples(samples: &[scan::Sample], read: &str) {
    let Some(dir) = tray::data_dir().map(|dir| dir.join("samples")) else {
        return;
    };
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis());
    println!("Sample {stamp}:\n{read}");
    if let Err(error) = scan::save_samples(&dir, &stamp.to_string(), samples) {
        eprintln!("Could not save scan samples: {error}");
    }
    // Keep only the newest files. Names start with a millisecond stamp, so name order is age order.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut files: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        files.sort();
        let excess = files.len().saturating_sub(MAX_SAMPLE_FILES);
        for old in &files[..excess] {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// Logs when Windows has left the overlay out of the topmost band, which hides it behind League.
unsafe fn report_visibility(overlay: HWND) {
    let topmost = unsafe { GetWindowLongW(overlay, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
    if !topmost {
        eprintln!("Overlay is not topmost; Windows may be drawing it behind League.");
    }
}

/// Pins the item-build panel to the game's top-right corner. Returns whether it is showing.
unsafe fn show_build(build_overlay: HWND, game: HWND, rows: [BuildLine; 5]) -> Result<bool> {
    let area = unsafe { game_area(game)? };
    let width = BUILD_WIDTH.min(area.right - area.left - 32);
    if width <= 0 || area.bottom - area.top < BUILD_TOP + BUILD_HEIGHT + 32 {
        return Ok(false);
    }
    BUILD_ROWS.replace(Some(rows));
    unsafe {
        SetWindowPos(
            build_overlay,
            Some(HWND_TOPMOST),
            area.right - width - 16,
            area.top + BUILD_TOP,
            width,
            BUILD_HEIGHT,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
        report_visibility(build_overlay);
        let _ = InvalidateRect(Some(build_overlay), None, false);
    }
    println!("Build panel shown.");
    Ok(true)
}

unsafe fn hide(overlay: HWND, displayed: &mut Option<(HWND, Instant)>) {
    if displayed.take().is_some() {
        unsafe {
            let _ = ShowWindow(overlay, SW_HIDE);
            let _ = KillTimer(Some(overlay), 1);
        }
    }
}

unsafe fn game_area(game: HWND) -> Result<RECT> {
    let mut area = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        GetClientRect(game, &mut area)?;
        ClientToScreen(game, &mut origin).ok()?;
    }
    area.left += origin.x;
    area.right += origin.x;
    area.top += origin.y;
    area.bottom += origin.y;
    Ok(area)
}

unsafe fn create_overlay() -> Result<HWND> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = w!("MayhemTiersOverlay");
        let descriptor = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        // Both overlay windows share one class.
        if RegisterClassW(&descriptor) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread());
        }
        let overlay = CreateWindowExW(
            // Start in the topmost band: Windows can ignore a later HWND_TOPMOST
            // request for a visible WS_EX_NOACTIVATE window, leaving it behind League.
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("Minimal Mayhem Overlay"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )?;
        SetLayeredWindowAttributes(overlay, COLOR_KEY, 0, LWA_COLORKEY)?;
        Ok(overlay)
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg != WM_PAINT {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        fill(dc, &paint.rcPaint, COLOR_KEY);
        SetBkMode(dc, TRANSPARENT);
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let previous = SelectObject(dc, font.into());
        if BUILD_HWND.get() == Some(hwnd) {
            let mut area = RECT::default();
            if GetClientRect(hwnd, &mut area).is_ok() {
                BUILD_ROWS.with_borrow_mut(|rows| {
                    if let Some(rows) = rows {
                        draw_build(dc, &area, rows);
                    }
                });
            }
        } else {
            BADGES.with_borrow_mut(|badges| {
                let (Some(first), Some(second), Some(last)) =
                    (badges.first(), badges.get(1), badges.last())
                else {
                    return;
                };
                let half_width = ((second.center - first.center - 8) / 2).clamp(1, 161);
                let middle = (first.center + last.center) / 2;
                HEADER.with_borrow_mut(|header| {
                    if let Some(label) = header {
                        draw_chip(dc, label, middle, half_width, 0);
                    }
                });
                for badge in badges {
                    let Badge {
                        center,
                        stats,
                        hint,
                        build_hint,
                        champion_pick,
                    } = badge;
                    let (center, stats) = (*center, *stats);
                    let (grade, mut label) = match stats {
                        Some(stats) => (
                            stats.tier,
                            badge_label(stats).encode_utf16().collect::<Vec<_>>(),
                        ),
                        None => ('?', Vec::new()),
                    };
                    let half_width = if stats.is_some() {
                        half_width
                    } else {
                        half_width.min(21)
                    };
                    let mut rect = RECT {
                        left: center - half_width,
                        right: center + half_width,
                        top: HEADER_HEIGHT,
                        bottom: HEADER_HEIGHT + BADGE_HEIGHT,
                    };
                    let accent = COLORREF(match grade {
                        'S' => 0x007fe3ff,
                        'A' => 0x00f1b8d9,
                        'B' => 0x00ffcea1,
                        'C' => 0x00d0d0a3,
                        _ => 0x00c0b7b0,
                    });
                    rounded_plate(dc, &rect, accent);
                    let mut tier_rect = rect;
                    if stats.is_some() && half_width >= 40 {
                        tier_rect.right = rect.left + 42;
                        rect.left = tier_rect.right;
                        rect.right -= 9;
                    } else {
                        label.clear();
                    }
                    SetTextColor(dc, accent);
                    DrawTextW(
                        dc,
                        &mut [grade as u16],
                        &mut tier_rect,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    if !label.is_empty() {
                        SetTextColor(dc, COLORREF(0x00f5f2ed));
                        DrawTextW(
                            dc,
                            &mut label,
                            &mut rect,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                    }
                    let build = build_hint.as_mut().filter(|_| SHOW_BUILDS.get());
                    if let Some(build) = build {
                        draw_item_chip(
                            dc,
                            &mut build.text,
                            center,
                            half_width,
                            HEADER_HEIGHT + HINT_TOP,
                            build.icons,
                        );
                    } else if let Some(hint) = hint {
                        draw_chip(dc, hint, center, half_width, HEADER_HEIGHT + HINT_TOP);
                    }
                    if let Some(pick) = champion_pick {
                        draw_chip(dc, pick, center, half_width, CHAMPION_TOP);
                    }
                }
            });
        }
        SelectObject(dc, previous);
        let _ = DeleteObject(font.into());
        let _ = EndPaint(hwnd, &paint);
        LRESULT(0)
    }
}

unsafe fn draw_build(dc: HDC, area: &RECT, rows: &mut [BuildLine; 5]) {
    unsafe {
        rounded_plate(dc, area, COLORREF(0x00645748));
        for (index, row) in rows.iter_mut().enumerate() {
            let top = 12 + index as i32 * 24;
            let mut rect = RECT {
                left: 16,
                right: area.right - 16,
                top,
                bottom: top + 24,
            };
            SetTextColor(
                dc,
                COLORREF(match index {
                    0 => 0x007fe3ff,
                    4 => 0x00b8aca3,
                    _ => 0x00f5f2ed,
                }),
            );
            draw_row_icons(dc, &mut rect, row.icons);
            DrawTextW(
                dc,
                &mut row.text,
                &mut rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
}

unsafe fn draw_chip(dc: HDC, label: &mut [u16], center: i32, half_width: i32, top: i32) {
    unsafe { draw_item_chip(dc, label, center, half_width, top, [None; 2]) }
}

unsafe fn draw_item_chip(
    dc: HDC,
    label: &mut [u16],
    center: i32,
    half_width: i32,
    top: i32,
    icons: [Option<icons::Icon>; 2],
) {
    unsafe {
        let mut rect = RECT {
            left: center - half_width,
            right: center + half_width,
            top,
            bottom: top + HINT_HEIGHT,
        };
        rounded_plate(dc, &rect, COLORREF(0x00645748));
        rect.left += 7;
        rect.right -= 7;
        draw_row_icons(dc, &mut rect, icons);
        SetTextColor(dc, COLORREF(0x00f5f2ed));
        DrawTextW(
            dc,
            label,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

fn draw_row_icons(dc: HDC, rect: &mut RECT, icons: [Option<icons::Icon>; 2]) {
    if rect.right - rect.left < 100 {
        return;
    }
    let y = rect.top + (rect.bottom - rect.top - icons::SIZE) / 2;
    for icon in icons.into_iter().flatten() {
        icons::draw(dc, rect.left, y, icon);
        rect.left += icons::SIZE + 4;
    }
}

fn badge_label(stats: tiers::CardStats) -> String {
    use std::fmt::Write;

    let mut label = format!(
        "{:.2}% pick  ·  #{}/{}",
        stats.pick_rate, stats.rarity_rank, stats.rarity_count
    );
    if stats.new_in_data {
        label.push_str("  ·  New in data");
    } else if let Some(change) = stats.pick_change {
        let _ = write!(label, "  ·  {change:+.2} pp");
    }
    label
}

unsafe fn rounded_plate(dc: HDC, rect: &RECT, accent: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, accent);
        let brush = CreateSolidBrush(COLORREF(0x00221b13));
        let old_pen = SelectObject(dc, pen.into());
        let old_brush = SelectObject(dc, brush.into());
        let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, 22, 22);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

unsafe fn fill(dc: HDC, rect: &RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, rect, brush);
        let _ = DeleteObject(brush.into());
    }
}
