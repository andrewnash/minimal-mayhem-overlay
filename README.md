# Minimal Mayhem Overlay

A native Rust overlay for ARAM Mayhem on Windows. It runs quietly in the
notification area and, when an augment offer opens, reads the card
titles (three, or four when an effect adds a choice) and displays each card's
**S–D tier**, **overall pick rate**, **pick-rate rank within its rarity**, and
the change since the previous published patch in percentage points (pp).
The rounded badges sit inside the lower part of each card. They are
click-through and hide when the offer closes or League loses focus.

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
Windows**, open the log folder, or quit. Outside a game it checks once a
second whether League is focused and otherwise sleeps. It uses no measurable
CPU and about 2 MB of private memory. The F8 shortcuts are only registered
while League is focused, so other apps keep them the rest of the time.
Launching it again while it runs just shows a notice. Output goes to
`%LOCALAPPDATA%\MinimalMayhemOverlay\overlay.log`.

**F8** (or **Ctrl+Shift+M**) rescans the cards by hand, for example after a
reroll the overlay missed. **Ctrl+Shift+F8** quits.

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

The panel rereads your items and the enemy team's items from League's loopback
endpoint every 3 seconds while League is focused. **Alt+F8** re-detects your
champion. **Ctrl+F8** hides or shows the panel and the item pairing chips.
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
endpoint while League is focused. The overlay makes no internet requests. It captures the title regions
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

Once arammayhem.com publishes the new patch export, run these commands from the
repository root using PowerShell 7 and Rust:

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
