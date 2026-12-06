<#
  SceneSteps.ps1 - measurement scene catalogue loader, step grammar, and screen checkpoints
  (Porto tasks M9 and M26; adapted from moesuito-dev/victory-native tools/measure/SceneSteps.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Dot-sourced by auto-run.ps1 and test-harness.ps1; nothing here sends keys or touches the game.
  Includes Shift (VK_LSHIFT 0xA0 / scan 0x2A, plus LShift/RShift) for larp's start-screen load key
  (porto#604 item 3; larp's gameinput::host::keys intentionally omits generic 0x10..=0x12 and polls
  left/right VKs 0xA0/0xA1) and parses both larp_gpu::host and victory_gpu::host draw-count lines.
#>

$script:SceneKeys = @{}
$letters = 'QWERTYUIOP', 'ASDFGHJKL', 'ZXCVBNM'
$letterScan = @(0x10, 0x1E, 0x2C)
for ($row = 0; $row -lt 3; $row++) {
    for ($i = 0; $i -lt $letters[$row].Length; $i++) {
        $ch = $letters[$row][$i]
        $script:SceneKeys["$ch"] = @{ Vk = [byte][char]$ch; Scan = [byte]($letterScan[$row] + $i); Ext = $false }
    }
}
foreach ($d in 1..9) { $script:SceneKeys["$d"] = @{ Vk = [byte](0x30 + $d); Scan = [byte](0x01 + $d); Ext = $false } }
$script:SceneKeys['0'] = @{ Vk = [byte]0x30; Scan = [byte]0x0B; Ext = $false }
foreach ($f in 1..10) { $script:SceneKeys["F$f"] = @{ Vk = [byte](0x6F + $f); Scan = [byte](0x3A + $f); Ext = $false } }
$script:SceneKeys['F11'] = @{ Vk = [byte]0x7A; Scan = [byte]0x57; Ext = $false }
$script:SceneKeys['F12'] = @{ Vk = [byte]0x7B; Scan = [byte]0x58; Ext = $false }
$script:SceneKeys['ENTER'] = @{ Vk = [byte]0x0D; Scan = [byte]0x1C; Ext = $false }
$script:SceneKeys['SHIFT'] = @{ Vk = [byte]0xA0; Scan = [byte]0x2A; Ext = $false }
$script:SceneKeys['LSHIFT'] = @{ Vk = [byte]0xA0; Scan = [byte]0x2A; Ext = $false }
$script:SceneKeys['RSHIFT'] = @{ Vk = [byte]0xA1; Scan = [byte]0x36; Ext = $false }
$script:SceneKeys['ESC'] = @{ Vk = [byte]0x1B; Scan = [byte]0x01; Ext = $false }
$script:SceneKeys['TAB'] = @{ Vk = [byte]0x09; Scan = [byte]0x0F; Ext = $false }
$script:SceneKeys['BACKSPACE'] = @{ Vk = [byte]0x08; Scan = [byte]0x0E; Ext = $false }
$script:SceneKeys['SPACE'] = @{ Vk = [byte]0x20; Scan = [byte]0x39; Ext = $false }
$script:SceneKeys['UP'] = @{ Vk = [byte]0x26; Scan = [byte]0x48; Ext = $true }
$script:SceneKeys['DOWN'] = @{ Vk = [byte]0x28; Scan = [byte]0x50; Ext = $true }
$script:SceneKeys['LEFT'] = @{ Vk = [byte]0x25; Scan = [byte]0x4B; Ext = $true }
$script:SceneKeys['RIGHT'] = @{ Vk = [byte]0x27; Scan = [byte]0x4D; Ext = $true }

function Get-SceneKey([string]$name) {
    $k = "$name".Trim().ToUpperInvariant()
    if (-not $script:SceneKeys.ContainsKey($k)) {
        throw "unknown key '$name' (letters, digits, Shift, LShift, RShift, Enter, Esc, Tab, Backspace, Space, Up/Down/Left/Right, F1-F12)"
    }
    $v = $script:SceneKeys[$k]
    [pscustomobject]@{ Name = $k; Vk = $v.Vk; Scan = $v.Scan; Ext = $v.Ext }
}

function ConvertFrom-SceneSteps([string]$text) {
    $out = New-Object System.Collections.Generic.List[object]
    if (-not "$text".Trim()) { return , $out.ToArray() }
    $measures = 0
    foreach ($raw in ($text -split ';')) {
        $s = $raw.Trim()
        if (-not $s) { continue }
        if ($s -match '^(?i)measure$') { $measures++; $out.Add([pscustomobject]@{ Op = 'measure' }); continue }
        if ($s -match '^(?i)shot$') { $out.Add([pscustomobject]@{ Op = 'shot' }); continue }
        if ($s -match '^(?i)end$') { $out.Add([pscustomobject]@{ Op = 'end' }); continue }
        if ($s -match '^(?i)seek\s+([A-Za-z0-9_-]+)\s+([A-Za-z0-9]+)(:([0-9]+))?\s+([0-9]+)$') {
            $ms = if ($Matches[4]) { [int]$Matches[4] } else { 200 }; $n = [int]$Matches[5]
            if ($ms -lt 20 -or $ms -gt 10000) { throw "step '$s': a tap lasts 20-10000 ms" }
            if ($n -lt 1 -or $n -gt 20) { throw "step '$s': 1-20 taps" }
            $out.Add([pscustomobject]@{ Op = 'seek'; Check = $Matches[1]; Key = (Get-SceneKey $Matches[2]); Ms = $ms; Count = $n }); continue
        }
        if ($s -match '^(?i)expect\s+([A-Za-z0-9_-]+)(\s+([0-9]+))?$') {
            $out.Add([pscustomobject]@{ Op = 'expect'; Check = $Matches[1]; Sec = $(if ($Matches[3]) { [int]$Matches[3] } else { 10 }) }); continue
        }
        if ($s -match '^(?i)wait\s+([0-9]+(\.[0-9]+)?)$') {
            $out.Add([pscustomobject]@{ Op = 'wait'; Sec = [double]::Parse($Matches[1], [cultureinfo]::InvariantCulture) }); continue
        }
        if ($s -match '^(?i)(hold|release)\s+(\S+)$') { $out.Add([pscustomobject]@{ Op = $Matches[1].ToLowerInvariant(); Key = (Get-SceneKey $Matches[2]) }); continue }
        if ($s -match '^([A-Za-z0-9]+)(:([0-9]+))?(\*([0-9]+))?$') {
            $ms = if ($Matches[3]) { [int]$Matches[3] } else { 200 }
            $n = if ($Matches[5]) { [int]$Matches[5] } else { 1 }
            if ($ms -lt 20 -or $ms -gt 10000) { throw "step '$s': a tap lasts 20-10000 ms" }
            if ($n -lt 1 -or $n -gt 50) { throw "step '$s': 1-50 taps" }
            $out.Add([pscustomobject]@{ Op = 'tap'; Key = (Get-SceneKey $Matches[1]); Ms = $ms; Count = $n }); continue
        }
        throw "step '$s' not understood (a key, Key:ms, Key*n, hold/release Key, wait s, shot, expect check [s], measure, end)"
    }
    if ($measures -gt 1) { throw "'measure' appears $measures times; at most once" }
    return , $out.ToArray()
}

function Split-SceneSteps([object[]]$steps) {
    $before = @(); $inside = @(); $seen = $false
    foreach ($s in $steps) {
        if ($s.Op -eq 'measure') { $seen = $true; continue }
        if ($seen) { $inside += $s } else { $before += $s }
    }
    [pscustomobject]@{ Before = $before; Inside = $inside; HasMarker = $seen }
}

function Measure-SceneSteps([object[]]$steps) {
    $t = 0.0
    foreach ($s in $steps) {
        switch ($s.Op) {
            'tap' { $t += $s.Count * ($s.Ms / 1000.0) + ($s.Count - 1) * 0.6 + 0.3 }
            'wait' { $t += $s.Sec }
            'shot' { $t += 1 }
            'expect' { $t += 2 }
            'seek' { $t += 2 }
        }
    }
    $t
}

# Read scenes.ps1 as pure constant data (SafeGetValue); nothing inside executes.
function Read-SceneCatalogue([string]$Path = '') {
    if (-not $Path) { $Path = Join-Path $PSScriptRoot 'scenes.ps1' }
    $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$null, [ref]$errs)
    if ($errs.Count) { throw "scene catalogue ${Path}: $($errs[0].Message)" }
    $h = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.HashtableAst] }, $false)
    if (-not $h) { throw "scene catalogue ${Path}: no hashtable" }
    $h.SafeGetValue()
}

