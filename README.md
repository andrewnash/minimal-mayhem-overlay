# Minimal Mayhem Overlay

A native Rust overlay for ARAM Mayhem on Windows. It runs quietly in the
notification area and, when an augment offer opens, reads the card
titles (three, or four when an effect adds a choice) and displays each card's
**S–D tier**, **overall pick rate**, **pick-rate rank within its rarity**, and
the change since the previous published patch in percentage points (pp).
When your champion is known, each badge instead shows **that champion's own
win-rate change** with the augment (in pp versus the champion's baseline, with the
sample size), graded S–D against the champion, and the best card gets a gold
**★ BEST** border. If every recognized card loses win rate for your champion, the
header turns red and says **REROLL**. Augments that reshape a build (Jeweled
Gauntlet, Tank Engine, Steel Your Heart and similar) list the items to plan
around. When a **Stat Anvil** offer opens, it grades all 24 official stat shards
(**S–D** with a gold **★ BEST** border) using your live champion, build lane,
crit cap, picked build-warping augments (**escAPADe**, **ADAPt**, **Jeweled
Gauntlet**, **Dual Wield**, **Tank Engine**), enemy team threats, and the
rolled stat magnitude. The rounded badges sit inside the lower part of each card. They are
click-through and stay up for as long as the offer is open, and hide when it
closes or League loses focus.

## Previews

**F8 · Augment stats**

![Three original League augment cards with compact pick-rate badges above the reroll buttons](docs/screenshots/augment-overlay.png)

**Alt+F8 · Champion build**

![Item build panel with Riot item icons in the upper-right corner of Howling Abyss](docs/screenshots/champion-build.png)

