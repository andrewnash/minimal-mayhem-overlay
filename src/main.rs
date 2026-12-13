// No console window: the app lives in the notification area and logs to a file.
#![windows_subsystem = "windows"]

mod anvils;
mod augment_icons;
mod builds;
mod champ_select;
mod diag;
mod dxgi;
mod icons;
mod live;
mod scan;
mod skills;
mod tiers;
mod tray;
mod updater;

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Globalization::Language,
    Media::Ocr::OcrEngine,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{
            LibraryLoader::GetModuleHandleW,
            Threading::GetCurrentThreadId,
            WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
                RegisterHotKey, UnregisterHotKey, VIRTUAL_KEY, VK_D, VK_F8, VK_M, VK_TAB,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Result, w},
};

const SCAN: i32 = 1;
const QUIT: i32 = 2;
const DETAILS: i32 = 3;
const TOGGLE_BUILDS: i32 = 4;
const TOGGLE_COMPACT: i32 = 5;
const CYCLE_LANE: i32 = 6;
const SCAN_ALT: i32 = 7;
const SAVE_DIAG_HOTKEY: i32 = 8;
/// Minimum time between automatic diagnostic bundles.
const AUTO_DIAG_GAP: Duration = Duration::from_secs(60);
/// Posted to the UI thread by the foreground-window hook.
const WM_FOCUS_CHANGED: u32 = WM_APP + 4;
/// Posted to the UI thread whenever the worker queues an event.
const WM_WORKER_EVENT: u32 = WM_APP + 5;
/// How often the scanner checks for an augment or anvil offer while idle vs. while open.
/// The 2-stage DXGI probe ribbon (~100 KB) makes 25 ms idle polling nearly free.
const OFFER_IDLE_TICK: Duration = Duration::from_millis(25);
const OFFER_ACTIVE_TICK: Duration = Duration::from_millis(33);
/// How often the dedicated live-client thread rereads your items and enemy team: fast while
/// shopping (dead or opening 45s) or searching for your champion, relaxed during combat.
const LIVE_POLL: Duration = Duration::from_secs(3);
const LIVE_SHOP_POLL: Duration = Duration::from_millis(500);
/// How often the live thread checks LCU Champ Select while the League Client window is focused.
const CHAMP_SELECT_ACTIVE_POLL: Duration = Duration::from_millis(500);
const CHAMP_SELECT_IDLE_POLL: Duration = Duration::from_millis(1500);
/// How long the "No augment cards found" notice stays up.
const EMPTY_NOTICE_MS: u32 = 4000;
/// Low-cost 1s focus watchdog active while unfocused, plus a brief 10s post-focus Z-order guard
/// so League's loading-screen -> DirectX transition can never bury the overlay behind the game.
const FOCUS_WATCH_TIMER: usize = 2;
const FOCUS_WATCH_MS: u32 = 1000;
const ZORDER_GUARD_TICKS: u8 = 10;
/// Minimum time between saved scan samples, and the most sample files kept on disk.
const SAMPLE_GAP: Duration = Duration::from_secs(2);
const MAX_SAMPLE_FILES: usize = 600;
/// Below League's top-right score and timer readout.
const BUILD_TOP: i32 = 80;
const BUILD_WIDTH: i32 = 640;
const BUILD_COMPACT_WIDTH: i32 = 460;
const BUILD_MAX_ROWS: i32 = 11;
const BUILD_ROW: i32 = 24;
const BUILD_PAD: i32 = 12;
/// Docked in the League Client's upper-right column (below the window chrome, clear of the bench).
const CHAMP_SELECT_TOP: i32 = 86;
const CHAMP_SELECT_WIDTH: i32 = 310;
const CHAMP_SELECT_MAX_ROWS: i32 = 12;
const BADGE_HEIGHT: i32 = 34;
const HINT_HEIGHT: i32 = 24;
const HINT_TOP: i32 = BADGE_HEIGHT + 3;
const CHAMPION_TOP: i32 = HINT_HEIGHT + 3;
const HEADER_HEIGHT: i32 = CHAMPION_TOP + HINT_HEIGHT + 3;
/// Inside each card's empty lower area, clear of the text and the reroll tabs below the cards.
const BADGE_CENTER_Y_PERCENT: i32 = 60;
const COLOR_KEY: COLORREF = COLORREF(0x00ff00ff);
const PLATE_BORDER: COLORREF = COLORREF(0x00645748);
const TEXT_COLOR: COLORREF = COLORREF(0x00f5f2ed);
const BEST_BORDER: COLORREF = COLORREF(0x004fd7ff);
const REROLL_BORDER: COLORREF = COLORREF(0x004a5cff);
const REROLL_TEXT: COLORREF = COLORREF(0x00a0b4ff);

const OCR_HELP: &str = "Windows English OCR could not start. Add English (United States) in Settings > Time & language > Language & region.";

thread_local! {
    static BADGES: RefCell<Vec<Badge>> = const { RefCell::new(Vec::new()) };
    static HEADER: RefCell<Option<Header>> = const { RefCell::new(None) };
    static SHOW_BUILDS: Cell<bool> = const { Cell::new(true) };
    static BUILD_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static BUILD_ROWS: RefCell<Vec<BuildLine>> = const { RefCell::new(Vec::new()) };
    static BUILD_COMPACT: Cell<bool> = const { Cell::new(false) };
    static CHAMP_SELECT_HWND: Cell<Option<HWND>> = const { Cell::new(None) };
    static CHAMP_SELECT_ROWS: RefCell<Vec<champ_select::ChampSelectRow>> =
        const { RefCell::new(Vec::new()) };
}

struct Header {
    text: Vec<u16>,
    border: COLORREF,
    border_width: i32,
    color: COLORREF,
}

impl Header {
    fn plain(text: String) -> Self {
        Self {
            text: text.encode_utf16().collect(),
            border: PLATE_BORDER,
            border_width: 1,
            color: TEXT_COLOR,
        }
    }

    fn reroll() -> Self {
        Self {
            text: "REROLL  ·  all cards negative WR".encode_utf16().collect(),
            border: REROLL_BORDER,
            border_width: 2,
            color: REROLL_TEXT,
        }
    }
}

struct Badge {
    center: i32,
    /// `None` when the card title could not be matched.
    grade: Option<char>,
    label: Vec<u16>,
    hint: Option<Vec<u16>>,
    build_hint: Option<BuildLine>,
    champion_pick: Option<Vec<u16>>,
    is_best: bool,
}

struct BuildLine {
    text: Vec<u16>,
    /// Up to three item icons, each flagged when you already hold the item.
    icons: Vec<(icons::Icon, bool)>,
}

impl BuildLine {
    fn new(label: String, items: &[&str]) -> Self {
        let items: Vec<_> = items.iter().map(|&name| (name, false)).collect();
        Self::marked(label, &items)
    }

