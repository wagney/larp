<#
  contact-sheet.ps1 - stitches periodic auto-run captures into a single JPEG contact sheet
  (Porto task M26; adapted from moesuito-dev/victory-native tools/measure/folha.ps1 at commit
  de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Picks up to -Count evenly spaced captures from "<Prefix>-t*.png" (falling back to
  "<Prefix>-[0-9]*.png" if no periodic captures exist), skips the first -Skip captures when enough
  remain, and draws them in a grid with -Cols columns and -TileWidth width per tile.

  Usage:
    pwsh -NoProfile -File tools/measure/contact-sheet.ps1 -Prefix "<logs>\shots\run" -Out "<logs>\shots\run-sheet.jpg"
#>
param(
    [Parameter(Mandatory)][string]$Prefix,
    [Parameter(Mandatory)][string]$Out,
    [int]$Count = 6,
    [int]$Cols = 3,
    [int]$TileWidth = 960,
    [int]$Skip = 0,
    # Optional crop before scaling: "x,y,w,h" as fractions of the image (e.g. "0.25,0.2,0.5,0.6")
    [string]$Crop = ''
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$dir = Split-Path -Parent $Prefix
$leaf = Split-Path -Leaf $Prefix
$all = @(Get-ChildItem -LiteralPath $dir -Filter "$leaf-t*.png" -ErrorAction SilentlyContinue | Sort-Object Name)
if ($all.Count -eq 0) {
    $all = @(Get-ChildItem -LiteralPath $dir -Filter "$leaf-*.png" -ErrorAction SilentlyContinue |
        Where-Object { $_.BaseName -match ('^' + [regex]::Escape($leaf) + '-(?:\d+|s\d+)$') } | Sort-Object Name)
}
if ($all.Count -eq 0) { throw "no captures found matching $Prefix-t*.png (or $Prefix-*.png)" }

$pool = if ($Skip -gt 0 -and $all.Count -gt ($Skip + $Count)) { $all[$Skip..($all.Count - 1)] } else { $all }
$targetCount = [Math]::Min($Count, $pool.Count)
$pick = @()
for ($i = 0; $i -lt $targetCount; $i++) {
    $idx = if ($targetCount -eq 1) { 0 } else { [int][Math]::Floor($i * ($pool.Count - 1) / ($targetCount - 1)) }
    $pick += $pool[$idx]
}

$first = [System.Drawing.Image]::FromFile($pick[0].FullName)
$sw = $first.Width; $sh = $first.Height; $first.Dispose()
$cx = 0; $cy = 0; $cw = $sw; $ch = $sh
if ($Crop) {
    $c = $Crop.Split(',') | ForEach-Object { [double]::Parse($_, [Globalization.CultureInfo]::InvariantCulture) }
    $cx = [int]($sw * $c[0]); $cy = [int]($sh * $c[1]); $cw = [int]($sw * $c[2]); $ch = [int]($sh * $c[3])
}
$tw = $TileWidth
$th = [int][Math]::Max(1, [Math]::Round($TileWidth * $ch / [double]$cw))
$colsUsed = [Math]::Min($Cols, $pick.Count)
$rows = [int][Math]::Ceiling($pick.Count / [double]$colsUsed)
$outDir = Split-Path -Parent $Out
if ($outDir -and -not (Test-Path -LiteralPath $outDir)) {
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}

$sheet = New-Object System.Drawing.Bitmap ($tw * $colsUsed), ($th * $rows)
$g = [System.Drawing.Graphics]::FromImage($sheet)
$g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
$font = New-Object System.Drawing.Font 'Consolas', 14
try {
    for ($i = 0; $i -lt $pick.Count; $i++) {
        $img = [System.Drawing.Image]::FromFile($pick[$i].FullName)
        try {
            $dx = ($i % $colsUsed) * $tw; $dy = [int][Math]::Floor($i / $colsUsed) * $th
            $g.DrawImage($img, (New-Object System.Drawing.Rectangle $dx, $dy, $tw, $th),
                (New-Object System.Drawing.Rectangle $cx, $cy, $cw, $ch), [System.Drawing.GraphicsUnit]::Pixel)
            $g.DrawString($pick[$i].BaseName, $font, [System.Drawing.Brushes]::Yellow, ($dx + 6), ($dy + $th - 28))
        } finally { $img.Dispose() }
    }
    $enc = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object MimeType -eq 'image/jpeg'
    $ep = New-Object System.Drawing.Imaging.EncoderParameters 1
    $ep.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter ([System.Drawing.Imaging.Encoder]::Quality), 88L
    $sheet.Save($Out, $enc, $ep)
} finally {
    $font.Dispose(); $g.Dispose(); $sheet.Dispose()
}
"sheet: $Out ($($pick.Count) of $($all.Count) captures; source ${sw}x${sh})"
$pick | ForEach-Object { "  " + $_.Name }