function Get-Scene([string]$Name, [string]$Path = '') {
    $all = Read-SceneCatalogue $Path
    if (-not $all.ContainsKey($Name)) { throw "unknown scene '$Name' (scenes.ps1 has: $(($all.Keys | Sort-Object) -join ', '))" }
    if ($all.ContainsKey($Name) -and $all[$Name].ContainsKey('Alias')) {
        $target = $all[$Name].Alias
        if (-not $all.ContainsKey($target) -or $all[$target].ContainsKey('Alias')) { throw "scene '$Name' is an alias of '$target', which is not a scene" }
        $real = Get-Scene -Name $target -Path $Path; $real.AliasOf = $target; $real.Name = $Name; return $real
    }
    $s = @{ Name = $Name; Save = 'street'; HoldKey = ''; Steps = ''; BootSteps = ''; Reload = ''; DrawMark = $null; Manual = $false; Console = 'series-x'; SaveDigest = ''; SettleSec = 30; MeasureSec = 300; ShotEverySec = 15
        SceneDraws = 300; LoadTimeoutSec = 300; Valid = ''; Protocol = '' }
    foreach ($k in $all[$Name].Keys) { $s[$k] = $all[$Name][$k] }
    if ($s.HoldKey) { [void](Get-SceneKey $s.HoldKey) }
    if (-not $s.Checks) { $s.Checks = @{} }
    $bootList = ConvertFrom-SceneSteps $s.BootSteps; $stepList = ConvertFrom-SceneSteps $s.Steps; $reloadList = ConvertFrom-SceneSteps $s.Reload
    foreach ($st in @($bootList) + @($stepList) + @($reloadList)) {
        if (($st.Op -in @('expect', 'seek')) -and -not $s.Checks.ContainsKey($st.Check)) { throw "scene '$Name': the step 'expect $($st.Check)' has no check of that name in Checks" }
        if ($st.Op -eq 'end') { throw "scene '$Name': 'end' is for the interactive mode, not a scene's steps" }
    }
    if (@($bootList | Where-Object { $_.Op -in 'measure', 'hold' }).Count) { throw "scene '$Name': BootSteps take no 'measure' or 'hold'" }
    if (@($reloadList | Where-Object { $_.Op -in 'measure', 'hold' }).Count) { throw "scene '$Name': Reload takes no 'measure' or 'hold'" }
    if ($s.DrawMark) {
        foreach ($k in 'Draws', 'HoldSec', 'TimeoutSec', 'Tries') { if (-not $s.DrawMark.ContainsKey($k) -or [double]$s.DrawMark[$k] -le 0) { throw "scene '$Name': DrawMark needs $k above 0" } }
        if ([int]$s.DrawMark.Tries -gt 1 -and -not $reloadList.Count) { throw "scene '$Name': DrawMark with more than one try needs Reload steps" }
    }
    if ($s.InScene -and -not $s.Checks.ContainsKey($s.InScene)) { throw "scene '$Name': InScene '$($s.InScene)' is not in Checks" }
    $s
}

