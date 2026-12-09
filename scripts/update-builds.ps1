#Requires -Version 7.0
<#
Writes data/builds.json: per-champion ARAM Mayhem item statistics from AramHex (Chinese servers,
CC BY-NC 4.0) with English item names from arammayhem.com and Data Dragon. The overlay uses it to
pick a core route, the next item, and options that follow what you have already bought.
#>
[CmdletBinding()]
param(
    [ValidatePattern('^\d{2}\.\d{1,2}$')]
    [string] $SourcePatch
)

$ErrorActionPreference = 'Stop'
$repo = 'https://raw.githubusercontent.com/czgreat/aramhex-data/main'
$latest = Invoke-RestMethod "$repo/latest.json" -TimeoutSec 30
$path = if ($SourcePatch) { "patches/$SourcePatch/normal" } else { $latest.path }
$base = "$repo/$path"
$meta = Invoke-RestMethod "$base/meta.json" -TimeoutSec 30
if ($meta.schema_version -ne 1 -or $meta.mode -ne 'normal' -or $meta.patch -notmatch '^\d{2}\.\d{1,2}$' -or
    ($SourcePatch -and $meta.patch -ne $SourcePatch)) {
    throw "Unexpected AramHex metadata at $base"
}
foreach ($file in 'core_builds.json', 'hero_items.json', 'hero_item_holdings.json',
    'equipment_heroes.json', 'equipment_recommendation_heroes.json') {
    if (-not $meta.files.PSObject.Properties[$file]) { throw "AramHex $($meta.patch) has no $file" }
}

function Get-Table([string] $Name) { Invoke-RestMethod "$base/$Name" -TimeoutSec 120 }
$routes = Get-Table 'core_builds.json'
$recommended = Get-Table 'hero_items.json'
$holdings = Get-Table 'hero_item_holdings.json'
$holders = Get-Table 'equipment_heroes.json'
$recommendedHolders = Get-Table 'equipment_recommendation_heroes.json'
$weaponTable = if ($meta.files.PSObject.Properties['hero_augment_items.json']) { Get-Table 'hero_augment_items.json' }

$dragonPatch = "$($meta.patch).1"
$dragon = "https://ddragon.leagueoflegends.com/cdn/$dragonPatch/data/en_US"
$dragonItems = (Invoke-RestMethod "$dragon/item.json" -TimeoutSec 30).data
$dragonChampions = (Invoke-RestMethod "$dragon/champion.json" -TimeoutSec 30).data
$catalog = Invoke-RestMethod 'https://arammayhem.com/data/v1/latest/items.json' -TimeoutSec 30
$catalogRows = @{}
foreach ($row in $catalog.rows) { if ($row.gameItemId -and $row.name.en) { $catalogRows[[string]$row.gameItemId] = $row } }

# Mayhem reports some items under six-digit mode IDs (123430 is Rite of Ruin, 3430). The overlay
# folds both forms to the last four digits, so the bundle uses that key too.
function Get-Key([string] $Id) { [string]([int]$Id % 10000) }
$items = [ordered]@{}
function Add-Item([string] $Id) {
    $key = Get-Key $Id
    if ($items.Contains($key)) { return $key }
    $row = $catalogRows[$Id] ?? $catalogRows[$key]
    $dragonItem = $dragonItems.PSObject.Properties[$Id].Value ?? $dragonItems.PSObject.Properties[$key].Value
    $name = $row.name.en ?? $dragonItem.name
    if (-not $name) { return $null }
    $items[$key] = [ordered]@{ name = $name; tags = @($dragonItem.tags | Where-Object { $_ }) }
    $key
}

function Get-Stats($Table, [string] $Hero, [double] $Games, [double] $MinimumShare, [scriptblock] $Keep) {
    $rows = $Table.PSObject.Properties[$Hero].Value
    if (-not $rows) { return @() }
    # A typed list keeps a single [item, games, win] row from being unrolled into three numbers.
    $list = [Collections.Generic.List[object]]::new()
    foreach ($entry in $rows.PSObject.Properties) {
        $stats = $entry.Value
        if ($stats.low_sample -or $stats.games -lt $Games * $MinimumShare -or -not (& $Keep $entry.Name)) { continue }
        $key = Add-Item $entry.Name
        if ($key) { $list.Add([object[]]@([int]$key, [int]$stats.games, [math]::Round([double]$stats.win_rate, 4))) }
    }
    $list.Sort([Comparison[object]] { param($a, $b) $b[1].CompareTo($a[1]) })
    , $list
}

