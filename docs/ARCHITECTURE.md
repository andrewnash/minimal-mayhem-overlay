# Architecture

Minimal Mayhem Overlay is a single-binary Windows Win32 + WinRT application built with only four direct Rust crates (`windows`, `serde`, `serde_json`, `strsim`). Everything — screen capture, icon matching, OCR invocation, GDI rendering, HTTPS patch refresh, and diagnostic JPEG encoding — uses built-in Windows APIs.

## Module Map

| File | Responsibility |
| --- | --- |
| [`src/main.rs`](../src/main.rs) | UI message loop, foreground hook (`EVENT_SYSTEM_FOREGROUND` on `RiotWindowClass`), 1 s Z-order watchdog, hotkey handling, double-buffered GDI overlay rendering (`MayhemTiersOverlay`), and worker coordination. |
| [`src/scan.rs`](../src/scan.rs) | Offer detection pipeline: two-stage DXGI/GDI capture, dark-panel title gate, 3- vs. 4-card layout selection, persistent title-hash cache (`title-cache.tsv`), icon template lookup, lazy single-engine Windows OCR, shimmer hysteresis, and partial-open grace. |
| [`src/dxgi.rs`](../src/dxgi.rs) | Zero-copy-style GPU capture via `IDXGIOutputDuplication` with dirty-rect gating, partial-region staging texture copies (probe ribbon vs. full strip), and graceful GDI fallback. |
| [`src/augment_icons.rs`](../src/augment_icons.rs) | Pure-Rust 16×16 `sqrt(luma)` zero-mean normalized cross-correlation (ZNCC) template matcher backed by `data/augment-icons.bin` (~48 µs/card). |
| [`src/anvils.rs`](../src/anvils.rs) | Recognition (including unique prefixes and rolled stat values like `+25%` / `+35`) and build-aware S–D scoring for all 24 official Riot Stat Anvil shards. |
| [`src/tiers.rs`](../src/tiers.rs) | Bundled/override `augments.json` loader, fuzzy title matcher (`strsim`), per-champion WR grading, best-pick / `REROLL` offer evaluation, build-warping augment item hints, and optional `champion-picks.json` support. |
| [`src/builds.rs`](../src/builds.rs) | Bundled/override `builds.json` loader, lane-locked item planner (core routes, crit cap, AS needs, unique passive conflict filter, enemy AP/AD/heal/shield/tank callouts, build-warping augment adaptation), and Stat Anvil profile builder. |
| [`src/champ_select.rs`](../src/champ_select.rs) | Local League Client (LCU) `lockfile` discovery, loopback WinHTTP `/lol-champ-select/v1/session` poller, and Champ Select lite win-rate / bench-ranking panel builder. |
| [`src/skills.rs`](../src/skills.rs) | 173-champion lane-aware ARAM skill max orders and live next-skill-point advice (`Lvl up: Q` / `Next: R`) respecting ARAM level-3 starts, ult gates (6/11/16), and rank caps. |
| [`src/live.rs`](../src/live.rs) | Loopback HTTPS client (`127.0.0.1:2999/liveclientdata/allgamedata`) via WinHTTP with semantic diffing so ticking game clock/gold changes never trigger redundant repaints. |
| [`src/icons.rs`](../src/icons.rs) | Embedded 18×18 BGRA item-icon atlas (`data/item-icons.bin`) with O(1) `HashMap` lookup and direct `SetDIBitsToDevice` GDI drawing. |
| [`src/tray.rs`](../src/tray.rs) | System tray icon & context menu (`MinimalMayhemTray`), single-instance mutex, `HKCU\...\Run` auto-start toggle, rolling log redirection (`overlay.log` / `overlay.prev.log`), and panic hook (`crash.log`). |
| [`src/updater.rs`](../src/updater.rs) | Native WinHTTP background patch-data refresher that fetches arammayhem.com, AramHex, and Data Dragon, validates schemas, applies 150-game empirical-Bayes shrinkage, and atomically writes `%LOCALAPPDATA%\MinimalMayhemOverlay\data\{augments,builds}.json`. |
| [`src/diag.rs`](../src/diag.rs) | Off-thread diagnostic bundle saver (`state.json` + WinRT JPEG screenshots under `%LOCALAPPDATA%\MinimalMayhemOverlay\diag\`, auto-pruned to 30 folders). |

## Threading & Idle Behavior

```
┌──────────────────────┐   WM_APP events    ┌───────────────────────┐
│   UI Thread (Win32)  │◄───────────────────│   overlay-scanner     │
│  GetMessage loop     │                    │  DXGI probe (25 ms)   │
│  GDI double-buffered │───Condvar control─►│  Icon match / OCR     │
│  Tray + Hotkeys      │                    └───────────────────────┘
│  1 s Z-order guard   │   WM_APP events    ┌───────────────────────┐
└──────────────────────┘◄───────────────────│   overlay-live        │
         │                                  │  Game: Live API 500ms │
         │ on demand (short-lived threads)  │  Client: LCU 500ms/1.5│
         ├── overlay-diag (JPEG + state)    │  semantic diff        │
         ├── overlay-samples (misread BMPs) └───────────────────────┘
         └── overlay-refresh (WinHTTP)
```

- **Outside League (game & client):** `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` detects focus loss immediately. All overlay windows hide, hotkeys unregister, `overlay-scanner` releases DXGI and OCR handles (`release_idle_resources()`), `overlay-live` releases WinHTTP handles, and both worker threads park on a `Condvar`. CPU usage is **0%**.
- **In League Client (`RCLIENT`):** `overlay-live` reads `lockfile` from the client's install directory (via `QueryFullProcessImageNameW` with fallback to standard Riot Games paths) and polls `/lol-champ-select/v1/session` over loopback HTTPS, showing the click-through `champ_select_overlay` only while in Champ Select. `overlay-scanner` stays parked at **0% CPU**.
- **Inside League:** A 10-second Z-order watchdog (`FOCUS_WATCH_TIMER`) catches League's loading-screen-to-match DirectX transition and promotes the topmost windows (`HWND_NOTOPMOST → HWND_TOPMOST`) inside `preserve_clip_cursor` so League's mouse-clip border is never cleared.
- **No `SW_HIDE` while League is focused:** Clearing badges or hiding the build panel while League has focus paints the transparent `COLOR_KEY` instead of calling `ShowWindow(SW_HIDE)`, avoiding Windows DWM cursor-clip side effects.

## Card Recognition Pipeline (`src/scan.rs`)

1. **Idle probe (25 ms):** Capture only the thin title-band probe ribbon (~100 KB via DXGI dirty-rect check). If the dark-panel gate (`dark * 2 >= samples`) fails, sleep immediately.
2. **Layout & full strip:** When the gate passes, capture the full offer strip and score disjoint inner cores (`slot_core`) to select 3-card vs. 4-card layout.
3. **Per-slot matching (fast → slow):**
   - **Title-hash cache (`title-cache.tsv`):** 8×8 binary brightness hash of the title crop keyed by resolution.
   - **Icon template matching (`src/augment_icons.rs`):** 16×16 `sqrt(luma)` ZNCC against 74 unique augment templates (~48 µs/card, threshold ≥ 0.78 with ≥ 0.08 runner-up margin).
   - **Native Windows OCR (`Media_Ocr`):** Lazily creates 1 English OCR engine and runs native 1:1 title crops (plus stat-roll crops for Stat Anvils), matched via `strsim`.
4. **Flicker & slide-in protection:**
   - Brand-new `2/3` offers wait up to `PARTIAL_OPEN_GRACE` (3 ticks, ~75 ms) for card 3 to finish sliding in.
   - Once a slot is recognized, transient shimmer misses are ignored for `SLOT_MISS_GRACE` (8 ticks, ~260 ms) before blanking back to `?`.
   - `GATE_MISS_THRESHOLD` (40 ticks, ~1 s) prevents brief dark transitions from triggering `gate-no-match` diagnostics.

## Bundled & Runtime Data

| Path | Role |
| --- | --- |
| `data/augments.json` | Embedded patch snapshot: active augments, combo hints, champion roster, and per-champion AramHex win-rate deltas (≥ 150 games, empirical-Bayes shrinkage `games / (games + 200)`). |
| `data/builds.json` | Embedded AramHex build snapshot: champion routes, item win rates, boots, AP flags, and Weapon of Destiny pairings. |
| `data/augment-icons.bin` | Embedded 16×16 `sqrt(luma)` augment icon templates generated by `scripts/update-augment-icons.ps1`. |
| `data/item-icons.bin` | Embedded 18×18 BGRA Data Dragon item icon atlas generated by `scripts/update-item-icons.ps1`. |
| `%LOCALAPPDATA%\MinimalMayhemOverlay\data\` | Optional runtime overrides written by tray **Refresh patch data** (validated before atomic replace). |
| `%LOCALAPPDATA%\MinimalMayhemOverlay\title-cache.tsv` | Persistent resolution-keyed card title hash cache. |
| `%LOCALAPPDATA%\MinimalMayhemOverlay\diag\` | Compressed diagnostic bundles (`state.json` + JPEG screenshot/strip; max 30 folders). |
| `%LOCALAPPDATA%\MinimalMayhemOverlay\samples\` | Misread/manual card crops for OCR debugging (max 600 files). |
| `%LOCALAPPDATA%\MinimalMayhemOverlay\overlay.log` | Current session log (`overlay.prev.log` previous session, `crash.log` panics). |

## Verification

```powershell
cargo fmt --check
cargo test --locked
cargo test --locked live_download_builds_loadable_data -- --ignored --nocapture
cargo build --release --locked
```