function Resolve-SceneSave([hashtable]$Scene, [string]$RestoreSave, [string]$ScenesDir) {
    if ($Scene.Save -eq 'street') {
        if (-not $RestoreSave) { throw "scene '$($Scene.Name)' starts from the street save: set RestoreSave in harness.psd1 or pass -RestoreSave" }
        return $RestoreSave
    }
    if (-not $ScenesDir) { throw "scene '$($Scene.Name)' needs its save folder: set ScenesDir in harness.psd1 (the folder that holds one save folder per scene)" }
    $p = Join-Path $ScenesDir $Scene.Save
    if (-not (Test-Path -LiteralPath (Join-Path $p 'saves'))) { throw "scene '$($Scene.Name)': no save at $p\saves (starting point not prepared yet; see tools/measure/README.md)" }
    $p
}

function Resolve-SceneLabel([string]$RealScene, [string]$Console, [string]$Label) {
    $own = "scene-$RealScene" + $(if ($Console -eq 'series-x') { '-series-x' } else { '' })
    if ($Label -and $Label -ne $own) {
        throw "-Label '$Label' would replace the scene label '$own', and the scene readers would drop the row: put the tag in -Note instead"
    }
    $own
}

function Get-RegionStats($Bitmap, [hashtable]$Region) {
    $w = $Bitmap.Width; $h = $Bitmap.Height
    $vals = New-Object System.Collections.Generic.List[double]
    for ($gy = 0; $gy -lt 9; $gy++) {
        for ($gx = 0; $gx -lt 16; $gx++) {
            $px = [int][Math]::Min($w - 1, ($Region.X + ($gx + 0.5) * $Region.W / 16) * $w)
            $py = [int][Math]::Min($h - 1, ($Region.Y + ($gy + 0.5) * $Region.H / 9) * $h)
            $c = $Bitmap.GetPixel($px, $py)
            $vals.Add(0.299 * $c.R + 0.587 * $c.G + 0.114 * $c.B)
        }
    }
    $mean = ($vals | Measure-Object -Average).Average
    $var = 0.0; foreach ($v in $vals) { $var += ($v - $mean) * ($v - $mean) }
    [pscustomobject]@{ Mean = $mean; Std = [Math]::Sqrt($var / $vals.Count) }
}

