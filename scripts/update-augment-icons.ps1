#Requires -Version 7.0
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Net.Http

$snapshot = Get-Content (Join-Path $PSScriptRoot '../data/augments.json') -Raw | ConvertFrom-Json
$client = [Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(30)

function Normalize-Title([string]$text) {
    ($text -replace '^Quest:\s*', '' -replace '[^a-zA-Z0-9]', '').ToLowerInvariant()
}

# Build a 16x16 box-averaged grayscale luminance template (luma * alpha / 255) from a PNG bitmap.
function Build-Template([Drawing.Bitmap]$bmp, [int]$grid = 16) {
    $w = $bmp.Width
    $h = $bmp.Height
    $rect = [Drawing.Rectangle]::new(0, 0, $w, $h)
    $data = $bmp.LockBits($rect, [Drawing.Imaging.ImageLockMode]::ReadOnly, [Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $stride = $data.Stride
        $buf = [byte[]]::new($stride * $h)
        [Runtime.InteropServices.Marshal]::Copy($data.Scan0, $buf, 0, $buf.Length)
        $out = [byte[]]::new($grid * $grid)
        for ($gy = 0; $gy -lt $grid; $gy++) {
            $y0 = [int][Math]::Floor($gy * $h / $grid)
            $y1 = [Math]::Max($y0 + 1, [int][Math]::Floor(($gy + 1) * $h / $grid))
            for ($gx = 0; $gx -lt $grid; $gx++) {
                $x0 = [int][Math]::Floor($gx * $w / $grid)
                $x1 = [Math]::Max($x0 + 1, [int][Math]::Floor(($gx + 1) * $w / $grid))
                $sum = 0.0
                $n = 0
                for ($y = $y0; $y -lt $y1; $y++) {
                    $row = $y * $stride
                    for ($x = $x0; $x -lt $x1; $x++) {
                        $at = $row + $x * 4
                        $b = $buf[$at]
                        $g = $buf[$at + 1]
                        $r = $buf[$at + 2]
                        $a = $buf[$at + 3]
                        $luma = (54.0 * $r + 183.0 * $g + 19.0 * $b) / 256.0
                        $sum += $luma * ($a / 255.0)
                        $n++
                    }
                }
                $val = [int][Math]::Round($sum / [Math]::Max(1, $n))
                $out[$gy * $grid + $gx] = [byte][Math]::Clamp($val, 0, 255)
            }
        }
        return ,$out
    } finally {
        $bmp.UnlockBits($data)
    }
}

function Normalize-Vec([byte[]]$bytes) {
    $v = [double[]]::new($bytes.Length)
    $mean = 0.0
    for ($i = 0; $i -lt $bytes.Length; $i++) {
        $s = [Math]::Sqrt([double]$bytes[$i])
        $v[$i] = $s
        $mean += $s
    }
    $mean /= $bytes.Length
    $norm = 0.0
    for ($i = 0; $i -lt $bytes.Length; $i++) {
        $d = $v[$i] - $mean
        $v[$i] = $d
        $norm += $d * $d
    }
    $norm = [Math]::Sqrt($norm)
    if ($norm -gt 1e-6) {
        for ($i = 0; $i -lt $bytes.Length; $i++) { $v[$i] /= $norm }
    }
    return ,$v
}

function Dot-Vec([double[]]$a, [double[]]$b) {
    $s = 0.0
    for ($i = 0; $i -lt $a.Length; $i++) { $s += $a[$i] * $b[$i] }
    return $s
}

try {
    $cdUrl = 'https://raw.communitydragon.org/latest/plugins/rcp-be-lol-game-data/global/default/v1/cherry-augments.json'
    $cd = $client.GetStringAsync($cdUrl).GetAwaiter().GetResult() | ConvertFrom-Json

    $byName = @{}
    foreach ($row in $cd) {
        $norm = Normalize-Title $row.nameTRA
        if (-not $norm -or -not $row.augmentLargeIconPath) { continue }
        $isAram = $row.augmentNameId -like 'ARAM_*'
        if (-not $byName.ContainsKey($norm) -or $isAram) {
            $byName[$norm] = $row
        }
    }

    # Count how many active augments share each icon file so shared/generic icons are excluded.
    $pathCounts = @{}
    $matched = [ordered]@{}
    foreach ($aug in ($snapshot.augments | Sort-Object -Property id)) {
        $hit = $byName[(Normalize-Title $aug.name)]
        if (-not $hit) { continue }
        $path = $hit.augmentLargeIconPath.ToLowerInvariant()
        $pathCounts[$path] = ($pathCounts[$path] ?? 0) + 1
        $matched[$aug.id] = $path
    }

    $candidates = @()
    $skippedShared = 0
    foreach ($id in $matched.Keys) {
        $path = $matched[$id]
        if ($pathCounts[$path] -gt 1) {
            $skippedShared++
            continue
        }
        $rel = $path -replace '^/lol-game-data/assets/', ''
        $url = "https://raw.communitydragon.org/latest/plugins/rcp-be-lol-game-data/global/default/$rel"
        try {
            $bytes = $client.GetByteArrayAsync($url).GetAwaiter().GetResult()
            $ms = [IO.MemoryStream]::new($bytes)
            try {
                $img = [Drawing.Image]::FromStream($ms)
                try {
                    $bmp = [Drawing.Bitmap]::new($img)
                    try {
                        $tpl = Build-Template $bmp 16
                        $vec = Normalize-Vec $tpl
                        $candidates += [pscustomobject]@{ Id = $id; Template = $tpl; Vec = $vec; Url = $url }
                    } finally { $bmp.Dispose() }
                } finally { $img.Dispose() }
            } finally { $ms.Dispose() }
        } catch {
            Write-Warning "Failed to download icon for ${id} (${url}): $_"
        }
    }

    # Drop any pair of distinct icon files whose sqrt-luma 16x16 templates are visually too close
    # (ZNCC >= 0.90), so Riot's reused/duplicate art safely falls back to OCR instead of swapping.
    $ambiguous = [Collections.Generic.HashSet[string]]::new()
    $maxKeptSim = 0.0
    for ($i = 0; $i -lt $candidates.Count; $i++) {
        for ($j = $i + 1; $j -lt $candidates.Count; $j++) {
            $sim = Dot-Vec $candidates[$i].Vec $candidates[$j].Vec
            if ($sim -ge 0.90) {
                [void]$ambiguous.Add($candidates[$i].Id)
                [void]$ambiguous.Add($candidates[$j].Id)
                Write-Output ("Excluded visually identical pair: {0} <-> {1} (ZNCC={2:F3})" -f $candidates[$i].Id, $candidates[$j].Id, $sim)
            }
        }
    }

    $kept = @($candidates | Where-Object { -not $ambiguous.Contains($_.Id) })
    for ($i = 0; $i -lt $kept.Count; $i++) {
        for ($j = $i + 1; $j -lt $kept.Count; $j++) {
            $sim = Dot-Vec $kept[$i].Vec $kept[$j].Vec
            if ($sim -gt $maxKeptSim) { $maxKeptSim = $sim }
        }
    }

    # Binary format: [id_len: u8][id_utf8: bytes][pixels: 256 bytes (16x16 u8 luma)]...
    $atlas = [IO.MemoryStream]::new()
    try {
        foreach ($entry in ($kept | Sort-Object -Property Id)) {
            $idBytes = [Text.Encoding]::UTF8.GetBytes($entry.Id)
            if ($idBytes.Length -gt 255) { throw "Augment id too long: $($entry.Id)" }
            $atlas.WriteByte([byte]$idBytes.Length)
            $atlas.Write($idBytes, 0, $idBytes.Length)
            $atlas.Write($entry.Template, 0, $entry.Template.Length)
        }
        $outPath = Join-Path $PSScriptRoot '../data/augment-icons.bin'
        $temp = "$outPath.$([guid]::NewGuid()).tmp"
        try {
            [IO.File]::WriteAllBytes($temp, $atlas.ToArray())
            [IO.File]::Move($temp, $outPath, $true)
        } finally {
            if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
        }
        Write-Output ("Patch {0}: packed {1} unique augment icons ({2} bytes; skipped {3} shared + {4} near-duplicate; max pairwise ZNCC={5:F3})." -f `
            $snapshot.patch, $kept.Count, $atlas.Length, $skippedShared, $ambiguous.Count, $maxKeptSim)
    } finally {
        $atlas.Dispose()
    }
} finally {
    $client.Dispose()
}