    fn marked(label: String, items: &[(&str, bool)]) -> Self {
        Self {
            text: label.encode_utf16().collect(),
            icons: items
                .iter()
                .filter_map(|&(name, held)| Some((icons::find(name)?, held)))
                .take(3)
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Worker thread
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManualScan {
    Normal,
    Details,
}

/// Sent from the worker (and the refresh thread) to the UI thread.
enum WorkerEvent {
    Offer {
        /// Dataset generation the cards were recognized against.
        generation: u64,
        count: usize,
        cards: Vec<Option<scan::CardChoice>>,
        manual: bool,
        details: bool,
        any_miss: bool,
    },
    OfferClosed {
        /// Screen cursor position when the offer closed, to infer which card was clicked.
        cursor: Option<(i32, i32)>,
    },
    GateNoMatch {
        strip_pixels: Vec<u8>,
        strip_rect: RECT,
    },
    LiveUpdated {
        champion: String,
        loadout: builds::Loadout,
    },
    ChampSelectUpdated(Option<champ_select::ChampSelectState>),
    DataReloaded(
        std::result::Result<
            (
                updater::RefreshReport,
                Arc<tiers::Dataset>,
                Arc<builds::Builds>,
            ),
            String,
        >,
    ),
}

/// What the UI thread tells the worker. While `focused_game` is `None` the worker sleeps on the
/// condition variable and uses no CPU.
struct WorkerControl {
    focused_game: Option<usize>,
    focused_client: Option<usize>,
    stop: bool,
    manual: Option<ManualScan>,
    force_live_poll: bool,
    reset_scanner: bool,
    generation: u64,
    data: Arc<tiers::Dataset>,
    tiers: Arc<tiers::Tiers>,
}

struct Shared {
    control: Mutex<WorkerControl>,
    wake: Condvar,
    events: Mutex<VecDeque<WorkerEvent>>,
    ui_thread: u32,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, WorkerControl> {
        lock(&self.control)
    }

    /// Changes the worker's instructions and wakes it.
    fn update(&self, change: impl FnOnce(&mut WorkerControl)) {
        change(&mut self.control());
        self.wake.notify_all();
    }

    /// Queues an event and wakes the UI thread's message loop.
    fn post(&self, event: WorkerEvent) {
        lock(&self.events).push_back(event);
        let _ =
            unsafe { PostThreadMessageW(self.ui_thread, WM_WORKER_EVENT, WPARAM(0), LPARAM(0)) };
    }

    fn take_events(&self) -> VecDeque<WorkerEvent> {
        std::mem::take(&mut *lock(&self.events))
    }
}

struct Job {
    game: usize,
    manual: Option<ManualScan>,
    reset_scanner: bool,
    generation: u64,
    tiers: Arc<tiers::Tiers>,
}

/// Starts the scanner worker (2-stage DXGI capture + pure-Rust icons + lazy 1-engine OCR) and
/// the dedicated live-client poller thread. Verifies English OCR availability without eagerly
/// loading the ~20 MB WinRT language model at startup.
fn spawn_worker(shared: &Arc<Shared>) -> std::result::Result<String, String> {
    let (ready, started) = mpsc::sync_channel(1);
    let scan_shared = Arc::clone(shared);
    std::thread::Builder::new()
        .name("overlay-worker".into())
        .spawn(move || {
            let setup = (|| -> Result<(scan::Scanner, String)> {
                unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
                let english = Language::CreateLanguage(&HSTRING::from("en-US"))?;
                if !OcrEngine::IsLanguageSupported(&english)? {
                    return Err(windows::core::Error::new(
                        E_FAIL,
                        "en-US OCR language pack is not installed",
                    ));
                }
                let language = english.LanguageTag()?.to_string();
                Ok((scan::Scanner::new_lazy(), language))
            })();
            match setup {
                Ok((scanner, language)) => {
                    let _ = ready.send(Ok(language));
                    worker_main(&scan_shared, scanner);
                }
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                }
            }
        })
        .map_err(|error| error.to_string())?;
    let language = started
        .recv()
        .map_err(|_| "the worker thread stopped while starting".to_string())??;

    // Dedicated Live Client poller: never blocks screen capture/OCR, polls every 500 ms while
    // shopping and 3 s in combat, and sleeps at 0% CPU when League is unfocused.
    let live_shared = Arc::clone(shared);
    std::thread::Builder::new()
        .name("overlay-live".into())
        .spawn(move || live_worker_main(&live_shared))
        .map_err(|error| error.to_string())?;
    Ok(language)
}

enum LiveTarget {
    Game {
        hwnd: usize,
        force: bool,
        data: Arc<tiers::Dataset>,
    },
    Client {
        hwnd: usize,
        data: Arc<tiers::Dataset>,
    },
}

fn live_worker_main(shared: &Shared) {
    let mut live = live::LiveClient::new();
    let mut lcu = champ_select::LcuClient::new();
    let mut game_session: Option<usize> = None;
    let mut client_session: Option<usize> = None;
    let mut champion_known = false;
    let mut last_poll: Option<Instant> = None;
    loop {
        let target = {
            let mut control = shared.control();
            loop {
                if control.stop {
                    return;
                }
                if let Some(game) = control.focused_game {
                    if client_session.take().is_some() {
                        lcu.reset();
                        last_poll = None;
                    }
                    if game_session != Some(game) || control.force_live_poll {
                        let force = std::mem::take(&mut control.force_live_poll);
                        break LiveTarget::Game {
                            hwnd: game,
                            force,
                            data: Arc::clone(&control.data),
                        };
                    }
                    let wait = if !champion_known || live.in_shop_window() {
                        LIVE_SHOP_POLL
                    } else {
                        LIVE_POLL
                    };
                    let remaining = last_poll
                        .map(|at| wait.saturating_sub(at.elapsed()))
                        .unwrap_or(Duration::ZERO);
                    if remaining.is_zero() {
                        break LiveTarget::Game {
                            hwnd: game,
                            force: false,
                            data: Arc::clone(&control.data),
                        };
                    }
                    let (guard, timeout) = shared
                        .wake
                        .wait_timeout(control, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    control = guard;
                    if timeout.timed_out()
                        && let Some(game) = control.focused_game
                    {
                        let force = std::mem::take(&mut control.force_live_poll);
                        break LiveTarget::Game {
                            hwnd: game,
                            force,
                            data: Arc::clone(&control.data),
                        };
                    }
                } else if let Some(client) = control.focused_client {
                    if game_session.take().is_some() {
                        live.reset();
                        champion_known = false;
                        last_poll = None;
                    }
                    if client_session != Some(client) {
                        break LiveTarget::Client {
                            hwnd: client,
                            data: Arc::clone(&control.data),
                        };
                    }
                    let wait = if lcu.in_champ_select() {
                        CHAMP_SELECT_ACTIVE_POLL
                    } else {
                        CHAMP_SELECT_IDLE_POLL
                    };
                    let remaining = last_poll
                        .map(|at| wait.saturating_sub(at.elapsed()))
                        .unwrap_or(Duration::ZERO);
                    if remaining.is_zero() {
                        break LiveTarget::Client {
                            hwnd: client,
                            data: Arc::clone(&control.data),
                        };
                    }
                    let (guard, timeout) = shared
                        .wake
                        .wait_timeout(control, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    control = guard;
                    if timeout.timed_out()
                        && control.focused_game.is_none()
                        && let Some(client) = control.focused_client
                    {
                        break LiveTarget::Client {
                            hwnd: client,
                            data: Arc::clone(&control.data),
                        };
                    }
                } else {
                    if game_session.take().is_some() {
                        live.reset();
                        champion_known = false;
                        last_poll = None;
                    }
                    if client_session.take().is_some() {
                        lcu.reset();
                        last_poll = None;
                    }
                    control = shared
                        .wake
                        .wait(control)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            }
        };

        match target {
            LiveTarget::Game { hwnd, force, data } => {
                if game_session != Some(hwnd) {
                    game_session = Some(hwnd);
                    live.reset();
                    champion_known = false;
                }
                if force {
                    live.reset();
                }
                last_poll = Some(Instant::now());
                match live.poll(&data) {
                    live::PollSnapshot::Updated(champion, loadout) => {
                        champion_known = true;
                        shared.post(WorkerEvent::LiveUpdated {
                            champion: champion.to_string(),
                            loadout,
                        });
                    }
                    live::PollSnapshot::Unchanged => {}
                    live::PollSnapshot::NoGame => champion_known = false,
                }
            }
            LiveTarget::Client { hwnd, data } => {
                if client_session != Some(hwnd) {
                    client_session = Some(hwnd);
                    lcu.reset();
                }
                last_poll = Some(Instant::now());
                match lcu.poll(HWND(hwnd as *mut c_void), &data) {
                    champ_select::ChampSelectPoll::Updated(state) => {
                        shared.post(WorkerEvent::ChampSelectUpdated(Some(state)));
                    }
                    champ_select::ChampSelectPoll::NotInChampSelect => {
                        shared.post(WorkerEvent::ChampSelectUpdated(None));
                    }
                    champ_select::ChampSelectPoll::Unchanged => {}
                }
            }
        }
    }
}

fn worker_main(shared: &Shared, mut scanner: scan::Scanner) {
    let mut session: Option<usize> = None;
    let mut last_saved: Option<Instant> = None;
    let mut last_error = String::new();
    loop {
        let job = {
            let mut control = shared.control();
            let game = loop {
                if control.stop {
                    return;
                }
                let Some(game) = control.focused_game else {
                    // League is not focused: release DXGI/GDI/OCR resources and sleep at 0% CPU.
                    if session.take().is_some() {
                        scanner.release_idle_resources();
                    }
                    control = shared
                        .wake
                        .wait(control)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                };
                if session != Some(game) || control.manual.is_some() || control.reset_scanner {
                    break game;
                }
                let tick = if scanner.is_offer_open() {
                    OFFER_ACTIVE_TICK
                } else {
                    OFFER_IDLE_TICK
                };
                let (guard, timeout) = shared
                    .wake
                    .wait_timeout(control, tick)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                control = guard;
                if timeout.timed_out() {
                    break game;
                }
            };
            Job {
                game,
                manual: control.manual.take(),
                reset_scanner: std::mem::take(&mut control.reset_scanner),
                generation: control.generation,
                tiers: Arc::clone(&control.tiers),
            }
        };

        if session != Some(job.game) {
            // A fresh focus: start from scratch so stale hashes never hide an open offer.
            session = Some(job.game);
            scanner.reset();
        }
        if job.reset_scanner {
            scanner.reset();
        }

        let game = HWND(job.game as *mut c_void);
        match unsafe { game_area(game) } {
            Ok(area) => {
                if let Some(kind) = job.manual {
                    match scanner.force_scan(&job.tiers, area) {
                        Ok((count, cards, samples)) => {
                            let recognized = cards.iter().flatten().count();
                            // Post to the UI thread immediately before writing debug samples to disk.
                            shared.post(WorkerEvent::Offer {
                                generation: job.generation,
                                count,
                                cards,
                                manual: true,
                                details: kind == ManualScan::Details,
                                any_miss: false,
                            });
                            println!("Recognized {recognized}/{count} augment titles.");
                            save_samples_async(samples);
                            last_saved = Some(Instant::now());
                        }
                        Err(error) => log_once(
                            &mut last_error,
                            format!("Could not read card titles: {error}"),
                        ),
                    }
                } else if unsafe { GetAsyncKeyState(VK_TAB.0 as i32) } < 0 {
                    // Skip scanning while the player holds Tab (Scoreboard) to save CPU and avoid
                    // pointless scoreboard OCR passes.
                } else {
                    match scanner.poll_offer(&job.tiers, area) {
                        Ok(scan::OfferEvent::Unchanged) => {}
                        Ok(scan::OfferEvent::Closed) => {
                            let mut pt = POINT::default();
                            let cursor =
                                unsafe { GetCursorPos(&mut pt) }.ok().map(|()| (pt.x, pt.y));
                            shared.post(WorkerEvent::OfferClosed { cursor });
                        }
                        Ok(scan::OfferEvent::GateNoMatch {
                            strip_pixels,
                            strip_rect,
                        }) => {
                            shared.post(WorkerEvent::GateNoMatch {
                                strip_pixels,
                                strip_rect,
                            });
                        }
                        Ok(scan::OfferEvent::Updated {
                            count,
                            cards,
                            samples,
                            any_miss,
                        }) => {
                            shared.post(WorkerEvent::Offer {
                                generation: job.generation,
                                count,
                                cards,
                                manual: false,
                                details: false,
                                any_miss,
                            });
                            // Clean offers cost no disk I/O; only misreads are saved off-thread.
                            if any_miss && last_saved.is_none_or(|at| at.elapsed() >= SAMPLE_GAP) {
                                save_samples_async(samples);
                                last_saved = Some(Instant::now());
                            }
                        }
                        Err(error) => log_once(
                            &mut last_error,
                            format!("Could not read card titles: {error}"),
                        ),
                    }
                }
            }
            Err(error) => log_once(
                &mut last_error,
                format!("Could not locate the League game area: {error}"),
            ),
        }
    }
}

/// Logs `message` unless it repeats the previous one, so a persistent failure does not flood the log.
fn log_once(last: &mut String, message: String) {
    if *last != message {
        eprintln!("{message}");
        *last = message;
    }
}

// ---------------------------------------------------------------------------------------------
// UI thread
// ---------------------------------------------------------------------------------------------

fn main() {
    let check_ocr = std::env::args().nth(1).as_deref() == Some("--check-ocr");
    if check_ocr {
        tray::use_parent_console();
    } else {
        if tray::already_running() {
            return;
        }
        tray::redirect_logs();
        tray::install_panic_hook();
    }
    if let Err(error) = run(check_ocr) {
        eprintln!("Minimal Mayhem Overlay stopped: {error}");
        if !check_ocr {
            tray::alert(&format!("Minimal Mayhem Overlay stopped: {error}"));
        }
    }
}

/// Removes the foreground hook when `run` returns.
struct HookGuard(HWINEVENTHOOK);

impl Drop for HookGuard {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

fn run(check_ocr: bool) -> Result<()> {
    if check_ocr {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        let engines = scan::english_ocr_pool(1).inspect_err(|_| eprintln!("{OCR_HELP}"))?;
        println!(
            "Windows OCR ready ({})",
            engines[0].RecognizerLanguage()?.LanguageTag()?
        );
        return Ok(());
    }
    let override_dir = updater::data_dir();
    let data = Arc::new(tiers::Dataset::load_with_override(override_dir.as_deref()));
    let tiers = Arc::new(data.tiers());
    let builds = Arc::new(builds::Builds::load_with_override(override_dir.as_deref()));
    let champion_override = std::env::args()
        .skip_while(|arg| arg != "--champion")
        .nth(1)
        .map(|name| name.to_ascii_lowercase());
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let shared = Arc::new(Shared {
            control: Mutex::new(WorkerControl {
                focused_game: None,
                focused_client: None,
                stop: false,
                manual: None,
                force_live_poll: false,
                reset_scanner: false,
                generation: 0,
                data: Arc::clone(&data),
                tiers: Arc::clone(&tiers),
            }),
            wake: Condvar::new(),
            events: Mutex::new(VecDeque::new()),
            ui_thread: GetCurrentThreadId(),
        });
        if let Err(error) = spawn_worker(&shared) {
            eprintln!("{OCR_HELP} ({error})");
            tray::alert(OCR_HELP);
            return Ok(());
        }
        let overlay = create_overlay()?;
        let build_overlay = create_overlay()?;
        let champ_select_overlay = create_overlay()?;
        BUILD_HWND.set(Some(build_overlay));
        CHAMP_SELECT_HWND.set(Some(champ_select_overlay));
        // Kept alive until `run` returns; dropping it removes the tray icon.
        let tray = tray::Tray::new(&format!("Minimal Mayhem Overlay  ·  patch {}", data.patch))
            .inspect_err(|error| eprintln!("No tray icon: {error}"))
            .ok();
        if let Some(tray) = &tray
            && !std::env::args().any(|arg| arg == tray::STARTUP_FLAG)
            && foreground_game().is_none()
        {
            tray.notify(
                "Running in the background",
                "Badges appear on their own when an ARAM Mayhem augment offer opens. Right-click the tray icon to refresh patch data, quit or start with Windows.",
            );
        }
        println!(
            "Minimal Mayhem Overlay | patch {} | augment offers detected automatically | F8 or Ctrl+Shift+M rescan | Shift+F8 details | Alt+F8 compact/expanded build | Ctrl+Alt+F8 build lane | Ctrl+F8 toggle builds | Ctrl+Shift+D save diag | Ctrl+Shift+F8 quit",
            data.patch
        );

        let hook_fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_hook),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        if hook_fg.0.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let _hook_fg = HookGuard(hook_fg);
        // Also watch League window show/rename transitions so launching straight from Champ
        // Select into the game never requires Alt-Tabbing out and back in.
        let hook_show = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(league_window_hook),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let _hook_show = (!hook_show.0.is_null()).then_some(HookGuard(hook_show));
        let hook_name = SetWinEventHook(
            EVENT_OBJECT_NAMECHANGE,
            EVENT_OBJECT_NAMECHANGE,
            None,
            Some(league_window_hook),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let _hook_name = (!hook_name.0.is_null()).then_some(HookGuard(hook_name));

        let mut app = App {
            shared,
            overlay,
            build_overlay,
            champ_select_overlay,
            tray,
            refreshing: Arc::new(AtomicBool::new(false)),
            data,
            tiers,
            builds,
            champion: champion_override.clone(),
            champion_override,
            game: None,
            client: None,
            last_game: None,
            loadout: builds::Loadout::default(),
            lane: builds::LaneOverride::Auto,
            picked_augments: Vec::new(),
            last_auto_diag: None,
            compact_override: None,
            build_shown: false,
            build_rect: None,
            offer_rect: None,
            rendered: None,
            last_offer: None,
            offer_shown: false,
            champ_select_state: None,
            champ_select_shown: false,
            champ_select_rect: None,
            cached_picks: None,
            zorder_guard: 0,
            hotkeys_on: false,
            generation: 0,
        };
        // League may already be focused at launch; arm the 1s watchdog when unfocused.
        app.sync_focus();
        if app.game.is_none() {
            SetTimer(Some(build_overlay), FOCUS_WATCH_TIMER, FOCUS_WATCH_MS, None);
        }

        let mut message = MSG::default();
        loop {
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread()),
                0 => {
                    app.shared.update(|control| control.stop = true);
                    return Ok(());
                }
                _ => {}
            }
            match message.message {
                WM_HOTKEY => {
                    if app.hotkey(message.wParam.0 as i32) {
                        app.shared.update(|control| control.stop = true);
                        return Ok(());
                    }
                }
                WM_FOCUS_CHANGED => app.sync_focus(),
                WM_WORKER_EVENT => app.drain_events(),
                tray::REFRESH_DATA => app.refresh_data(),
                tray::SAVE_DIAG => app.save_diag("manual", None, None),
                WM_TIMER if message.hwnd == overlay => app.notice_expired(),
                WM_TIMER if message.hwnd == build_overlay => app.watch_tick(),
                _ => {
                    DispatchMessageW(&message);
                    // A modal tray menu swallows thread messages, so catch up on anything missed.
                    app.sync_focus();
                    app.drain_events();
                }
            }
        }
    }
}

/// Runs on the UI thread whenever the foreground window changes. Nothing polls for focus.
unsafe extern "system" fn foreground_hook(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _window: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let _ =
        unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_FOCUS_CHANGED, WPARAM(0), LPARAM(0)) };
}

/// Catches League's `RiotWindowClass` appearing or finishing launch initialization without
/// waking the UI thread for any other window on the system.
unsafe extern "system" fn league_window_hook(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if object == OBJID_WINDOW.0
        && child == CHILDID_SELF as i32
        && (is_league_window(window) || is_client_window(window))
    {
        let _ = unsafe {
            PostThreadMessageW(GetCurrentThreadId(), WM_FOCUS_CHANGED, WPARAM(0), LPARAM(0))
        };
    }
}

/// What the build panel was last drawn from.
struct RenderedBuild {
    lane: builds::LaneOverride,
    compact: bool,
}

/// The augment or Stat Anvil offer on screen, kept so it can be redrawn when live state updates.
#[derive(Clone)]
struct OfferState {
    count: usize,
    cards: Vec<Option<scan::CardChoice>>,
    details: bool,
}

struct App {
    shared: Arc<Shared>,
    overlay: HWND,
    build_overlay: HWND,
    champ_select_overlay: HWND,
    tray: Option<tray::Tray>,
    refreshing: Arc<AtomicBool>,
    data: Arc<tiers::Dataset>,
    tiers: Arc<tiers::Tiers>,
    builds: Arc<builds::Builds>,
    champion_override: Option<String>,
    champion: Option<String>,
    /// The League game window (`RiotWindowClass`) that currently has focus.
    game: Option<HWND>,
    /// The League Client window (`RCLIENT`) that currently has focus (when not in game).
    client: Option<HWND>,
    /// The most recent League window, to notice a new game.
    last_game: Option<HWND>,
    loadout: builds::Loadout,
    lane: builds::LaneOverride,
    /// Build-warping augment IDs inferred from clicks or live stats during the current game.
    picked_augments: Vec<String>,
    last_auto_diag: Option<Instant>,
    /// `Some(true)` forces the one-line panel, `Some(false)` the full one; `None` picks by game state.
    compact_override: Option<bool>,
    build_shown: bool,
    build_rect: Option<RECT>,
    offer_rect: Option<RECT>,
    rendered: Option<RenderedBuild>,
    last_offer: Option<OfferState>,
    offer_shown: bool,
    champ_select_state: Option<champ_select::ChampSelectState>,
    champ_select_shown: bool,
    champ_select_rect: Option<RECT>,
    /// Cached optional `champion-picks.json` for `(patch, champion)` so `render_offer` never hits disk.
    cached_picks: Option<(String, String, Option<tiers::ChampionPicks>)>,
    /// Remaining 1s ticks after gaining focus to verify League hasn't jumped above the overlay.
    zorder_guard: u8,
    hotkeys_on: bool,
    generation: u64,
}

impl App {
    fn notify(&self, title: &str, text: &str) {
        if let Some(tray) = &self.tray {
            tray.notify(title, text);
        }
    }