function Test-SceneCheck($Image, [hashtable]$Check, [int]$Draws = -1) {
    Add-Type -AssemblyName System.Drawing
    $own = $false
    if ($Image -is [string]) { $Image = [System.Drawing.Bitmap]::FromFile($Image); $own = $true }
    try {
        $ok = $true; $parts = @()
        $i = 0
        foreach ($r in @($Check.Regions)) {
            if (-not $r) { continue }
            $st = Get-RegionStats $Image $r
            $pass = $true
            if ($r.ContainsKey('LumaMin') -and $st.Mean -lt $r.LumaMin) { $pass = $false }
            if ($r.ContainsKey('LumaMax') -and $st.Mean -gt $r.LumaMax) { $pass = $false }
            if ($r.ContainsKey('StdMin') -and $st.Std -lt $r.StdMin) { $pass = $false }
            if ($r.ContainsKey('StdMax') -and $st.Std -gt $r.StdMax) { $pass = $false }
            if (-not $pass) { $ok = $false }
            $parts += ('r{0} luma {1:N0} sd {2:N0}{3}' -f $i, $st.Mean, $st.Std, $(if ($pass) { '' } else { ' (out)' }))
            $i++
        }
        if ($Check.ContainsKey('DrawsMin') -or $Check.ContainsKey('DrawsMax')) {
            $dpass = $Draws -ge 0 -and (-not $Check.ContainsKey('DrawsMin') -or $Draws -ge $Check.DrawsMin) -and (-not $Check.ContainsKey('DrawsMax') -or $Draws -le $Check.DrawsMax)
            if (-not $dpass) { $ok = $false }
            $parts += ('draws {0}{1}' -f $Draws, $(if ($dpass) { '' } else { ' (out)' }))
        }
        [pscustomobject]@{ Ok = $ok; Detail = ($parts -join '; ') }
    } finally { if ($own) { $Image.Dispose() } }
}

function Wait-SceneExpect([hashtable]$Check, [scriptblock]$Grab, [scriptblock]$Draws, [double]$Sec = 10, [scriptblock]$Sleep = { Start-Sleep -Seconds 2 }) {
    $until = (Get-Date).AddSeconds($Sec); $tries = 0; $r = $null
    do {
        $tries++
        $img = & $Grab
        if (-not $img) { $r = [pscustomobject]@{ Ok = $false; Detail = 'no capture' } }
        else { try { $r = Test-SceneCheck $img $Check ([int](& $Draws)) } finally { if ($img -is [System.IDisposable]) { $img.Dispose() } } }
        if ($r.Ok) { break }
        & $Sleep
    } while ((Get-Date) -lt $until)
    [pscustomobject]@{ Ok = $r.Ok; Detail = $r.Detail; Tries = $tries }
}

