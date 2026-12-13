# Minimal Mayhem Overlay

A lightweight native Rust overlay (~2.5 MB standalone binary, zero browser runtime) for League of Legends **ARAM Mayhem** on Windows. It sits quietly in the notification area at **0% CPU** outside League and automatically overlays click-through recommendations while you play:

- **Champ Select lite overlay:** Docked in the upper-right of the League Client while you are in Champ Select, showing your champion's **S–D** tier and ARAM Mayhem win rate, **bench champions sorted highest WR first** (highlighting bench upgrades over your current pick with `★ +X.X`), and your team's AD/AP/Tank/Support balance + average win rate.
- **Augment offers (3- or 4-card):** Shows each card's **S–D tier**, champion win rate, win-rate delta vs. your champion's baseline, and sample size — e.g. `53.5% WR (+1.8) · 25k`, with a gold **★ BEST** border on the top pick (`★ BEST · 53.5% WR (+1.8)`). When every recognized card underperforms (`< -1.0 pp` WR), a red **REROLL** banner appears above the cards. Cards without champion WR data fall back cleanly to `Global #12 · 19% pick`. Build-warping augments (Jeweled Gauntlet, escAPADe, ADAPt, Tank Engine, Dual Wield, Steel Your Heart, and similar) also display item pairing chips.
- **Stat Anvil offers:** Recognizes and grades all **24 official stat shards** (**S–D** with a gold **★ BEST** border) using your live champion, build lane, crit cap, picked build-warping augments, enemy team damage/healing/tank profile, and the rolled stat magnitude.
- **Live item build & skill panel:** A compact top-left panel (one-line pill during combat, full panel while shopping or dead — clear of League's top-right quest/augment tracker and scoreboard) that adapts in real time to the items you buy, enemy builds, picked build-warping augments, and your current level/ability ranks (`Skills: Q > W > E · Lvl up: Q`).

All overlays are click-through, stay above Borderless League without breaking its mouse-clip border, and hide immediately when an offer closes or League loses focus.

## Previews

**Augment badges**

![Three original League augment cards with compact badges above the reroll buttons](docs/screenshots/augment-overlay.png)

**Champion build panel (`Alt+F8`)**

![Item build panel with Riot item icons in the upper-right corner of Howling Abyss](docs/screenshots/champion-build.png)

These are simulated placements on game screenshots. [Augment screenshot from Hexgate](https://hexgate.app/blog/riot-third-party-apps/) · [Howling Abyss screenshot from Riot Games](https://www.leagueoflegends.com/en-gb/news/dev/dev-bringing-mayhem-to-aram/)

## Install & Run

Builds from source on Windows with Rust (MSVC or GNU toolchain) and uses Windows' built-in English (`en-US`) OCR capability as a fallback when an augment isn't already matched by icon or cache.

1. Clone the repository and build the release binary:
   ```powershell
   cargo build --release --locked
   ```
2. Install for the current user (no admin rights needed):
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts/install.ps1
   ```
   This copies the executable to `%LOCALAPPDATA%\Programs\Minimal Mayhem Overlay`, adds Desktop and Start menu shortcuts, enables **Start with Windows**, and starts the app. Pass `-NoStartup` to skip auto-start, or `-Uninstall` to remove everything.
3. Set League's window mode to **Borderless** and its text language to **English**.
4. Play ARAM Mayhem. Augment badges, Stat Anvil grades, and the build panel appear automatically. A **?** badge means a card could not be recognized confidently.

The app has no main window — it runs in the notification area (you may need to pin it from the **^** overflow). Right-click the tray icon to toggle **Start with Windows**, **Refresh patch data**, **Save diagnostic snapshot**, open the log folder, or quit. Launching a second copy notifies you and exits cleanly.

Logs live in `%LOCALAPPDATA%\MinimalMayhemOverlay\overlay.log` (previous session in `overlay.prev.log`, panics in `crash.log`).

### Command-line options

- `--startup` — silent start (used by the Windows Run key; suppresses the startup toast).
- `--champion <Key>` — override live champion detection using the Riot champion key (e.g. `--champion Lucian`, `--champion MasterYi`).
- `--check-ocr` — verify Windows English OCR is installed and ready (pipe in PowerShell, e.g. `.\minimal-mayhem-overlay.exe --check-ocr | Write-Output`).

### Shortcuts

All shortcuts are native Windows `RegisterHotKey` hotkeys registered **only while League is focused**, so other applications keep their shortcuts the rest of the time.

| Shortcut | Action |
| --- | --- |
| **F8** or **Ctrl+Shift+M** | Manually rescan the cards (e.g. after a missed reroll) |
| **Shift+F8** | Details mode: patch, stats date, pick-rate `pp` movement, and global rank change |
| **Alt+F8** | Toggle the build panel between compact and expanded, and refresh live items |
| **Ctrl+Alt+F8** | Cycle build lane override: `Auto → AD → AP → Tank` |
| **Ctrl+F8** | Show or hide the build panel and augment item pairing chips |
| **Ctrl+Shift+D** | Save a diagnostic bundle (`state.json` + compressed screenshot) to `%LOCALAPPDATA%\MinimalMayhemOverlay\diag` |
| **Ctrl+Shift+F8** | Quit |

## How recognition & grading work

### Champ Select lite overlay

When the League Client (`RCLIENT`) is focused and you enter Champ Select, the overlay reads your local League Client `lockfile` and polls `/lol-champ-select/v1/session` over loopback HTTPS (500 ms during Champ Select, 1.5 s in lobby, **0% CPU** when the client isn't focused). A click-through panel docks to the client's upper-right dead space (below the window bar, clear of the bench and your team):

- **Your pick (`YOU`):** S–D tier, ARAM Mayhem win rate, and damage profile (`AD` / `AP` / `Tank` / `Supp`), marked `★ YOU` if you already hold the best WR champion available.
- **Bench (best WR first):** Every bench champion ranked highest win rate to lowest; picks that improve on your current champion by `≥ +0.5%` WR are highlighted in gold with `★` and the WR gain (e.g. `★ 56.6% (+4.2)  Twisted Fate  (AP)`). Before anyone rerolls, teammates' win rates are shown instead.
- **Team balance footer:** Damage split + average team WR (e.g. `Team: 3 AD · 2 AP · Avg 51.4%`, flagging `(!)` when 4+ champions stack one damage type).
- **Champion tiers:** `S ≥ 53%` · `A ≥ 51%` · `B ≥ 49%` · `C ≥ 47%` · `D < 47%`.

### Fast multi-stage card recognition

When League is focused (`RiotWindowClass`), the scanner polls a tiny ~100 KB **DXGI Desktop Duplication** probe ribbon every **25 ms** (with automatic Win32 GDI fallback), skipping unchanged frames and held-`Tab` scoreboard views. When card panels appear, it copies the card strip and identifies each slot through three progressively deeper tiers:

1. **Title-hash cache (`title-cache.tsv`):** Instant lookup for cards already seen at your resolution (microseconds).
2. **Pure-Rust augment icon template matching (`data/augment-icons.bin`):** Zero-mean normalized cross-correlation (ZNCC) over bundled 16×16 `sqrt(luma)` icon templates (~48 µs/card, zero OCR calls for unique icons).
3. **Lazy native Windows OCR (`Media_Ocr`):** Loaded on demand on native 1:1 card title crops, matched via `strsim` against all active augments and all 24 official Stat Anvil shards (including rolled stat magnitudes like `+25%` / `+35`).

Per-slot miss hysteresis prevents League's white diagonal card shimmer from flashing known cards back to `?`, and a brief slide-in grace waits for all 3 cards to settle before opening the badges. When League loses focus, DXGI and OCR resources are released immediately and all threads sleep on a condition variable (**0% CPU**, < 1 MB working set idle).

### Augment tiers & verdicts

- **Per-champion win rate (primary):** Uses AramHex per-champion augment win rates (top-5% high-MMR band when available with ≥ 5,000 champion games, otherwise overall; ≥ 150 augment games with empirical-Bayes shrinkage `games / (games + 200)` toward the champion's baseline win rate). Covers ~90–95% of each champion's rollable augment pool.
  - **S:** `≥ +2.5 pp` · **A:** `≥ +1.0 pp` · **B:** `≥ -0.5 pp` · **C:** `≥ -2.0 pp` · **D:** `< -2.0 pp`
  - **★ BEST:** Highest champion win-rate delta (when positive or all cards have champion data).
  - **REROLL:** Shown in red when 2+ cards are recognized and every recognized card has `< -1.0 pp` WR delta for your champion.
- **Global pick-rate fallback:** For the few augments without champion WR data, cards are graded S–D by overall pick-rate rank within their rarity (`Global #rank · XX% pick`). Press **Shift+F8** anytime to view full global pick-rate `pp` deltas and rank movement.

### Live item builds & skill order

While League is focused, a dedicated background thread polls League's local Live Client Data API (`127.0.0.1:2999`, every **500 ms** while shopping/dead and **3 s** during combat) and repaints the top-left build panel only when build-relevant state changes:

- **Core route:** A valid, damage-lane-matched three-item route (or synthesized core when published routes only cover an off-lane build). Owned items get a green icon frame. Going off-route at 3+ items switches the header to a compact summary (e.g. `AD Crit · 100% crit · needs AS`).
- **Next:** Best next item for your build and enemy team — locks to AD or AP once you buy into a lane, respects the 100% crit cap (two crit items on Yasuo/Yone, four on other champions), prioritizes attack speed when needed, avoids late-game stacking items, and reacts to heavy AP/AD enemy comps.
- **Fits your build / Options:** Three strong alternatives excluding conflicting unique passives (Maw/Sterak's, LDR/Mortal Reminder, double Hydra, double Tear) and redundant roles (second anti-heal).
- **Enemy counter callouts:**
  - **Vs AP / Vs AD** when 3+ enemies deal mostly magic or physical damage (inferred from live enemy items first, then Mayhem damage profiles).
  - **Vs Healing / Vs Shields / Vs Tanks** (one prioritized situational row) when enemies stack healing, shields, or tanks/Heartsteel.
- **Build-warping augments:** Picking **escAPADe**, **ADAPt**, **Jeweled Gauntlet**, **Dual Wield**, **Tank Engine**, or quest augments (inferred from your click or live stats) adapts **Next** / **Options** and adds a dedicated synergy row.
- **Boots:** Best tier-2 boots until bought, adapting to Mercury's Treads or Plated Steelcaps into heavy AP/AD teams.
- **Skills:** Lane-aware ARAM skill max order (`Q > W > E`, adapting to AP vs. AD builds on dual-lane champions) across all 173 champions, plus live level-up prompts (`Lvl up: Q` / `Next: R`) from your current level and ability ranks — also shown in the compact combat pill whenever you have an unspent skill point.

The panel shows all rows while you can shop (first 45 s, while dead, or with 0 items) and collapses to a one-line pill during combat (`Next: Infinity Edge · Vs 4 AP · Alt+F8`). **Alt+F8** toggles between compact and expanded until your next death/respawn; **Ctrl+Alt+F8** overrides the lane until the next game; **Ctrl+F8** toggles the panel and item chips.

## Refresh patch data

**From the tray (no rebuild).** Right-click the tray icon and click **Refresh patch data**. The app downloads the latest statistics over HTTPS (native WinHTTP) on a background thread, validates every table, and atomically writes `augments.json` and `builds.json` to `%LOCALAPPDATA%\MinimalMayhemOverlay\data`. Changes apply immediately — even mid-game — and override the bundled data on future launches. Corrupt overrides automatically fall back to the bundled copy; delete the `data` folder to revert.

**From source.** To update the bundled snapshots before rebuilding:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/update-augments.ps1
pwsh -NoProfile -File scripts/update-builds.ps1
pwsh -NoProfile -File scripts/update-item-icons.ps1
pwsh -NoProfile -File scripts/update-augment-icons.ps1
cargo build --release --locked
```

- `update-augments.ps1` works on both Windows PowerShell 5.1+ and PowerShell 7. Pass `-Patch 26.24` to pin a specific ARAM Mayhem patch.
- `update-builds.ps1` fetches the newest AramHex patch (pass `-SourcePatch 16.24` to pin one; AramHex uses Riot's `16.x` numbering where arammayhem.com uses `26.x`).
- Run `update-item-icons.ps1` after `update-builds.ps1` to pack icons for any newly referenced items, and `update-augment-icons.ps1` when new augments are added.

### Optional per-champion match-share overlay (`champion-picks.json`)

```powershell
pwsh -NoProfile -File scripts/update-champion-picks.ps1 -Champion Lucian
```

Places an optional `champion-picks.json` beside the executable to add Chinese-server completed-match share chips and Weapon of Destiny first-item records for that champion on the matching patch. Without it, Weapon of Destiny uses the bundled build data directly.

## Architecture & Diagnostics

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the module map, threading model, capture/recognition pipeline, and data file schemas.

- **Zero background disk writes:** Clean offers and rerolls write nothing to disk. Only misread cards (throttled) or manual **Ctrl+Shift+D** save compressed diagnostic bundles (`state.json` + JPEG screenshot/strip, capped to the latest 30) under `%LOCALAPPDATA%\MinimalMayhemOverlay\diag` and crops under `%LOCALAPPDATA%\MinimalMayhemOverlay\samples` (capped to 600 files).
- **Offline by default:** Aside from League's local loopback API (`127.0.0.1:2999`), the overlay makes zero network requests unless you explicitly click **Refresh patch data**.

## Report an issue

Press **Ctrl+Shift+D** when something looks off to capture a diagnostic bundle, and include your game resolution, display scaling, League patch, and whether League was in Borderless mode in [GitHub issues](https://github.com/andrewnash/minimal-mayhem-overlay/issues).

For code changes, run `cargo fmt --check` and `cargo test --locked` on Windows.

## Credits & License

- **Augment pick rates & combos:** [arammayhem.com](https://arammayhem.com/data/) ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/))
- **Per-champion augment win rates & item builds:** [AramHex](https://github.com/czgreat/aramhex-data) ([CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/) — Chinese-server ARAM Mayhem statistics; win rates show correlation, not causation)
- **Champion & item metadata / icons:** [Riot Data Dragon](https://developer.riotgames.com/docs/lol#data-dragon) & CommunityDragon (`lol.stringtable.json`)
- **Initial OCR title-band geometry:** Informed by [Hexsight's OCR implementation](https://github.com/bard58/hexsight/blob/v0.1.2/src/ocr.rs)

The code is licensed under [Beerware, Revision 42](LICENSE). Bundled data files carry their respective CC BY 4.0 and CC BY-NC 4.0 (non-commercial) licenses above.

Minimal Mayhem Overlay is not endorsed by Riot Games and does not reflect the views or opinions of Riot Games or anyone officially involved in producing or managing Riot Games properties. Riot Games and all associated properties are trademarks or registered trademarks of Riot Games, Inc.