    /// Reacts to League (game or client) gaining or losing focus.
    fn sync_focus(&mut self) {
        let game = foreground_game();
        if game != self.game {
            match game {
                Some(game) => {
                    self.lose_client_focus();
                    self.gain_focus(game);
                }
                None => self.lose_focus(),
            }
        }
        let client = if self.game.is_none() {
            foreground_client()
        } else {
            None
        };
        if client != self.client {
            match client {
                Some(client) => self.gain_client_focus(client),
                None => self.lose_client_focus(),
            }
        }
    }

    fn gain_client_focus(&mut self, client: HWND) {
        self.client = Some(client);
        self.shared
            .update(|control| control.focused_client = Some(client.0 as usize));
        unsafe {
            SetTimer(
                Some(self.build_overlay),
                FOCUS_WATCH_TIMER,
                FOCUS_WATCH_MS,
                None,
            );
        }
    }

    fn lose_client_focus(&mut self) {
        if self.client.is_none() && !self.champ_select_shown {
            return;
        }
        self.client = None;
        self.champ_select_state = None;
        self.hide_champ_select();
        self.shared.update(|control| control.focused_client = None);
    }

    /// Runs on the 1s watchdog timer: catches League launching when unfocused, keeps the Champ
    /// Select panel docked if the League Client moves, and during the first 10s after game focus
    /// ensures League's DirectX transition never buries the overlay.
    fn watch_tick(&mut self) {
        self.sync_focus();
        if let Some(client) = self.client {
            if self.champ_select_shown
                && (unsafe { is_below(self.champ_select_overlay, client) }
                    || self.champ_select_moved(client))
            {
                self.redraw_champ_select();
            }
            return;
        }
        let Some(game) = self.game else {
            return;
        };
        if self.build_shown && unsafe { is_below(self.build_overlay, game) } {
            self.redraw_build();
        }
        if self.offer_shown && unsafe { is_below(self.overlay, game) } {
            self.render_offer();
        }
        if self.zorder_guard > 0 {
            self.zorder_guard -= 1;
        }
        if self.zorder_guard == 0 {
            let _ = unsafe { KillTimer(Some(self.build_overlay), FOCUS_WATCH_TIMER) };
        }
    }