function Invoke-SceneSeek([hashtable]$Check, [scriptblock]$Grab, [scriptblock]$Draws, [scriptblock]$Tap, [int]$Count, [scriptblock]$Settle = { Start-Sleep -Seconds 6 }) {
    for ($i = 0; $i -le $Count; $i++) {
        $r = Wait-SceneExpect $Check $Grab $Draws 0 { }
        if ($r.Ok) { return [pscustomobject]@{ Ok = $true; Detail = $r.Detail; Taps = $i } }
        if ($i -eq $Count) { break }
        & $Tap
        & $Settle
    }
    [pscustomobject]@{ Ok = $false; Detail = $r.Detail; Taps = $Count }
}

function Invoke-SceneBackout([hashtable]$InScene, [scriptblock]$Grab, [scriptblock]$Draws, [scriptblock]$Back, [int]$Max = 3, [scriptblock]$Sleep = { Start-Sleep -Seconds 2 }) {
    for ($i = 0; $i -le $Max; $i++) {
        $r = Wait-SceneExpect $InScene $Grab $Draws 0 { }
        if ($r.Ok) { return [pscustomobject]@{ Ok = $true; Detail = $r.Detail; Tries = $i } }
        if ($i -eq $Max) { break }
        & $Back
        & $Sleep
    }
    [pscustomobject]@{ Ok = $false; Detail = $r.Detail; Tries = $Max }
}

function Invoke-SceneDry([hashtable]$Scene, [scriptblock]$Grab, [scriptblock]$DrawsFor = { 1000 }) {
    $trace = New-Object System.Collections.Generic.List[string]
    $bootList = ConvertFrom-SceneSteps "$($Scene.BootSteps)"; $stepList = ConvertFrom-SceneSteps $Scene.Steps
    $bootAndSteps = @($bootList) + @($stepList)
    foreach ($s in $bootAndSteps) {
        switch ($s.Op) {
            'tap' { $trace.Add("tap $($s.Key.Name)x$($s.Count)") }
            'hold' { $trace.Add("hold $($s.Key.Name)") }
            'release' { $trace.Add("release $($s.Key.Name)") }
            'wait' { $trace.Add("wait $($s.Sec)") }
            'shot' { $trace.Add('shot') }
            'measure' { $trace.Add('measure') }
            'seek' {
                $name = $s.Check; $k = $s.Key.Name
                $r = Invoke-SceneSeek $Scene.Checks[$name] { & $Grab $name }.GetNewClosure() { & $DrawsFor $name }.GetNewClosure() { $trace.Add("tap $k (seek)") }.GetNewClosure() $s.Count { }
                $trace.Add("seek $name $(if ($r.Ok) { 'ok' } else { 'FAILED' }) after $($r.Taps) taps ($($r.Detail))")
                if (-not $r.Ok) { $trace.Add('SC_CLOSE'); return [pscustomobject]@{ Ok = $false; FailedAt = $name; Trace = $trace.ToArray() } }
            }
            'expect' {
                $name = $s.Check
                $r = Wait-SceneExpect $Scene.Checks[$name] { & $Grab $name }.GetNewClosure() { & $DrawsFor $name }.GetNewClosure() 0 { }
                $trace.Add("expect $name $(if ($r.Ok) { 'ok' } else { 'FAILED' }) ($($r.Detail))")
                if (-not $r.Ok) {
                    if ($Scene.InScene) {
                        $in = $Scene.InScene
                        $b = Invoke-SceneBackout $Scene.Checks[$in] { & $Grab $in }.GetNewClosure() { & $DrawsFor $in }.GetNewClosure() { $trace.Add('tap BACKSPACE (back out)') }.GetNewClosure() 3 { }
                        $trace.Add("backout $(if ($b.Ok) { 'in the scene' } else { 'still in a menu' }) after $($b.Tries)")
                    }
                    $trace.Add('SC_CLOSE')
                    return [pscustomobject]@{ Ok = $false; FailedAt = $name; Trace = $trace.ToArray() }
                }
            }
        }
    }
    [pscustomobject]@{ Ok = $true; FailedAt = ''; Trace = $trace.ToArray() }
}