$isBoots = { param($id) $catalogRows[$id].category -ceq 'boots_tier2' }
$isLegendary = { param($id) $true }
$champions = [ordered]@{}
foreach ($champion in ($dragonChampions.PSObject.Properties | Sort-Object Name)) {
    $hero = [string]$champion.Value.key
    $sample = $recommendedHolders.PSObject.Properties[$hero].Value
    $routeRows = $routes.PSObject.Properties[$hero].Value
    if (-not $sample -or $sample.games -le 0 -or -not $routeRows) {
        Write-Warning "No AramHex build sample for $($champion.Name)"
        continue
    }
    $itemStats = Get-Stats $recommended $hero $sample.games 0.01 $isLegendary
    $apGames = 0L; $adGames = 0L
    foreach ($row in $itemStats) {
        $tags = $items[[string]$row[0]].tags
        $isAp = ($tags -contains 'SpellDamage') -and -not ($tags -contains 'Damage')
        $isAd = ($tags -contains 'Damage') -and -not ($tags -contains 'SpellDamage')
        if ($isAp) { $apGames += $row[1] } elseif ($isAd) { $adGames += $row[1] }
    }
    $entry = [ordered]@{
        games = [int]$sample.games
        win = [math]::Round([double]$sample.win_rate, 4)
        ap = if ($apGames + $adGames -gt 0) { $apGames -gt $adGames } else { $champion.Value.info.magic -gt $champion.Value.info.attack }
        routes = @(foreach ($route in $routeRows) {
            $keys = @($route.items | ForEach-Object { Add-Item $_ })
            if ($keys.Count -ne 3 -or $keys -contains $null) { throw "Unknown item in $($champion.Name) route" }
            [ordered]@{ items = @($keys | ForEach-Object { [int]$_ }); games = [int]$route.games; win = [math]::Round([double]$route.win, 4) }
        })
        items = $itemStats
    }
    $bootGames = $holders.PSObject.Properties[$hero].Value.games
    $boots = Get-Stats $holdings $hero $bootGames 0.03 $isBoots
    if ($boots.Count) {
        $entry.boots = $boots
        $entry.boot_games = [int]$bootGames
    }
    $weapon = $weaponTable.PSObject.Properties[$hero].Value.'3081'.items
    $weaponKeys = @($weapon | Where-Object { -not $_.low_sample } | Select-Object -First 2 | ForEach-Object { Add-Item ([string]$_.item) } |
        Where-Object { $_ } | ForEach-Object { [int]$_ })
    if ($weaponKeys) { $entry.weapon = $weaponKeys }
    $champions[$champion.Name.ToLowerInvariant()] = $entry
}
if ($champions.Count -lt 150) { throw "Only $($champions.Count) champions had AramHex build data." }

$itemRows = foreach ($key in ($items.Keys | Sort-Object { [int]$_ })) {
    '    "' + $key + '": ' + (ConvertTo-Json -InputObject $items[$key] -Compress)
}
$championRows = foreach ($key in $champions.Keys) {
    '    "' + $key + '": ' + (ConvertTo-Json -InputObject $champions[$key] -Compress -Depth 5)
}
$json = @"
{
  "source_patch": "$($meta.patch)",
  "snapshot": "$(([datetimeoffset]$meta.snapshot_at).ToString('yyyy-MM-dd'))",
  "games": $([long]($meta.matches.valid ?? $meta.matches)),
  "attribution": "ARAM Mayhem statistics (https://github.com/czgreat/aramhex-data), CC BY-NC 4.0 (https://creativecommons.org/licenses/by-nc/4.0/)",
  "items": {
$($itemRows -join ",`n")
  },
  "champions": {
$($championRows -join ",`n")
  }
}
"@
$out = Join-Path $PSScriptRoot '../data/builds.json'
$temp = "$out.$([guid]::NewGuid()).tmp"
try {
    [IO.File]::WriteAllText($temp, ($json -replace '\r\n', "`n") + "`n")
    [IO.File]::Move($temp, $out, $true)
} finally {
    if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
}
Write-Output "AramHex $($meta.patch) ($($meta.snapshot_at)): wrote builds for $($champions.Count) champions and $($items.Count) items."