These are simulated placements on game screenshots. [Augment screenshot from Hexgate](https://hexgate.app/blog/riot-third-party-apps/) · [Howling Abyss screenshot from Riot Games](https://www.leagueoflegends.com/en-gb/news/dev/dev-bringing-mayhem-to-aram/)

## Run

The current version builds from source on Windows with Rust and the Windows
build tools. The app uses Windows' English OCR capability.

1. Clone the repository and run `cargo build --release --locked`.
2. Run `powershell -ExecutionPolicy Bypass -File scripts/install.ps1`. It copies
   the exe to `%LOCALAPPDATA%\Programs\Minimal Mayhem Overlay`, adds Desktop and
   Start menu shortcuts, turns on **Start with Windows**, and starts the app.
   No admin rights needed. Add `-NoStartup` to skip auto-start, or `-Uninstall`
   to remove everything.
3. Set League's window mode to **Borderless** and its text language to **English**.
4. Play ARAM Mayhem. Badges appear by themselves when an augment offer opens.
   A **?** means a card title could not be matched confidently.

The app has no window. It sits in the notification area (you may need to
pin it from the **^** overflow). Right-click its icon to toggle **Start with
Windows**, **Refresh patch data**, **Save diagnostic snapshot**, open the log
folder, or quit. Launching it again while it runs just shows a notice. Output
goes to `%LOCALAPPDATA%\MinimalMayhemOverlay\overlay.log` (the previous session
is kept in `overlay.prev.log`, and any panic is written to `crash.log`).

### Shortcuts

All shortcuts are real Windows hotkeys registered only while League is focused,
so other apps keep them the rest of the time.

| Shortcut | Action |
| --- | --- |
| **F8** or **Ctrl+Shift+M** | Rescan the cards by hand, for example after a reroll the overlay missed |
| **Shift+F8** | Details: data patch, stats date, and global rank movement |
| **Alt+F8** | Switch the build panel between compact and expanded, and reread your items |
| **Ctrl+Alt+F8** | Cycle the build lane: Auto → AD → AP → Tank |
| **Ctrl+F8** | Show or hide the build panel and the augment item chips |
| **Ctrl+Shift+D** | Save a diagnostic bundle (`state.json` + compressed screenshot) under `%LOCALAPPDATA%\MinimalMayhemOverlay\diag` |
| **Ctrl+Shift+F8** | Quit |

### Performance

Nothing polls while you are not in a game. A Windows foreground-window event hook
tells the app when League gains or loses focus, and every shortcut is a
`RegisterHotKey` hotkey, so the UI thread sleeps in `GetMessage` and the scanner
and live-client threads sleep on a condition variable: **0% CPU** and no wakeups
outside the League window. When League loses focus the badges and build panel hide
immediately. While League is focused, the scanner uses GPU-backed two-stage **DXGI Desktop
Duplication** (reading a tiny ~100 KB probe ribbon every 25 ms and copying the
full card strip only when card panels appear, with automatic GDI fallback),
skips unchanged frames and Tab-scoreboard views, matches seen augments in
microseconds via a persistent title-hash cache (`title-cache.tsv`) and pure-Rust
**augment icon template matching** (bundled 16×16 sqrt-luminance ZNCC
templates), and lazily loads a single Windows OCR engine only when needed —
releasing DXGI and OCR memory whenever League loses focus. A separate
live-client thread polls League's loopback API every 500 ms while you can shop
(3 seconds during combat) and skips repaints whenever your build-relevant state
hasn't changed. Clean offers and rerolls write nothing to disk; only misread
cards (or a manual **Ctrl+Shift+D**) save compact diagnostic bundles under
`%LOCALAPPDATA%\MinimalMayhemOverlay\diag` (capped to the latest 30).

The overlay detects your champion from League's local Live Client Data API. To override detection,
launch with `--champion Lucian` using the Riot champion key (for example,
`MasterYi`).
Hints come from the provider's current editorial combo catalog. Historical
refreshes use the current catalog filtered to augments active in that patch.
Press **Shift+F8** for the data patch, stats date, and movement in the
provider's global pick-rate ranking since its previous snapshot.

### Item builds

While League is focused, a panel in the top-right corner shows your
champion's item build from ARAM Mayhem statistics, and it follows what you buy:

- **Core route.** A valid, damage-lane-matched three-item route (or a synthesized
  core when the published routes only cover an off-lane build). Items you own get
  a green frame. Once you go off-route at 3+ items, the header switches to a
  compact build summary (such as `AD Crit · 100% crit · needs AS`).
- **Next.** The best next item for your current build and enemy team, locking to
  AD or AP once you buy into a damage lane, respecting the 100% crit cap (two crit
  items on Yasuo and Yone, four on other champions), prioritizing attack speed if
  an auto-attack champion has none, avoiding late-game stacking items, and
  adjusting for heavy AP or AD enemy teams.
- **Fits your build / Options.** Three more strong items. Items that share a
  unique passive with one you hold (Maw and Sterak's, LDR and Mortal Reminder,
  two Hydras, two Tear items) or that repeat its job (a second anti-heal item) are
  left out.
- **Vs AP / Vs AD.** When three or more enemies deal mostly magic or mostly
  physical damage (read from each enemy's live items first, then their Mayhem
  damage profile), the best lane-appropriate magic-resist or armor items for your
  champion.
- **Boots.** The best boots until you buy some, switching to Mercury's Treads
  or Plated Steelcaps against a heavy AP or AD team.
- **Skills.** Lane-aware ARAM skill max order (`Q > W > E`, adapting to AP vs.
  AD builds for dual-lane champions) plus live next-skill-point advice
  (`Lvl up: Q` / `Next: R`) read from your current level and ability ranks —
  also surfaced in the compact combat pill whenever you have an unspent point.

- **Vs Healing / Vs Shields / Vs Tanks.** One extra callout when the enemy team
  stacks healing, shields or tanks, with the items that answer it.
- **Build-warping augments.** When you pick an augment that changes what items
  you can build (such as **escAPADe**, **ADAPt**, or **Jeweled Gauntlet** —
  detected from the card you clicked or inferred from live champion stats), the
  build panel surfaces its synergy items (e.g. Hextech Gunblade, Zhonya's
  Hourglass, and Banshee's Veil for escAPADe) in **Next** / **Options** and
  adds a dedicated row for them.

The panel rereads your items and the enemy team's items from League's loopback
endpoint every 3 seconds while League is focused. It is the full panel while you can
shop (the first 45 seconds, or while dead or you own no items) and shrinks to a
one-line pill during combat, such as `Next: Infinity Edge  ·  Vs 4 AP  ·  Alt+F8`.
**Alt+F8** flips between the two (until your next death or respawn).
**Ctrl+Alt+F8** forces the AD, AP or Tank lane when the automatic choice is wrong,
shown as `[AD]` before the header; it resets to Auto in each new game.
**Ctrl+F8** hides or shows the panel and the item pairing chips.
Champion and item names come from
[Riot Data Dragon](https://developer.riotgames.com/docs/lol#data-dragon), with
bundled Data Dragon icons. Enemy damage types are inferred from their live items
first and then from their Mayhem item-holding statistics.

[Build data: AramHex](https://github.com/czgreat/aramhex-data)
([CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/)). The
statistics come from Chinese-server ARAM Mayhem games: routes are the first
three legendaries players finished, and win rates are for players holding an
item at the end of the game. Win rates show what tends to go with winning, not
what causes it.

### Optional champion match stats

```powershell
pwsh -NoProfile -File scripts/update-champion-picks.ps1 -Champion Lucian
.\target\release\minimal-mayhem-overlay.exe
```

The script writes a small `champion-picks.json` file beside the executable.
The overlay reads it on demand and uses it when the champion and patch match.
The percentage is the share of sampled Chinese-server games with that champion
in which the augment was recorded. The pick count is the numerator. The source
tracks completed matches, so this share differs from picks divided by offers.
Unmatched augment names are omitted.

When F8 recognizes **Weapon of Destiny**, the overlay can show up to two
legendary items most often recorded first for the champion in AramHex's
published sample. Record order comes from completed games. Press **Ctrl+F8**
to toggle item pairings. They start enabled on every launch. Regenerate an
older `champion-picks.json` to add the item records. Without that file, the
card uses the bundled build data, so the suggestions are the items that
Weapon of Destiny players on your champion did best with as their first
legendary.

[Champion data: AramHex](https://github.com/czgreat/aramhex-data)
([CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/)).
The generated file contains matched counts and excludes wins and win rates.

The prototype assumes the default offer layout. It uses Windows' built-in en-US
OCR. Run `minimal-mayhem-overlay.exe --check-ocr` to check that the OCR language is
available (pipe it, as in `--check-ocr | Write-Output`, so the terminal waits
for the result). To help debug misreads, each new offer's title crops and OCR
text are saved under `%LOCALAPPDATA%\MinimalMayhemOverlay\samples`. Only the
newest 600 files are kept. Delete that folder at any time. The app waits for
Windows messages while idle. Champion and item detection read League's loopback
endpoint while League is focused. The overlay makes no internet requests unless you
choose **Refresh patch data** from the tray menu. It captures the title regions
with Win32 GDI, calls Windows OCR through the Rust `windows` crate, and matches
the recognized text to augment names with `strsim`.

## How tiers are calculated

The bundled [patch snapshot](data/augments.json) groups augments by rarity and splits each
group into five bands by overall pick-rate rank. These badges measure pick
popularity across champions. They use a separate grading formula from OP.GG.

[Data: arammayhem.com](https://arammayhem.com/data/) ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)).
The bundled snapshot retains the English name, rarity, and pick rate from each
active augment row with a published pick rate.

## Refresh patch data

**From the tray (no rebuild).** Right-click the tray icon and choose **Refresh patch
data**. The app downloads the latest ARAM Mayhem statistics over HTTPS in the
background, validates them, and writes `augments.json` and `builds.json` to
`%LOCALAPPDATA%\MinimalMayhemOverlay\data`. The new data is applied immediately, even
mid-game, and a notification reports the patch and counts (or the error; nothing is
written unless every download validated). Those files override the bundled data on
every launch, and a corrupt override falls back to the bundled copy. Delete the
`data` folder to return to the bundled snapshot.

**From source.** Once arammayhem.com publishes the new patch export, run these
commands from the repository root using PowerShell 7 and Rust:

```powershell
pwsh -NoProfile -File scripts/update-augments.ps1
pwsh -NoProfile -File scripts/update-builds.ps1
pwsh -NoProfile -File scripts/update-item-icons.ps1
cargo build --release --locked
```

`update-builds.ps1` reads the newest AramHex patch. Pass `-SourcePatch 16.23`
to pick one (AramHex numbers patches 16.x where arammayhem.com uses 26.x).
Run the icon script after it, since it packs the icons for every item the
build data names.

Pass `-Patch 26.22` to select a specific patch and confirm the reported patch
and stats date before sharing the rebuilt executable. The script replaces the
bundled snapshot only after validating the export. The app embeds the snapshot
at build time and grades it offline.

Initial title band and card spacing informed by [Hexsight's OCR implementation](https://github.com/bard58/hexsight/blob/v0.1.2/src/ocr.rs).

## Report an issue

When reporting an OCR or placement issue, include the game resolution, display
scaling, League patch, and whether the game was in Borderless mode. Run
`minimal-mayhem-overlay.exe --check-ocr` to check the OCR engine. For code
changes, run `cargo fmt --check` and `cargo test --locked` on Windows.
[GitHub issues](https://github.com/andrewnash/minimal-mayhem-overlay/issues)

## License

The code is licensed under [Beerware, Revision 42](LICENSE). The bundled
augment data is licensed separately under CC BY 4.0, and the bundled build data
under CC BY-NC 4.0 (non-commercial use only), as credited above.

Minimal Mayhem Overlay is not endorsed by Riot Games and does not reflect
the views or opinions of Riot Games or anyone officially involved in
producing or managing Riot Games properties. Riot Games and all associated
properties are trademarks or registered trademarks of Riot Games, Inc.