function Get-SaveDigest([string]$Folder) {
    if (-not $Folder -or -not (Test-Path -LiteralPath $Folder)) { return '' }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $lines = foreach ($f in (Get-ChildItem -LiteralPath $Folder -Recurse -File | Sort-Object FullName)) {
            $rel = $f.FullName.Substring($Folder.TrimEnd('\', '/').Length)
            $h = [System.BitConverter]::ToString($sha.ComputeHash([System.IO.File]::ReadAllBytes($f.FullName))) -replace '-', ''
            "$rel $h"
        }
        $all = [System.Text.Encoding]::UTF8.GetBytes(($lines -join "`n"))
        ([System.BitConverter]::ToString($sha.ComputeHash($all)) -replace '-', '').Substring(0, 16)
    } finally { $sha.Dispose() }
}

function Read-DrawSeries([string[]]$Lines) {
    $out = New-Object System.Collections.Generic.List[object]
    foreach ($l in $Lines) {
        if ($l -match '^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z).*(?:larp|victory)_gpu::host: [0-9.]+ fps, .* ([0-9]+) draws/frame') {
            $t = [datetime]::Parse($Matches[1], [cultureinfo]::InvariantCulture, [System.Globalization.DateTimeStyles]::AdjustToUniversal)
            $out.Add([pscustomobject]@{ Time = $t; Draws = [int]$Matches[3] })
        }
    }
    , $out.ToArray()
}

function Find-DrawHold([object[]]$Series, [int]$Threshold, [double]$HoldSec) {
    $peak = 0; $start = $null
    foreach ($p in ($Series | Sort-Object Time)) {
        if ($p.Draws -gt $peak) { $peak = $p.Draws }
        if ($p.Draws -ge $Threshold) {
            if (-not $start) { $start = $p.Time }
            elseif (($p.Time - $start).TotalSeconds -ge $HoldSec) {
                foreach ($q in $Series) { if ($q.Draws -gt $peak) { $peak = $q.Draws } }
                return [pscustomobject]@{ Reached = $true; At = $p.Time; Start = $start; Peak = $peak }
            }
        } else { $start = $null }
    }
    [pscustomobject]@{ Reached = $false; At = $null; Start = $null; Peak = $peak }
}

function Assert-SceneSaveDigest([hashtable]$Scene, [string]$Folder) {
    if (-not $Scene.SaveDigest) { return }
    $d = Get-SaveDigest (Join-Path $Folder 'saves')
    if ($d -ne $Scene.SaveDigest) { throw "scene '$($Scene.Name)': the frozen save at $Folder changed (digest $d, the scene expects $($Scene.SaveDigest)); restore it from its manifest" }
}

function Test-IsolatedDataRoot([string]$DataRoot, [string]$RealDataDir, [string[]]$Protected = @()) {
    $norm = { param($p) if (-not $p) { return '' }; ([System.IO.Path]::GetFullPath($p)).TrimEnd('\', '/').ToLowerInvariant() }
    $root = & $norm $DataRoot
    $real = & $norm $RealDataDir
    if ($real) {
        $realRoot = & $norm (Split-Path -Parent $real)
        if ($root -eq $realRoot -or $root -eq $real) { return "it is the real data folder ($RealDataDir)" }
        if ($real.StartsWith("$root\")) { return "it contains the real data folder ($RealDataDir)" }
    }
    foreach ($p in @($Protected)) {
        $q = & $norm $p
        if (-not $q) { continue }
        if ($root -eq $q -or $root.StartsWith("$q\") -or $q.StartsWith("$root\")) { return "it overlaps a save backup ($p)" }
    }
    ''
}

# Detect larp's startup pipeline preload hold (crates/larp-gpu/src/pipeline/make.rs):
# while HOLD is active, larp queues earlier creations and blocks title input until
# "pipelines: every queued one is made, the title gets its input" is logged.
function Test-StartupPipelineHold([string[]]$Lines) {
    $sawQueued = $false
    $lastBeingMade = 0
    foreach ($l in @($Lines)) {
        if ($l -match 'pipelines: every queued one is made, the title gets its input') { return $false }
        if ($l -match "pipelines: those of the title's creations in earlier runs are queued") { $sawQueued = $true }
        if ($l -match '(?:larp|victory)_gpu::host:.*without a host pipeline \((\d+) being made\)') { $lastBeingMade = [int]$Matches[1] }
    }
    return ($sawQueued -or $lastBeingMade -gt 0)
}