    fn champ_select_moved(&self, client: HWND) -> bool {
        let Ok(area) = (unsafe { game_area(client) }) else {
            return false;
        };
        let target = champ_select_target_rect(area);
        self.champ_select_rect != target
    }

    fn gain_focus(&mut self, game: HWND) {
        self.game = Some(game);
        self.zorder_guard = ZORDER_GUARD_TICKS;
        unsafe {
            SetTimer(
                Some(self.build_overlay),
                FOCUS_WATCH_TIMER,
                FOCUS_WATCH_MS,
                None,
            );
        }
        if self.last_game != Some(game) {
            // A new game window: forget the previous game's champion, items and lane choice.
            self.last_game = Some(game);
            self.champion = self.champion_override.clone();
            self.loadout = builds::Loadout::default();
            self.lane = builds::LaneOverride::Auto;
            self.picked_augments.clear();
            self.compact_override = None;
            self.rendered = None;
            self.last_offer = None;
        }
        self.set_hotkeys(true);
        self.shared.update(|control| {
            control.focused_game = Some(game.0 as usize);
            control.force_live_poll = true;
        });
        self.redraw_build();
    }

    fn lose_focus(&mut self) {
        self.game = None;
        self.set_hotkeys(false);
        self.clear_offer(true);
        self.hide_build(true);
        self.last_offer = None;
        self.rendered = None;
        self.shared.update(|control| control.focused_game = None);
        unsafe {
            SetTimer(
                Some(self.build_overlay),
                FOCUS_WATCH_TIMER,
                FOCUS_WATCH_MS,
                None,
            );
        }
    }

