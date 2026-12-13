#Requires -Version 5.1
[CmdletBinding()]
param(
    [ValidatePattern('^\d{2}\.\d{1,2}$')]
    [string] $Patch
)

$ErrorActionPreference = 'Stop'
function Get-Utf8Json([string] $Uri, [int] $TimeoutSec = 30) {
    $req = [Net.HttpWebRequest]::Create($Uri)
    $req.Timeout = $TimeoutSec * 1000
    $req.ReadWriteTimeout = $TimeoutSec * 1000
    $req.AutomaticDecompression = [Net.DecompressionMethods]::GZip -bor [Net.DecompressionMethods]::Deflate
    $resp = $req.GetResponse()
    try {
        $reader = [IO.StreamReader]::new($resp.GetResponseStream(), [Text.UTF8Encoding]::new($false))
        try { $text = $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally { $resp.Dispose() }
    $text | ConvertFrom-Json
}
$folder = if ($Patch) { $Patch.Replace('.', '-') } else { 'latest' }
$url = "https://arammayhem.com/data/v1/$folder/augments.json"
$export = Get-Utf8Json $url 30
$sourcePatch = $export.meta.patch
$statsDate = $export.meta.statsDate

if ($export.schemaVersion -ne 1 -or $sourcePatch -notmatch '^\d{2}\.\d{1,2}$' -or
    ($Patch -and $Patch -ne $sourcePatch) -or $statsDate -notmatch '^\d{4}-\d{2}-\d{2}$') {
    throw "Unexpected export metadata from $url"
}

$unrated = 0
$augments = @(
    foreach ($row in ($export.rows | Sort-Object -Property augmentId)) {
        if ($row.retiredPatch) { continue }
        if ($null -eq $row.pickRate) {
            $unrated++
            continue
        }
        if ([string]::IsNullOrWhiteSpace($row.name.en) -or
            $row.rarity -cnotin @('silver', 'gold', 'prismatic') -or
            ($row.pickRate -isnot [double] -and $row.pickRate -isnot [decimal] -and
             $row.pickRate -isnot [long] -and $row.pickRate -isnot [int]) -or $row.pickRate -lt 0 -or $row.pickRate -gt 100) {
            throw "Invalid augment row in $url ($($row.augmentId))"
        }
        [ordered]@{
            id = $row.augmentId
            name = $row.name.en; rarity = $row.rarity; pick_rate = $row.pickRate
            pick_change = $row.pickRateChange; rank_change = $row.pickRateRankChange
            new_in_data = $row.presence -ceq 'new'
        }
    }
)

if (@($augments.rarity | Sort-Object -Unique).Count -ne 3) {
    throw "Export is missing at least one augment rarity: $url"
}
if ($unrated) { Write-Warning "Skipped $unrated active augment(s) with no pick rate." }

$combos = Get-Utf8Json 'https://arammayhem.com/data/v1/latest/combos.json' 30
if ($combos.schemaVersion -ne 1 -or -not $combos.rows) { throw 'Unexpected combo export' }
$active = @{}
foreach ($augment in $augments) { $active[$augment.id] = $augment.name }
$comboHints = [ordered]@{}
foreach ($combo in ($combos.rows | Sort-Object -Property comboId)) {
    if (-not $combo.championId -or $combo.types -contains 'trap' -or
        $combo.types -contains 'entertainment' -or $combo.augmentIds.Count -lt 2 -or
        @($combo.augmentIds | Where-Object { -not $active.ContainsKey($_) }).Count) { continue }
    $champion = $combo.championId.ToLowerInvariant()
    if (-not $comboHints.Contains($champion)) { $comboHints[$champion] = [ordered]@{} }
    $hints = $comboHints[$champion]
    foreach ($id in $combo.augmentIds) {
        if (-not $hints.Contains($id)) {
            $partner = $combo.augmentIds | Where-Object { $_ -ne $id } | Select-Object -First 1
            if ($partner) { $hints[$id] = $active[$partner] }
        }
    }
}

$rows = $augments | ForEach-Object { '    ' + (ConvertTo-Json -InputObject $_ -Compress) }
$hintRows = foreach ($champion in ($comboHints.Keys | Sort-Object)) {
    '    "' + $champion + '": ' + (ConvertTo-Json -InputObject $comboHints[$champion] -Compress)
}
$major, $minor = $sourcePatch.Split('.')
$dragonPatch = "$([int]$major - 10).$minor.1"
$champions = Get-Utf8Json "https://ddragon.leagueoflegends.com/cdn/$dragonPatch/data/en_US/champion.json" 30
if ($champions.version -ne $dragonPatch -or -not $champions.data) { throw 'Unexpected Data Dragon champion export' }
$championRows = foreach ($champion in ($champions.data.PSObject.Properties | Sort-Object Name)) {
    $entry = [ordered]@{ id = [int]$champion.Value.key; name = $champion.Value.name; role = $champion.Value.tags[0] }
    '    "' + $champion.Name.ToLowerInvariant() + '": ' + (ConvertTo-Json -InputObject $entry -Compress)
}
# Per-champion augment win rates from AramHex (Chinese servers, CC BY-NC 4.0). The top-5% band is
# preferred; the overall table fills in augments the band has too few games for.
$aramHexRepo = 'https://raw.githubusercontent.com/czgreat/aramhex-data/main'
$latest = Get-Utf8Json "$aramHexRepo/latest.json" 30
if ($latest.path -cnotmatch '^patches/\d{2}\.\d{1,2}/normal$' -or $latest.patch.Split('.')[1] -ne $minor) {
    throw "AramHex data ($($latest.patch)) does not match ARAM Mayhem patch $sourcePatch"
}
$aramHex = "$aramHexRepo/$($latest.path)"
function Get-AramHex([string] $Name) { Get-Utf8Json "$aramHex/$Name" 120 }
function Get-Member($Table, [string] $Key) {
    $property = $Table.PSObject.Properties[$Key]
    if ($property) { $property.Value }
}
$aramNames = Get-AramHex 'augments.json'
$hasHighBand = [bool]$latest.bands
$highHeroes = if ($hasHighBand) { Get-AramHex 'bands/high/heroes.json' } else { $null }
$highAugments = if ($hasHighBand) { Get-AramHex 'bands/high/hero_augments.json' } else { $null }
$allHeroes = Get-AramHex 'heroes.json'
$allAugments = Get-AramHex 'hero_augments.json'

# AramHex numeric IDs map to arammayhem.com IDs through their unique rarity and Chinese name.
$nameGroups = $aramNames.PSObject.Properties | Group-Object { "$($_.Value.rarity)|$($_.Value.name)" } -AsHashTable -AsString
$idMap = @{}
$claimed = @{}
foreach ($row in $export.rows) {
    if (-not $active.ContainsKey($row.augmentId) -or -not $row.name.'zh-CN') { continue }
    $matchesByName = @($nameGroups["$($row.rarity)|$($row.name.'zh-CN')"])
    if ($matchesByName.Count -ne 1 -or -not $matchesByName[0]) { continue }
    $aramId = $matchesByName[0].Name
    if ($claimed.ContainsKey($aramId)) { $idMap.Remove($aramId); continue }
    $claimed[$aramId] = $true
    $idMap[$aramId] = $row.augmentId
}

$minAugmentGames = 150
$shrinkPriorGames = 200.0
$championAugments = [ordered]@{}
$statCount = 0
foreach ($champion in ($champions.data.PSObject.Properties | Sort-Object Name)) {
    $hero = [string]$champion.Value.key
    $overall = Get-Member $allHeroes $hero
    $high = if ($highHeroes) { Get-Member $highHeroes $hero } else { $null }
    $useHigh = $high -and $high.games -ge 5000
    $baseline = if ($useHigh) { $high } else { $overall }
    if (-not $baseline -or $baseline.games -le 0) { continue }
    $highPicks = if ($useHigh -and $highAugments) { Get-Member $highAugments $hero }
    $allPicks = Get-Member $allAugments $hero
    $entries = [ordered]@{}
    foreach ($aramId in ($idMap.Keys | Sort-Object { $idMap[$_] })) {
        $stat = if ($highPicks) { Get-Member $highPicks $aramId } else { $null }
        $reference = $high
        if (-not ($stat -and $stat.games -ge $minAugmentGames)) {
            $stat = Get-Member $allPicks $aramId
            $reference = $overall
            if (-not ($overall -and $stat -and $stat.games -ge $minAugmentGames)) { continue }
        }
        # Empirical-Bayes shrinkage toward the champion's baseline stabilizes smaller samples.
        $games = [double]$stat.games
        $weight = $games / ($games + $shrinkPriorGames)
        $delta = [math]::Round(($stat.win_rate - $reference.win_rate) * 100.0 * $weight, 1)
        $entries[$idMap[$aramId]] = @($delta, [int]$stat.games)
    }
    if (-not $entries.Count) { continue }
    $statCount += $entries.Count
    $championAugments[$champion.Name.ToLowerInvariant()] = [ordered]@{
        win = [math]::Round([double]$baseline.win_rate, 4)
        augments = $entries
    }
}
if ($championAugments.Count -lt 150) { throw "Only $($championAugments.Count) champions had AramHex augment data." }
$championAugmentRows = foreach ($champion in $championAugments.Keys) {
    '    "' + $champion + '": ' + (ConvertTo-Json -InputObject $championAugments[$champion] -Compress -Depth 4)
}
$json = @"
{
  "patch": "$sourcePatch",
  "stats_date": "$statsDate",
  "augments": [
$($rows -join ",`n")
  ],
  "combo_hints": {
$($hintRows -join ",`n")
  },
  "champions": {
$($championRows -join ",`n")
  },
  "champion_augments": {
$($championAugmentRows -join ",`n")
  }
}
"@
$path = Join-Path $PSScriptRoot '../data/augments.json'
$temp = "$path.$([guid]::NewGuid()).tmp"
try {
    [IO.File]::WriteAllText($temp, ($json -replace '\r\n', "`n") + "`n", [Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $temp -Destination $path -Force
} finally {
    if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
}

Write-Output "Patch $sourcePatch ($statsDate): wrote $($augments.Count) augments and combo hints for $($comboHints.Count) champions, and $statCount per-champion augment win rates across $($championAugments.Count) champions (AramHex $($latest.patch), $($idMap.Count) matched augments)"