    fn set_hotkeys(&mut self, on: bool) {
        if self.hotkeys_on == on {
            return;
        }
        self.hotkeys_on = on;
        let keys: [(i32, HOT_KEY_MODIFIERS, VIRTUAL_KEY); 8] = [
            (SCAN, HOT_KEY_MODIFIERS(0), VK_F8),
            (
                SCAN_ALT,
                HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0),
                VK_M,
            ),
            (DETAILS, MOD_SHIFT, VK_F8),
            (TOGGLE_COMPACT, MOD_ALT, VK_F8),
            (
                CYCLE_LANE,
                HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
                VK_F8,
            ),
            (TOGGLE_BUILDS, MOD_CONTROL, VK_F8),
            (
                SAVE_DIAG_HOTKEY,
                HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0),
                VK_D,
            ),
            (QUIT, HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0), VK_F8),
        ];
        for (id, modifiers, key) in keys {
            unsafe {
                if on {
                    if let Err(error) =
                        RegisterHotKey(None, id, MOD_NOREPEAT | modifiers, u32::from(key.0))
                    {
                        eprintln!("Shortcut {id} is taken by another app: {error}");
                    }
                } else {
                    let _ = UnregisterHotKey(None, id);
                }
            }
        }
    }

    /// Handles a registered shortcut. Returns true to quit.
    fn hotkey(&mut self, id: i32) -> bool {
        match id {
            QUIT => return true,
            SCAN | SCAN_ALT | DETAILS => {
                self.hide_offer();
                self.last_offer = None;
                let kind = if id == DETAILS {
                    ManualScan::Details
                } else {
                    ManualScan::Normal
                };
                println!("Scanning augment cards.");
                self.shared.update(|control| control.manual = Some(kind));
            }
            TOGGLE_BUILDS => {
                let show = !SHOW_BUILDS.get();
                SHOW_BUILDS.set(show);
                if show {
                    self.redraw_build();
                } else {
                    self.hide_build(false);
                }
                let _ = unsafe { InvalidateRect(Some(self.overlay), None, false) };
                println!("Build options {}", if show { "on" } else { "off" });
            }
            TOGGLE_COMPACT => {
                self.compact_override = Some(!self.compact());
                println!(
                    "Build panel {}",
                    if self.compact() {
                        "compact"
                    } else {
                        "expanded"
                    }
                );
                self.shared.update(|control| control.force_live_poll = true);
                self.redraw_build();
            }
            CYCLE_LANE => {
                self.lane = self.lane.next();
                println!("Build lane: {}", self.lane.label());
                self.redraw_build();
                if self.last_offer.is_some() {
                    self.render_offer();
                }
            }
            SAVE_DIAG_HOTKEY => {
                self.save_diag("manual", None, None);
            }
            _ => {}
        }
        false
    }

    /// The panel is the one-line pill during combat and the full panel while you can shop.
    fn compact(&self) -> bool {
        self.compact_override
            .unwrap_or_else(|| !self.loadout.in_shop_window() && !self.loadout.items.is_empty())
    }

    fn drain_events(&mut self) {
        loop {
            let events = self.shared.take_events();
            if events.is_empty() {
                return;
            }
            for event in events {
                self.handle_event(event);
            }
        }
    }

    fn handle_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Offer {
                generation,
                count,
                cards,
                manual,
                details,
                any_miss,
            } => {
                if generation != self.generation || self.game.is_none() {
                    return;
                }
                if self.champion.is_none() {
                    // Per-champion numbers need the champion; ask the worker to look right now.
                    self.shared.update(|control| control.force_live_poll = true);
                }
                let recognized = cards.iter().flatten().count();
                if !manual && recognized > 0 {
                    let anvil_count = cards
                        .iter()
                        .filter(|c| matches!(c, Some(scan::CardChoice::Anvil(_))))
                        .count();
                    let kind = if anvil_count > 0 && anvil_count >= recognized - anvil_count {
                        "Stat Anvil offer"
                    } else {
                        "Augment offer"
                    };
                    println!("{kind} detected: recognized {recognized}/{count} titles.");
                }
                self.last_offer = Some(OfferState {
                    count,
                    cards,
                    details,
                });
                self.render_offer();
                if any_miss
                    && !manual
                    && self
                        .last_auto_diag
                        .is_none_or(|at| at.elapsed() >= AUTO_DIAG_GAP)
                {
                    self.last_auto_diag = Some(Instant::now());
                    self.save_diag(
                        "offer-miss",
                        None,
                        Some("OCR missed one or more cards".into()),
                    );
                }
            }
            WorkerEvent::OfferClosed { cursor } => {
                self.record_picked_augment(cursor);
                self.hide_offer();
                self.last_offer = None;
            }
            WorkerEvent::GateNoMatch {
                strip_pixels,
                strip_rect,
            } => {
                if self
                    .last_auto_diag
                    .is_none_or(|at| at.elapsed() >= AUTO_DIAG_GAP)
                {
                    self.last_auto_diag = Some(Instant::now());
                    self.save_diag(
                        "gate-no-match",
                        Some((strip_pixels, strip_rect)),
                        Some("Pixel gate stayed active without recognizing an offer".into()),
                    );
                }
            }
            WorkerEvent::LiveUpdated { champion, loadout } => self.live_updated(champion, loadout),
            WorkerEvent::ChampSelectUpdated(state) => self.champ_select_updated(state),
            WorkerEvent::DataReloaded(result) => self.data_reloaded(result),
        }
    }

    fn live_updated(&mut self, champion: String, fresh: builds::Loadout) {
        if self.game.is_none() {
            return;
        }
        let champion = self.champion_override.clone().unwrap_or(champion);
        let champion_changed = self.champion.as_deref() != Some(champion.as_str());
        let shop_changed = fresh.in_shop_window() != self.loadout.in_shop_window();
        let inputs_changed = !fresh.same_build_inputs(&self.loadout);
        if shop_changed {
            // A death or respawn goes back to choosing the panel size automatically.
            self.compact_override = None;
        }
        let match_started = self.loadout.game_time <= 0.0 && fresh.game_time > 0.0;
        if champion_changed || match_started {
            // Loading screen -> live match transition: League's DirectX surface can assert itself
            // over topmost windows once the match finishes loading, so re-assert HWND_TOPMOST and
            // arm the brief Z-order guard for 10s.
            self.build_rect = None;
            self.offer_rect = None;
            self.zorder_guard = ZORDER_GUARD_TICKS;
            unsafe {
                SetTimer(
                    Some(self.build_overlay),
                    FOCUS_WATCH_TIMER,
                    FOCUS_WATCH_MS,
                    None,
                );
            }
        }
        self.champion = Some(champion);
        self.loadout = fresh;
        let buried = self
            .game
            .is_some_and(|game| self.build_shown && unsafe { is_below(self.build_overlay, game) });
        let stale = self.rendered.as_ref().is_none_or(|rendered| {
            champion_changed
                || match_started
                || buried
                || inputs_changed
                || shop_changed
                || rendered.lane != self.lane
                || rendered.compact != self.compact()
        });
        if stale {
            self.redraw_build();
        }
        if (champion_changed || inputs_changed) && self.last_offer.is_some() {
            // Add per-champion augment numbers or refresh live Stat Anvil grades.
            self.render_offer();
        }
    }

    fn champ_select_updated(&mut self, state: Option<champ_select::ChampSelectState>) {
        if self.client.is_none() || self.game.is_some() {
            self.champ_select_state = None;
            self.hide_champ_select();
            return;
        }
        self.champ_select_state = state;
        if self.champ_select_state.is_some() {
            self.redraw_champ_select();
        } else {
            self.hide_champ_select();
        }
    }

    fn hide_champ_select(&mut self) {
        CHAMP_SELECT_ROWS.with_borrow_mut(Vec::clear);
        if self.champ_select_shown {
            let _ = unsafe { ShowWindow(self.champ_select_overlay, SW_HIDE) };
        }
        self.champ_select_shown = false;
        self.champ_select_rect = None;
    }

    fn redraw_champ_select(&mut self) {
        let (Some(client), Some(state)) = (self.client, self.champ_select_state.as_ref()) else {
            self.hide_champ_select();
            return;
        };
        if !SHOW_BUILDS.get() {
            self.hide_champ_select();
            return;
        }
        let Some(rows) = champ_select::build_rows(state, &self.data, &self.builds) else {
            self.hide_champ_select();
            return;
        };
        let Ok(area) = (unsafe { game_area(client) }) else {
            self.hide_champ_select();
            return;
        };
        let Some(target) = champ_select_target_rect(area) else {
            self.hide_champ_select();
            return;
        };
        CHAMP_SELECT_ROWS.replace(rows);
        unsafe {
            if !self.champ_select_shown
                || self.champ_select_rect != Some(target)
                || is_below(self.champ_select_overlay, client)
            {
                if let Err(error) = position_topmost(self.champ_select_overlay, target) {
                    eprintln!("Could not show the Champ Select overlay: {error}");
                    self.hide_champ_select();
                    return;
                }
                self.champ_select_rect = Some(target);
            }
            let _ = InvalidateRect(Some(self.champ_select_overlay), None, false);
        }
        if !self.champ_select_shown {
            self.champ_select_shown = true;
            println!("Champ Select overlay shown.");
        }
    }

    fn data_reloaded(
        &mut self,
        result: std::result::Result<
            (
                updater::RefreshReport,
                Arc<tiers::Dataset>,
                Arc<builds::Builds>,
            ),
            String,
        >,
    ) {
        match result {
            Ok((report, data, builds)) => {
                self.data = data;
                self.tiers = Arc::new(self.data.tiers());
                self.builds = builds;
                self.generation += 1;
                let (generation, data, tiers) = (
                    self.generation,
                    Arc::clone(&self.data),
                    Arc::clone(&self.tiers),
                );
                self.shared.update(|control| {
                    control.generation = generation;
                    control.data = data;
                    control.tiers = tiers;
                    // Cards recognized with the old data point at the wrong augments.
                    control.reset_scanner = true;
                    control.force_live_poll = true;
                });
                self.hide_offer();
                self.last_offer = None;
                self.rendered = None;
                self.redraw_build();
                if self.champ_select_state.is_some() {
                    self.redraw_champ_select();
                }
                let text = format!(
                    "Patch {}  ·  stats {}  ·  {} augments  ·  {} champions",
                    report.patch, report.stats_date, report.augments, report.champions
                );
                println!("Patch data refreshed: {text}");
                if self.data.patch == report.patch {
                    self.notify("Patch data updated", &text);
                } else {
                    self.notify(
                        "Patch data downloaded but not loadable",
                        &format!("Still using patch {}.", self.data.patch),
                    );
                }
            }
            Err(error) => {
                eprintln!("Patch data refresh failed: {error}");
                self.notify("Patch data refresh failed", &error);
            }
        }
    }

    /// "Refresh patch data" from the tray menu: download on a short-lived thread.
    fn refresh_data(&mut self) {
        if self.refreshing.swap(true, Ordering::SeqCst) {
            self.notify("Refreshing patch data...", "A refresh is already running.");
            return;
        }
        self.notify(
            "Refreshing patch data...",
            "Downloading the latest ARAM Mayhem statistics. This takes a minute.",
        );
        let shared = Arc::clone(&self.shared);
        let refreshing = Arc::clone(&self.refreshing);
        let spawned = std::thread::Builder::new()
            .name("overlay-refresh".into())
            .spawn(move || {
                let result = updater::refresh_patch_data().map(|report| {
                    let dir = updater::data_dir();
                    (
                        report,
                        Arc::new(tiers::Dataset::load_with_override(dir.as_deref())),
                        Arc::new(builds::Builds::load_with_override(dir.as_deref())),
                    )
                });
                refreshing.store(false, Ordering::SeqCst);
                shared.post(WorkerEvent::DataReloaded(result));
            });
        if let Err(error) = spawned {
            self.refreshing.store(false, Ordering::SeqCst);
            self.notify("Patch data refresh failed", &error.to_string());
        }
    }

    fn hide_offer(&mut self) {
        self.clear_offer(false);
    }

    /// Clears augment badges. While League is focused, paints the transparent color key instead of
    /// calling `ShowWindow(SW_HIDE)` so Windows never drops League's `ClipCursor` mouse border.
    fn clear_offer(&mut self, hide_window: bool) {
        unsafe {
            let _ = KillTimer(Some(self.overlay), 1);
            BADGES.with_borrow_mut(Vec::clear);
            HEADER.replace(None);
            if hide_window {
                if self.offer_shown {
                    let _ = ShowWindow(self.overlay, SW_HIDE);
                }
                self.offer_shown = false;
                self.offer_rect = None;
            } else if self.offer_shown {
                let _ = InvalidateRect(Some(self.overlay), None, false);
            }
        }
    }

    /// Clears the build panel. While League is focused, paints transparent instead of `SW_HIDE`.
    fn hide_build(&mut self, hide_window: bool) {
        BUILD_ROWS.with_borrow_mut(Vec::clear);
        if hide_window {
            if self.build_shown {
                let _ = unsafe { ShowWindow(self.build_overlay, SW_HIDE) };
            }
            self.build_shown = false;
            self.build_rect = None;
        } else if self.build_shown {
            let _ = unsafe { InvalidateRect(Some(self.build_overlay), None, false) };
        }
    }

    /// The "No augment cards found" notice timed out.
    fn notice_expired(&mut self) {
        self.hide_offer();
    }

    /// Infers which augment the player clicked from the cursor position when an offer closes,
    /// keeping build-warping augments so the build panel can adapt for the rest of the match.
    fn record_picked_augment(&mut self, cursor: Option<(i32, i32)>) {
        let (Some((x, y)), Some(game), Some(offer)) = (cursor, self.game, &self.last_offer) else {
            return;
        };
        let Ok(area) = (unsafe { game_area(game) }) else {
            return;
        };
        let Some(slot) = scan::card_slot_at(area, offer.count, x, y) else {
            return;
        };
        let Some(scan::CardChoice::Augment(card)) = offer.cards.get(slot).copied().flatten() else {
            return;
        };
        let Some(id) = self.data.augment_id(card) else {
            return;
        };
        if tiers::Dataset::augment_hint_by_id(id).is_some()
            && !self.picked_augments.iter().any(|existing| existing == id)
        {
            println!(
                "Picked build-warping augment: {} ({id})",
                self.data.augment_name(card)
            );
            self.picked_augments.push(id.to_string());
            self.redraw_build();
        }
    }

    /// Saves a compressed diagnostic bundle (state.json + screen.jpg/strip.jpg) off the UI thread.
    fn save_diag(&self, reason: &str, strip: Option<(Vec<u8>, RECT)>, note: Option<String>) {
        let game = self.game.or_else(foreground_game);
        let area = game.and_then(|hwnd| unsafe { game_area(hwnd) }.ok());
        let last_offer: Vec<String> = self
            .last_offer
            .as_ref()
            .map(|offer| {
                offer
                    .cards
                    .iter()
                    .map(|card| {
                        card.map_or_else(
                            || "?".to_string(),
                            |c| match c {
                                scan::CardChoice::Augment(card) => {
                                    self.data.augment_name(card).to_string()
                                }
                                scan::CardChoice::Anvil(anvil) => match anvil.roll {
                                    Some(roll) => format!(
                                        "{} (+{}{})",
                                        anvil.shard.name(),
                                        roll,
                                        if anvil.percent { "%" } else { "" }
                                    ),
                                    None => anvil.shard.name().to_string(),
                                },
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let build_lines: Vec<String> = BUILD_ROWS.with_borrow(|rows| {
            rows.iter()
                .map(|row| String::from_utf16_lossy(&row.text))
                .collect()
        });
        let ctx = diag::DiagContext {
            reason: reason.to_string(),
            timestamp_ms: diag::now_ms(),
            patch: self.data.patch.clone(),
            source_patch: self.builds.source_patch.clone(),
            game_rect: area.map(|r| [r.left, r.top, r.right, r.bottom]),
            resolution: area.map(|r| [r.right - r.left, r.bottom - r.top]),
            champion: self.champion.clone(),
            lane_override: self.lane.label().to_string(),
            compact: self.compact(),
            picked_augments: self.picked_augments.clone(),
            my_items: self.loadout.items.clone(),
            enemies: self
                .loadout
                .enemies
                .iter()
                .map(|e| (e.champion.clone(), e.items.clone()))
                .collect(),
            is_dead: self.loadout.is_dead,
            game_time: self.loadout.game_time,
            current_gold: self.loadout.current_gold,
            ability_power: self.loadout.ability_power,
            attack_damage: self.loadout.attack_damage,
            last_offer,
            build_rows: build_lines,
            note,
        };
        let capture_screen = reason == "manual" || reason == "gate-no-match";
        let notify_done = reason == "manual" && self.game.is_none();
        let _ = std::thread::Builder::new()
            .name("overlay-diag".into())
            .spawn(move || {
                unsafe {
                    let _ = RoInitialize(RO_INIT_MULTITHREADED);
                }
                let screen = if capture_screen {
                    area.and_then(diag::capture_rect_bgra)
                } else {
                    None
                };
                let strip_ref = strip.as_ref().map(|(pixels, rect)| {
                    (
                        pixels.as_slice(),
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    )
                });
                let screen_ref = screen
                    .as_ref()
                    .map(|(pixels, w, h)| (pixels.as_slice(), *w, *h));
                match diag::save_bundle(&ctx, screen_ref, strip_ref) {
                    Ok(path) => {
                        println!(
                            "Saved diagnostic snapshot ({}): {}",
                            ctx.reason,
                            path.display()
                        );
                    }
                    Err(error) => {
                        eprintln!("Could not save diagnostic snapshot: {error}");
                    }
                }
                let _ = notify_done;
            });
    }

    fn redraw_build(&mut self) {
        let Some(game) = self.game else {
            return;
        };
        if !SHOW_BUILDS.get() {
            self.hide_build(false);
            return;
        }
        let Some(champion) = self.champion.clone() else {
            return;
        };
        let compact = self.compact();
        let rows = build_rows(
            &self.data,
            &self.builds,
            &champion,
            &self.loadout,
            self.lane,
            compact,
            &self.picked_augments,
        );
        self.rendered = Some(RenderedBuild {
            lane: self.lane,
            compact,
        });
        match rows {
            Some(rows) => {
                match unsafe {
                    show_build(
                        self.build_overlay,
                        game,
                        rows,
                        compact,
                        &mut self.build_shown,
                        &mut self.build_rect,
                    )
                } {
                    Ok(()) => {}
                    Err(error) => {
                        eprintln!("Could not show the build panel: {error}");
                        self.hide_build(true);
                    }
                }
            }
            None => self.hide_build(false),
        }
    }

    /// Draws the augment badges for `last_offer`. They stay until the offer closes or focus is lost.
    fn render_offer(&mut self) {
        let (
            Some(game),
            Some(OfferState {
                count,
                cards,
                details,
            }),
        ) = (self.game, self.last_offer.clone())
        else {
            return;
        };
        let area = match unsafe { game_area(game) } {
            Ok(area) => area,
            Err(error) => {
                eprintln!("Could not locate the League game area: {error}");
                return;
            }
        };
        let width = area.right - area.left;
        let height = area.bottom - area.top;
        let recognized = cards.iter().flatten().count();
        let data = &*self.data;
        let champion = self.champion.as_deref();
        let centers = scan::card_centers(width, height, count);
        let anvil_count = cards
            .iter()
            .filter(|c| matches!(c, Some(scan::CardChoice::Anvil(_))))
            .count();
        let aug_count = recognized.saturating_sub(anvil_count);
        let is_anvil_offer = anvil_count > 0 && anvil_count >= aug_count;
        let (badges, header) = if is_anvil_offer {
            let anvil_cards: Vec<Option<anvils::AnvilCard>> = (0..count)
                .map(|i| match cards.get(i).copied().flatten() {
                    Some(scan::CardChoice::Anvil(a)) => Some(a),
                    _ => None,
                })
                .collect();
            let profile = self.builds.anvil_profile(
                champion,
                &self.loadout,
                self.lane,
                &self.picked_augments,
            );
            let scored = anvils::evaluate_offer(&anvil_cards, &profile);
            let badges: Vec<Badge> = (0..count)
                .map(|index| {
                    let entry = scored.get(index).and_then(|s| s.as_ref());
                    let is_best = !details && recognized >= 2 && entry.is_some_and(|s| s.is_best);
                    let label = entry.map(|s| {
                        if is_best {
                            format!("★ BEST  ·  {}", s.reason)
                        } else {
                            s.reason.clone()
                        }
                    });
                    Badge {
                        center: centers[index],
                        grade: entry.map(|s| s.grade),
                        label: label.unwrap_or_default().encode_utf16().collect(),
                        is_best,
                        build_hint: None,
                        champion_pick: None,
                        hint: None,
                    }
                })
                .collect();
            let header = if details {
                let lane_name = match profile.lane {
                    anvils::AnvilLane::Ad => "AD",
                    anvils::AnvilLane::Ap => "AP",
                    anvils::AnvilLane::Tank => "Tank",
                    anvils::AnvilLane::Hybrid => "Hybrid",
                };
                Some(Header::plain(format!("Stat Anvil  ·  {lane_name} profile")))
            } else {
                None
            };
            (badges, header)
        } else {
            let aug_cards: Vec<Option<tiers::CardStats>> = (0..count)
                .map(|i| match cards.get(i).copied().flatten() {
                    Some(scan::CardChoice::Augment(c)) => Some(c),
                    _ => None,
                })
                .collect();
            let verdict = data.evaluate_offer(champion, &aug_cards);
            let reroll = !details && verdict.recommend_reroll;
            let picks = champion.and_then(|name| {
                let needs_load = match &self.cached_picks {
                    Some((patch, cached_champ, _)) => patch != &data.patch || cached_champ != name,
                    None => true,
                };
                if needs_load {
                    let loaded = tiers::ChampionPicks::load(&data.patch, name);
                    self.cached_picks = Some((data.patch.clone(), name.to_string(), loaded));
                }
                self.cached_picks.as_ref().and_then(|(_, _, p)| p.as_ref())
            });
            let badges: Vec<Badge> = (0..count)
                .map(|index| {
                    let card = aug_cards.get(index).copied().flatten();
                    let champion_stats = champion
                        .zip(card)
                        .and_then(|(name, card)| data.champion_stats(name, card));
                    let is_best =
                        !details && !reroll && recognized >= 2 && verdict.best_index == Some(index);
                    let label = card.map(|card| badge_text(card, champion_stats, is_best, details));
                    let build_hint = card.filter(|_| !details).and_then(|card| {
                        picks
                            .as_ref()
                            .and_then(|picks| picks.weapon_items(data, card))
                            .map(|items| {
                                let names: Vec<&str> = items.iter().map(String::as_str).collect();
                                BuildLine::new(items.join(" / "), &names)
                            })
                            .or_else(|| {
                                data.is_weapon_of_destiny(card)
                                    .then(|| champion.and_then(|id| weapon_line(&self.builds, id)))
                                    .flatten()
                            })
                            .or_else(|| {
                                data.augment_item_hint(card).map(|(label, items)| {
                                    BuildLine::new(format!("{label}: {}", items.join(" / ")), items)
                                })
                            })
                    });
                    Badge {
                        center: centers[index],
                        grade: card
                            .map(|card| champion_stats.map_or(card.tier, |stats| stats.tier)),
                        label: label.unwrap_or_default().encode_utf16().collect(),
                        is_best,
                        build_hint,
                        champion_pick: picks
                            .as_ref()
                            .zip(card)
                            .and_then(|(picks, card)| picks.match_share(data, card))
                            .map(|(share, count)| {
                                format!("CN {share:.2}% match share  ·  {count} picks")
                                    .encode_utf16()
                                    .collect()
                            }),
                        hint: card
                            .and_then(|card| {
                                if details {
                                    card.rank_change
                                        .map(|change| format!("Global rank move {change:+}"))
                                } else {
                                    champion
                                        .and_then(|name| data.combo_hint(name, card))
                                        .map(|partner| format!("Combo with {partner}"))
                                }
                            })
                            .map(|label| label.encode_utf16().collect()),
                    }
                })
                .collect();
            let header = if recognized == 0 {
                Some(Header::plain("No augment or anvil cards found".to_string()))
            } else if details {
                let mut label = format!("Patch {}", data.patch);
                if let Some(date) = &data.stats_date {
                    label.push_str("  ·  Stats ");
                    label.push_str(date);
                }
                Some(Header::plain(label))
            } else if reroll {
                Some(Header::reroll())
            } else {
                None
            };
            (badges, header)
        };
        HEADER.replace(header);
        BADGES.replace(badges);
        let target = RECT {
            left: area.left,
            top: area.top + height * BADGE_CENTER_Y_PERCENT / 100
                - BADGE_HEIGHT / 2
                - HEADER_HEIGHT,
            right: area.left + width,
            bottom: area.top + height * BADGE_CENTER_Y_PERCENT / 100 - BADGE_HEIGHT / 2
                + HINT_TOP
                + HINT_HEIGHT,
        };
        unsafe {
            if !self.offer_shown || self.offer_rect != Some(target) || is_below(self.overlay, game)
            {
                let shown = position_topmost(self.overlay, target);
                if let Err(error) = shown {
                    eprintln!("Could not show the augment badges: {error}");
                    return;
                }
                report_visibility(self.overlay);
                self.offer_rect = Some(target);
            }
            let _ = InvalidateRect(Some(self.overlay), None, false);
            if recognized == 0 {
                // Nothing to track: the empty notice clears itself.
                SetTimer(Some(self.overlay), 1, EMPTY_NOTICE_MS, None);
                self.last_offer = None;
            } else {
                // A recognized offer stays up until it closes or League loses focus.
                let _ = KillTimer(Some(self.overlay), 1);
            }
        }
        self.offer_shown = true;
    }
}

/// The text on a card's badge: consistent champion WR + delta when known, compact global pick rank
/// when champion WR is unavailable, and full pick-rate delta details only on `Shift+F8`.
fn badge_text(
    card: tiers::CardStats,
    champion: Option<tiers::ChampionAugmentStats>,
    best: bool,
    details: bool,
) -> String {
    if details {
        return badge_label(card);
    }
    match (champion, best) {
        (Some(stats), true) => format!(
            "★ BEST · {:.1}% WR ({:+.1})",
            stats.win_rate, stats.win_delta
        ),
        (Some(stats), false) => format!(
            "{:.1}% WR ({:+.1}) · {}",
            stats.win_rate,
            stats.win_delta,
            thousands(stats.games)
        ),
        (None, true) => format!(
            "★ BEST · Global #{} · {:.0}%",
            card.rarity_rank, card.pick_rate
        ),
        (None, false) => format!("Global #{} · {:.0}% pick", card.rarity_rank, card.pick_rate),
    }
}

fn build_rows(
    data: &tiers::Dataset,
    builds: &builds::Builds,
    id: &str,
    loadout: &builds::Loadout,
    lane: builds::LaneOverride,
    compact: bool,
    picked_augments: &[String],
) -> Option<Vec<BuildLine>> {
    let champion = data.champions.get(id)?;
    let plan = builds.plan_with_augments(id, loadout, lane, picked_augments)?;
    let anvil_profile = builds.anvil_profile(Some(id), loadout, lane, picked_augments);
    let skill_advice = skills::advice(id, anvil_profile.lane, loadout.level, loadout.skill_levels);
    let lane_tag = if lane == builds::LaneOverride::Auto {
        String::new()
    } else {
        format!("[{}]  ", lane.label())
    };
    if compact {
        let skill_ping = skill_advice
            .as_ref()
            .filter(|a| a.unspent)
            .and_then(|a| a.next)
            .map(|key| format!("Lvl up: {key}"));
        let tag = skill_ping.unwrap_or_else(|| short_tag(&plan));
        let line = if let Some(next) = &plan.next {
            BuildLine::new(
                format!("{lane_tag}Next: {}  ·  {tag}  ·  Alt+F8", next.name),
                &[next.name],
            )
        } else if plan.full_build {
            BuildLine::new(
                format!("{lane_tag}{}  ·  Full build  ·  Alt+F8", champion.name),
                &[],
            )
        } else {
            BuildLine::new(
                format!("{lane_tag}{}  ·  {tag}  ·  Alt+F8", champion.name),
                &[],
            )
        };
        return Some(vec![line]);
    }
    let mut rows = Vec::new();
    if let Some(core) = &plan.route {
        let route: Vec<&str> = core.items.iter().map(|&(name, _)| name).collect();
        let header = match (core.win, core.games) {
            (Some(win), Some(games)) => format!(
                "{lane_tag}{}  ·  {}  ·  {:.1}% win  ·  {} games",
                champion.name,
                plan.summary,
                win * 100.0,
                thousands(games)
            ),
            _ => format!("{lane_tag}{}  ·  {} core", champion.name, plan.summary),
        };
        rows.push(BuildLine::new(header, &[]));
        rows.push(BuildLine::marked(route.join(" → "), &core.items));
    } else {
        let header = if plan.full_build {
            format!(
                "{lane_tag}{}  ·  Full build  ·  {}",
                champion.name, plan.summary
            )
        } else {
            format!("{lane_tag}{}  ·  {}", champion.name, plan.summary)
        };
        rows.push(BuildLine::new(header, &[]));
    }
    if let Some(next) = &plan.next {
        rows.push(BuildLine::new(
            format!("Next: {}  ·  {:+.1} pp win rate", next.name, next.edge),
            &[next.name],
        ));
    }
    if !plan.options.is_empty() {
        let label = if plan.full_build {
            "Swap options"
        } else if plan.owned > 0 {
            "Fits your build"
        } else {
            "Options"
        };
        rows.push(BuildLine::new(
            format!("{label}: {}", plan.options.join(" / ")),
            &plan.options,
        ));
    }
    if let Some(defense) = &plan.defense {
        rows.push(BuildLine::new(
            format!(
                "Vs {} {}: {}",
                defense.threat,
                if defense.magic { "AP" } else { "AD" },
                defense.items.join(" / ")
            ),
            &defense.items,
        ));
    }
    if let Some(situational) = &plan.situational {
        rows.push(BuildLine::new(
            format!("{}: {}", situational.label, situational.items.join(" / ")),
            &situational.items,
        ));
    }
    if let Some(tip) = &plan.augment_tip {
        rows.push(BuildLine::new(
            format!("{}: {}", tip.label, tip.items.join(" / ")),
            &tip.items,
        ));
    }
    if let Some(boots) = plan.boots {
        rows.push(BuildLine::new(format!("Boots: {boots}"), &[boots]));
    }
    if let Some(advice) = skill_advice {
        let label = match (advice.unspent, advice.next) {
            (true, Some(key)) => format!("Skills: {}  ·  Lvl up: {key}", advice.order),
            (false, Some(key)) => format!("Skills: {}  ·  Next: {key}", advice.order),
            _ => format!("Skills: {}", advice.order),
        };
        rows.push(BuildLine::new(label, &[]));
    }
    rows.push(BuildLine::new(
        format!(
            "AramHex {}  ·  {}M Mayhem games  ·  {}",
            builds.source_patch,
            builds.games / 1_000_000,
            if plan.full_build {
                "full build".to_string()
            } else {
                match plan.owned {
                    0 => "updates as you buy".to_string(),
                    1 => "adapted to 1 item".to_string(),
                    owned => format!("adapted to {owned} items"),
                }
            }
        ),
        &[],
    ));
    Some(rows)
}

/// What the one-line panel says about the enemy team, e.g. `Vs 4 AP` or `Vs Healing`.
fn short_tag(plan: &builds::Plan) -> String {
    if let Some(defense) = &plan.defense {
        format!(
            "Vs {} {}",
            defense.threat,
            if defense.magic { "AP" } else { "AD" }
        )
    } else if let Some(situational) = &plan.situational {
        situational.label.to_string()
    } else if let Some(tip) = &plan.augment_tip {
        tip.label.to_string()
    } else {
        plan.summary.clone()
    }
}

/// 25276 as "25k", 940 as "940".
fn thousands(count: u32) -> String {
    if count >= 1000 {
        format!("{}k", count / 1000)
    } else {
        count.to_string()
    }
}

/// Weapon of Destiny upgrades the first legendary item, so suggest the items Weapon of Destiny
/// players on this champion did best with.
fn weapon_line(builds: &builds::Builds, id: &str) -> Option<BuildLine> {
    let items = builds.weapon(id);
    (!items.is_empty()).then(|| BuildLine::new(format!("Weapon: {}", items.join(" / ")), &items))
}

fn is_window_class(hwnd: HWND, target: &str) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut class = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    len == target.len()
        && class[..len]
            .iter()
            .zip(target.encode_utf16())
            .all(|(a, b)| *a == b)
}

fn is_league_window(hwnd: HWND) -> bool {
    // Match by Riot's window class directly so launch/loading-screen title changes never miss it.
    is_window_class(hwnd, "RiotWindowClass")
}

fn is_client_window(hwnd: HWND) -> bool {
    is_window_class(hwnd, "RCLIENT")
}

fn foreground_game() -> Option<HWND> {
    let fg = unsafe { GetForegroundWindow() };
    is_league_window(fg).then_some(fg)
}

fn foreground_client() -> Option<HWND> {
    let fg = unsafe { GetForegroundWindow() };
    is_client_window(fg).then_some(fg)
}

fn champ_select_target_rect(area: RECT) -> Option<RECT> {
    let width = CHAMP_SELECT_WIDTH.min(area.right - area.left - 32);
    let max_height = BUILD_PAD * 2 + CHAMP_SELECT_MAX_ROWS * BUILD_ROW;
    let height = max_height.min(area.bottom - area.top - CHAMP_SELECT_TOP - 24);
    if width < 180 || height < BUILD_PAD * 2 + BUILD_ROW {
        return None;
    }
    Some(RECT {
        left: area.right - width - 16,
        top: area.top + CHAMP_SELECT_TOP,
        right: area.right - 16,
        bottom: area.top + CHAMP_SELECT_TOP + height,
    })
}

/// Writes scan samples on a short-lived background thread so disk I/O never delays badges.
fn save_samples_async(samples: Vec<scan::Sample>) {
    let _ = std::thread::Builder::new()
        .name("overlay-samples".into())
        .spawn(move || {
            let read = scan::describe(&samples);
            save_samples(&samples, &read);
        });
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

/// Runs a window-positioning call without letting Windows clear League's `ClipCursor` border.
unsafe fn preserve_clip_cursor<T>(action: impl FnOnce() -> T) -> T {
    unsafe {
        let mut before = RECT::default();
        let had_clip = GetClipCursor(&mut before).is_ok();
        let result = action();
        if had_clip {
            let mut after = RECT::default();
            if GetClipCursor(&mut after).is_ok() && after != before {
                let _ = ClipCursor(Some(&before));
            }
        }
        result
    }
}

/// True when `game` sits above `overlay` in Windows' Z-order (e.g. after League finishes loading
/// screen and its DirectX swapchain promotes itself above an already-visible overlay).
unsafe fn is_below(overlay: HWND, game: HWND) -> bool {
    unsafe {
        let mut cursor = GetWindow(overlay, GW_HWNDPREV).ok();
        let mut steps = 0;
        while let Some(hwnd) = cursor {
            if hwnd == game {
                return true;
            }
            steps += 1;
            if steps >= 64 {
                break;
            }
            cursor = GetWindow(hwnd, GW_HWNDPREV).ok();
        }
        false
    }
}

/// Positions `overlay` in the topmost band above League. If `overlay` is already visible, cycles
/// `HWND_NOTOPMOST -> HWND_TOPMOST` so Windows DWM drops League's DirectFlip plane and composites
/// the overlay on top without requiring an Alt-Tab.
unsafe fn position_topmost(overlay: HWND, target: RECT) -> Result<()> {
    unsafe {
        preserve_clip_cursor(|| {
            if IsWindowVisible(overlay).as_bool() {
                let _ = SetWindowPos(
                    overlay,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            SetWindowPos(
                overlay,
                Some(HWND_TOPMOST),
                target.left,
                target.top,
                target.right - target.left,
                target.bottom - target.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        })
    }
}

/// Pins the item-build panel to the game's top-right corner once, then repaints in place so
/// compact/expanded switches never call `SetWindowPos` or disrupt League's mouse clip border.
unsafe fn show_build(
    build_overlay: HWND,
    game: HWND,
    rows: Vec<BuildLine>,
    compact: bool,
    was_shown: &mut bool,
    shown_rect: &mut Option<RECT>,
) -> Result<()> {
    let area = unsafe { game_area(game)? };
    let width = BUILD_WIDTH.min(area.right - area.left - 32);
    let max_height = BUILD_PAD * 2 + BUILD_MAX_ROWS * BUILD_ROW;
    let height = max_height.min(area.bottom - area.top - BUILD_TOP - 32);
    if width <= 0 || height < BUILD_PAD * 2 + BUILD_ROW {
        BUILD_ROWS.with_borrow_mut(Vec::clear);
        return Ok(());
    }
    let target = RECT {
        left: area.right - width - 16,
        top: area.top + BUILD_TOP,
        right: area.right - 16,
        bottom: area.top + BUILD_TOP + height,
    };
    BUILD_ROWS.replace(rows);
    BUILD_COMPACT.set(compact);
    unsafe {
        if !*was_shown || *shown_rect != Some(target) || is_below(build_overlay, game) {
            position_topmost(build_overlay, target)?;
            report_visibility(build_overlay);
            *shown_rect = Some(target);
        }
        let _ = InvalidateRect(Some(build_overlay), None, false);
    }
    if !*was_shown {
        *was_shown = true;
        println!("Build panel shown.");
    }
    Ok(())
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

struct PaintResources {
    font: HFONT,
    key_brush: HBRUSH,
    plate_brush: HBRUSH,
    held_brush: HBRUSH,
}

impl PaintResources {
    fn get() -> Self {
        thread_local! {
            static CACHE: RefCell<Option<PaintResources>> = const { RefCell::new(None) };
        }
        CACHE.with_borrow_mut(|slot| {
            if let Some(res) = slot {
                return PaintResources {
                    font: res.font,
                    key_brush: res.key_brush,
                    plate_brush: res.plate_brush,
                    held_brush: res.held_brush,
                };
            }
            unsafe {
                let res = PaintResources {
                    font: CreateFontW(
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
                    ),
                    key_brush: CreateSolidBrush(COLOR_KEY),
                    plate_brush: CreateSolidBrush(COLORREF(0x00221b13)),
                    held_brush: CreateSolidBrush(COLORREF(0x0050d070)),
                };
                *slot = Some(PaintResources {
                    font: res.font,
                    key_brush: res.key_brush,
                    plate_brush: res.plate_brush,
                    held_brush: res.held_brush,
                });
                res
            }
        })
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
        let screen_dc = BeginPaint(hwnd, &mut paint);
        let mut client = RECT::default();
        let has_client = GetClientRect(hwnd, &mut client).is_ok();
        let width = (client.right - client.left).max(1);
        let height = (client.bottom - client.top).max(1);
        // Double-buffer into an offscreen compatible DC so rapid rerolls and panel switches never flicker.
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let mem_bmp = if !mem_dc.is_invalid() {
            CreateCompatibleBitmap(screen_dc, width, height)
        } else {
            HBITMAP::default()
        };
        let (dc, old_bmp) = if !mem_dc.is_invalid() && !mem_bmp.is_invalid() {
            (mem_dc, Some(SelectObject(mem_dc, mem_bmp.into())))
        } else {
            (screen_dc, None)
        };
        let res = PaintResources::get();
        FillRect(dc, &client, res.key_brush);
        SetBkMode(dc, TRANSPARENT);
        let previous = SelectObject(dc, res.font.into());
        if BUILD_HWND.get() == Some(hwnd) {
            if has_client {
                BUILD_ROWS.with_borrow_mut(|rows| draw_build(dc, &client, rows));
            }
        } else if CHAMP_SELECT_HWND.get() == Some(hwnd) {
            if has_client {
                CHAMP_SELECT_ROWS.with_borrow_mut(|rows| draw_champ_select(dc, &client, rows));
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
                    if let Some(header) = header {
                        draw_item_chip(
                            dc,
                            &mut header.text,
                            middle,
                            half_width,
                            0,
                            &[],
                            ChipStyle {
                                border: header.border,
                                border_width: header.border_width,
                                text: header.color,
                            },
                        );
                    }
                });
                for badge in badges {
                    let Badge {
                        center,
                        grade,
                        label,
                        hint,
                        build_hint,
                        champion_pick,
                        is_best,
                    } = badge;
                    let center = *center;
                    let half_width = if grade.is_some() {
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
                        Some('S') => 0x007fe3ff,
                        Some('A') => 0x00f1b8d9,
                        Some('B') => 0x00ffcea1,
                        Some('C') => 0x00d0d0a3,
                        _ => 0x00c0b7b0,
                    });
                    if *is_best {
                        rounded_plate(dc, &rect, BEST_BORDER, 2);
                    } else {
                        rounded_plate(dc, &rect, accent, 1);
                    }
                    let mut tier_rect = rect;
                    let show_label = grade.is_some() && half_width >= 40;
                    if show_label {
                        tier_rect.right = rect.left + 42;
                        rect.left = tier_rect.right;
                        rect.right -= 9;
                    }
                    SetTextColor(dc, accent);
                    DrawTextW(
                        dc,
                        &mut [grade.unwrap_or('?') as u16],
                        &mut tier_rect,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    if show_label && !label.is_empty() {
                        SetTextColor(dc, TEXT_COLOR);
                        DrawTextW(
                            dc,
                            label,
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
                            &build.icons,
                            ChipStyle::PLAIN,
                        );
                    } else if let Some(hint) = hint {
                        draw_item_chip(
                            dc,
                            hint,
                            center,
                            half_width,
                            HEADER_HEIGHT + HINT_TOP,
                            &[],
                            ChipStyle::PLAIN,
                        );
                    }
                    if let Some(pick) = champion_pick {
                        draw_item_chip(
                            dc,
                            pick,
                            center,
                            half_width,
                            CHAMPION_TOP,
                            &[],
                            ChipStyle::PLAIN,
                        );
                    }
                }
            });
        }
        SelectObject(dc, previous);
        if let Some(old_bmp) = old_bmp {
            let _ = BitBlt(screen_dc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
        }
        if !mem_bmp.is_invalid() {
            let _ = DeleteObject(mem_bmp.into());
        }
        if !mem_dc.is_invalid() {
            let _ = DeleteDC(mem_dc);
        }
        let _ = EndPaint(hwnd, &paint);
        LRESULT(0)
    }
}

unsafe fn draw_champ_select(dc: HDC, area: &RECT, rows: &mut [champ_select::ChampSelectRow]) {
    if rows.is_empty() {
        return;
    }
    let width = area.right - area.left;
    let height = (BUILD_PAD * 2 + rows.len() as i32 * BUILD_ROW).min(area.bottom - area.top);
    let plate = RECT {
        left: area.right - width,
        top: area.top,
        right: area.right,
        bottom: area.top + height,
    };
    unsafe {
        rounded_plate(dc, &plate, PLATE_BORDER, 1);
        for (index, row) in rows.iter_mut().enumerate() {
            let top = plate.top + BUILD_PAD + index as i32 * BUILD_ROW;
            let mut text_rect = RECT {
                left: plate.left + 14,
                right: plate.right - 14,
                top,
                bottom: top + BUILD_ROW,
            };
            if let Some(tier) = row.tier {
                let mut tier_rect = RECT {
                    left: text_rect.left,
                    right: text_rect.left + 22,
                    top,
                    bottom: top + BUILD_ROW,
                };
                let tier_color = COLORREF(match tier {
                    'S' => 0x007fe3ff,
                    'A' => 0x00f1b8d9,
                    'B' => 0x00ffcea1,
                    'C' => 0x00d0d0a3,
                    _ => 0x00c0b7b0,
                });
                SetTextColor(dc, tier_color);
                DrawTextW(
                    dc,
                    &mut [tier as u16],
                    &mut tier_rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                text_rect.left = tier_rect.right + 4;
            }
            SetTextColor(
                dc,
                COLORREF(match row.tone {
                    champ_select::RowTone::Header | champ_select::RowTone::Upgrade => 0x007fe3ff,
                    champ_select::RowTone::You => 0x00ffffff,
                    champ_select::RowTone::Normal => 0x00f5f2ed,
                    champ_select::RowTone::Muted => 0x00b8aca3,
                }),
            );
            DrawTextW(
                dc,
                &mut row.text,
                &mut text_rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
}

unsafe fn draw_build(dc: HDC, area: &RECT, rows: &mut [BuildLine]) {
    if rows.is_empty() {
        return;
    }
    let last = rows.len() - 1;
    let width = if BUILD_COMPACT.get() {
        BUILD_COMPACT_WIDTH.min(area.right - area.left)
    } else {
        area.right - area.left
    };
    let height = (BUILD_PAD * 2 + rows.len() as i32 * BUILD_ROW).min(area.bottom - area.top);
    let plate = RECT {
        left: area.right - width,
        top: area.top,
        right: area.right,
        bottom: area.top + height,
    };
    unsafe {
        rounded_plate(dc, &plate, PLATE_BORDER, 1);
        for (index, row) in rows.iter_mut().enumerate() {
            let top = plate.top + BUILD_PAD + index as i32 * BUILD_ROW;
            let mut rect = RECT {
                left: plate.left + 16,
                right: plate.right - 16,
                top,
                bottom: top + BUILD_ROW,
            };
            SetTextColor(
                dc,
                COLORREF(match index {
                    0 => 0x007fe3ff,
                    _ if index == last => 0x00b8aca3,
                    _ => 0x00f5f2ed,
                }),
            );
            draw_row_icons(dc, &mut rect, &row.icons);
            DrawTextW(
                dc,
                &mut row.text,
                &mut rect,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct ChipStyle {
    border: COLORREF,
    border_width: i32,
    text: COLORREF,
}

impl ChipStyle {
    const PLAIN: Self = Self {
        border: PLATE_BORDER,
        border_width: 1,
        text: TEXT_COLOR,
    };
}

unsafe fn draw_item_chip(
    dc: HDC,
    label: &mut [u16],
    center: i32,
    half_width: i32,
    top: i32,
    icons: &[(icons::Icon, bool)],
    style: ChipStyle,
) {
    unsafe {
        let mut rect = RECT {
            left: center - half_width,
            right: center + half_width,
            top,
            bottom: top + HINT_HEIGHT,
        };
        rounded_plate(dc, &rect, style.border, style.border_width);
        rect.left += 7;
        rect.right -= 7;
        draw_row_icons(dc, &mut rect, icons);
        SetTextColor(dc, style.text);
        DrawTextW(
            dc,
            label,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

/// Draws item icons at the start of a row; items you already hold get a green frame.
fn draw_row_icons(dc: HDC, rect: &mut RECT, icons: &[(icons::Icon, bool)]) {
    if rect.right - rect.left < 100 {
        return;
    }
    let y = rect.top + (rect.bottom - rect.top - icons::SIZE) / 2;
    for &(icon, held) in icons {
        icons::draw(dc, rect.left, y, icon);
        if held {
            let frame = RECT {
                left: rect.left - 1,
                top: y - 1,
                right: rect.left + icons::SIZE + 1,
                bottom: y + icons::SIZE + 1,
            };
            let res = PaintResources::get();
            unsafe {
                FrameRect(dc, &frame, res.held_brush);
            }
        }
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

unsafe fn rounded_plate(dc: HDC, rect: &RECT, accent: COLORREF, border_width: i32) {
    let res = PaintResources::get();
    unsafe {
        let pen = CreatePen(PS_SOLID, border_width, accent);
        let old_pen = SelectObject(dc, pen.into());
        let old_brush = SelectObject(dc, res.plate_brush.into());
        let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, 22, 22);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dataset() -> tiers::Dataset {
        tiers::Dataset::load()
    }

    #[test]
    fn badge_text_prefers_champion_win_rate_and_marks_the_best_card() {
        let data = dataset();
        let tiers = data.tiers();
        let (card, _) = tiers.recognize("Jeweled Gauntlet").unwrap();
        let champion = tiers::ChampionAugmentStats {
            tier: 'A',
            win_rate: 53.34,
            win_delta: 1.34,
            games: 25_276,
        };
        assert_eq!(
            badge_text(card, Some(champion), false, false),
            "53.3% WR (+1.3) · 25k"
        );
        assert_eq!(
            badge_text(card, Some(champion), true, false),
            "★ BEST · 53.3% WR (+1.3)"
        );
        let global_best = badge_text(card, None, true, false);
        assert!(
            global_best.starts_with("★ BEST · Global #") && !global_best.contains("pp"),
            "{global_best}"
        );
        let global = badge_text(card, None, false, false);
        assert!(
            global.starts_with("Global #") && global.ends_with("% pick") && !global.contains("pp"),
            "{global}"
        );
        let details = badge_text(card, Some(champion), false, true);
        assert!(details.contains("% pick"), "{details}");
    }

    #[test]
    fn compact_panel_is_one_line_and_expanded_adds_the_situational_row() {
        let data = dataset();
        let builds = builds::Builds::load();
        let id = "lucian";
        let loadout = builds::Loadout {
            game_time: 600.0,
            ..Default::default()
        };
        let compact = build_rows(
            &data,
            &builds,
            id,
            &loadout,
            builds::LaneOverride::Auto,
            true,
            &[],
        )
        .unwrap();
        assert_eq!(compact.len(), 1);
        let expanded = build_rows(
            &data,
            &builds,
            id,
            &loadout,
            builds::LaneOverride::Auto,
            false,
            &[],
        )
        .unwrap();
        assert!(expanded.len() > 1);
        let tagged = build_rows(
            &data,
            &builds,
            id,
            &loadout,
            builds::LaneOverride::Tank,
            true,
            &[],
        )
        .unwrap();
        let text = String::from_utf16_lossy(&tagged[0].text);
        assert!(text.starts_with("[Tank]  "), "{text}");
        assert!(text.ends_with("Alt+F8"), "{text}");
    }
}
