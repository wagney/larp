<#
  StreamCondition.ps1 - the measurement condition of a load and the pre-boot check
  (Porto tasks M14 and M26; adapted from moesuito-dev/victory-native tools/measure/StreamCondition.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  The conditions (the ledger's "condition" column; each condition is reported apart, never pooled):
    stream-obs-parsec  OBS streaming and a Parsec session connected (encoding); no NDI; Sunshine idle.
    stream-ndi         NDI Screen Capture HX encoding; no OBS or Parsec encoding.
    stream-ndi-parsec  NDI Screen Capture HX encoding and a Parsec session connected (encoding);
                       no OBS and no Sunshine encoding; display 2560x1440.
    clean              no streamer encoding at all (default for contributors).
    off-condition      anything else: never counted.

  The three stream-* conditions are machine A's only (the maintainer streams live from it).
  Contributors measure clean (the default unless harness.psd1 sets DefaultCondition). An explicit
  -Condition always wins.
#>

$script:StreamFloors = @{ obs = 10.0; parsec = 1.0; sunshine = 1.0; ndi = 10.0 }
# stream-ndi-parsec NDI video band in % (inclusive; Porto ADR 0045; forward only)
$script:NdiVideoBand = @{ Low = 45.0; High = 70.0 }
$script:NdiBandSince = [datetime]::new(2026, 12, 2, 9, 0, 0, [DateTimeKind]::Utc)
# stream-ndi NDI video floor and consecutive drop rule (Porto ADR 0046; forward only)
$script:NdiFloor = @{ Low = 45.0; DropRun = 5 }
$script:NdiFloorSince = [datetime]::new(2026, 12, 2, 22, 30, 0, [DateTimeKind]::Utc)
$script:ConfoundObsCpu = 40.0
$script:ConfoundObs3d = 10.0
# Processes belonging to each streamer
$script:StreamerNames = [ordered]@{
    obs      = @('obs64', 'obs-browser-page')
    parsec   = @('parsecd')
    sunshine = @('sunshine', 'sunshinesvc')
    ndi      = @('Application.Network.ScanConverterHX.x64')
    dwm      = @('dwm')
}
$script:Conditions = @('stream-obs-parsec', 'stream-ndi', 'stream-ndi-parsec', 'clean')
$script:ParsecConditions = @('stream-obs-parsec', 'stream-ndi-parsec')
$script:ObsParsecSince = [datetime]::new(2026, 11, 30, 19, 24, 0, [DateTimeKind]::Utc)
$script:ConditionDisplay = @{ 'stream-obs-parsec' = '2560x1440'; 'stream-ndi' = ''; 'stream-ndi-parsec' = '2560x1440'; 'clean' = ''; 'any' = '' }
$script:NativeDisplay = '3440x1440'

if (-not (Get-Command Find-HarnessConfig -ErrorAction SilentlyContinue)) { . (Join-Path $PSScriptRoot 'Harness.ps1') }

function Resolve-Condition([string]$Given = '', [string]$Config = '', [string]$ScriptRoot = $PSScriptRoot) {
    $valid = @($script:Conditions) + 'any'
    if ($Given) {
        if ($Given -notin $valid) { throw "the condition is clean (or, on machine A only, stream-obs-parsec, stream-ndi or stream-ndi-parsec) or any, not '$Given'" }
        return [pscustomobject]@{ Condition = $Given; Source = '-Condition' }
    }
    $path = Find-HarnessConfig $Config $ScriptRoot
    if ($path) {
        $file = Import-PowerShellDataFile -LiteralPath $path
        if ($file.ContainsKey('DefaultCondition') -and $file.DefaultCondition) {
            $d = [string]$file.DefaultCondition
            if ($d -notin $valid) { throw "DefaultCondition in $path is '$d': it must be clean, any or (machine A only) stream-obs-parsec, stream-ndi or stream-ndi-parsec" }
            return [pscustomobject]@{ Condition = $d; Source = "DefaultCondition in $path" }
        }
    }
    [pscustomobject]@{ Condition = 'clean'; Source = 'the default (no -Condition, no DefaultCondition in a harness.psd1)' }
}

function Get-DefaultCondition([string]$Config = '', [string]$ScriptRoot = $PSScriptRoot) {
    (Resolve-Condition '' $Config $ScriptRoot).Condition
}

function Format-ConditionChoice($r) {
    $who = if ($r.Condition -like 'stream-*') { " (machine A's streaming condition; contributors pass -Condition clean)" } else { '' }
    "condition: $($r.Condition)$who, from $($r.Source)"
}

function Get-StreamerPids {
    $all = @(Get-Process -Name @($script:StreamerNames.Values | ForEach-Object { $_ }) -ErrorAction SilentlyContinue)
    $out = @{}
    foreach ($k in $script:StreamerNames.Keys) {
        $out[$k] = @($all | Where-Object { $script:StreamerNames[$k] -contains $_.ProcessName } | ForEach-Object { [int]$_.Id })
    }
    $out
}

function Get-DisplayMode {
    try {
        if (-not $script:FormsLoaded) { Add-Type -AssemblyName System.Windows.Forms; $script:FormsLoaded = $true }
        $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
        "$($b.Width)x$($b.Height)"
    } catch { '' }
}

function Get-ConditionFrom([double]$ObsVideo, [double]$ParsecVideo, [double]$SunshineVideo, [bool]$NdiOn) {
    Get-ConditionOn ($ObsVideo -ge $script:StreamFloors.obs) ($ParsecVideo -ge $script:StreamFloors.parsec) ($SunshineVideo -ge $script:StreamFloors.sunshine) $NdiOn
}

function Get-ConditionOn([bool]$obs, [bool]$parsec, [bool]$sun, [bool]$NdiOn) {
    $on = @(); if ($obs) { $on += 'OBS' }; if ($parsec) { $on += 'Parsec' }; if ($sun) { $on += 'Sunshine' }; if ($NdiOn) { $on += 'NDI' }
    $what = if ($on.Count) { 'encoding: ' + ($on -join ', ') } else { 'no streamer encoding' }
    $c = if ($NdiOn) { if ($obs -or $sun) { 'off-condition' } elseif ($parsec) { 'stream-ndi-parsec' } else { 'stream-ndi' } }
        elseif ($obs -and $parsec -and -not $sun) { 'stream-obs-parsec' }
        elseif (-not ($obs -or $parsec -or $sun)) { 'clean' }
        else { 'off-condition' }
    [pscustomobject]@{ Condition = $c; Why = $what }
}

function Get-NdiBand($NdiVideo, [string]$Condition, $Started = $null, $DropRun = $null) {
    if ($Condition -notin @('stream-ndi-parsec', 'stream-ndi') -or $null -eq $NdiVideo -or "$NdiVideo" -eq '') { return '' }
    $since = if ($Condition -eq 'stream-ndi') { $script:NdiFloorSince } else { $script:NdiBandSince }
    if ($Started -and ([datetime]$Started).ToUniversalTime() -lt $since) { return '' }
    $v = [double]$NdiVideo
    if ($Condition -eq 'stream-ndi') {
        if ($null -ne $DropRun -and "$DropRun" -ne '' -and [int]$DropRun -ge $script:NdiFloor.DropRun) { return 'dropped' }
        if ($v -lt $script:NdiFloor.Low) { return 'below' } else { return 'in' }
    }
    if ($v -lt $script:NdiVideoBand.Low) { 'below' } elseif ($v -gt $script:NdiVideoBand.High) { 'above' } else { 'in' }
}

function Format-NdiBand([string]$Condition = 'stream-ndi-parsec') {
    if ($Condition -eq 'stream-ndi') {
        return [string]::Format([cultureinfo]::InvariantCulture, '>= {0:0} %, no {1} s under {2:0} %', $script:NdiFloor.Low, $script:NdiFloor.DropRun, $script:StreamFloors.ndi)
    }
    [string]::Format([cultureinfo]::InvariantCulture, '{0:0}-{1:0} %', $script:NdiVideoBand.Low, $script:NdiVideoBand.High)
}

function Measure-Streamers([int]$Seconds = 10, $Pids = $null) {
    $cat = New-Object System.Diagnostics.PerformanceCounterCategory('GPU Engine')
    $pids = if ($Pids) { $Pids } else { Get-StreamerPids }
    $obsIds = @($pids.obs | Where-Object { $_ })
    $obs = if ($obsIds.Count) { Get-Process -Id $obsIds -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -eq 'obs64' } | Select-Object -First 1 } else { $null }
    $cpu0 = $null; try { if ($obs) { $cpu0 = $obs.TotalProcessorTime } } catch {}
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    $a = $cat.ReadCategory()['Utilization Percentage']
    Start-Sleep -Seconds $Seconds
    $b = $cat.ReadCategory()['Utilization Percentage']
    $obsCpu = $null; try { if ($obs -and $null -ne $cpu0) { $obsCpu = 100.0 * ($obs.TotalProcessorTime - $cpu0).TotalMilliseconds / $watch.Elapsed.TotalMilliseconds } } catch {}
    $pct = @{}
    foreach ($k in $b.Keys) { if ($a.Contains($k)) { $pct[$k] = [System.Diagnostics.CounterSample]::Calculate($a[$k].Sample, $b[$k].Sample) } }
    $s = ConvertTo-StreamerUse $pct $pids
    $s | Add-Member -NotePropertyName ObsCpu -NotePropertyValue $obsCpu
    $s | Add-Member -NotePropertyName Display -NotePropertyValue (Get-DisplayMode)
    $s | Add-Member -NotePropertyName Seconds -NotePropertyValue $Seconds
    $s
}

function ConvertTo-StreamerUse($pct, $pids) {
    $byPid = @{}
    foreach ($k in $pids.Keys) { foreach ($id in @($pids[$k])) { $byPid[[int]$id] = $k } }
    $video = @{}; $threeD = @{}
    foreach ($k in $script:StreamerNames.Keys) { $video[$k] = @{}; $threeD[$k] = @{} }
    $any = $false
    foreach ($name in @($pct.Keys)) {
        $v = [double]$pct[$name]
        if ($v -gt 0) { $any = $true }
        if ($name -notmatch '^pid_(\d+)_luid_(\w+?_\w+?)_phys_(\d+)_eng_(\d+)_engtype_(.+)$') { continue }
        $who = $byPid[[int]$Matches[1]]
        if (-not $who) { continue }
        $engine = '{0}/{1}/{2}' -f $Matches[2], $Matches[3], $Matches[4]; $type = $Matches[5]
        if ($type -match '^video') { $video[$who][$engine] = [double]$video[$who][$engine] + $v }
        elseif ($type -match '^3d') { $threeD[$who][$engine] = [double]$threeD[$who][$engine] + $v }
    }
    $most = { param($h) if ($h.Count) { [Math]::Min(100.0, [double]($h.Values | Measure-Object -Maximum).Maximum) } else { 0.0 } }
    [pscustomobject]@{
        ObsVideo = (& $most $video.obs); Obs3d = (& $most $threeD.obs); ParsecVideo = (& $most $video.parsec)
        SunshineVideo = (& $most $video.sunshine); NdiVideo = (& $most $video.ndi); Dwm3d = (& $most $threeD.dwm)
        ObsRunning = [bool]@($pids.obs).Count; ParsecRunning = [bool]@($pids.parsec).Count
        SunshineRunning = [bool]@($pids.sunshine).Count; NdiRunning = [bool]@($pids.ndi).Count
        Blind = -not $any
    }
}

function Format-StreamerUse($s, [string]$condition) {
    $inv = [cultureinfo]::InvariantCulture
    $f = { param($v) if ($null -eq $v) { '?' } else { ([double]$v).ToString('0.0', $inv) } }
    "condition $condition (OBS $(if ($s.ObsRunning) { "video $(& $f $s.ObsVideo) % 3D $(& $f $s.Obs3d) % CPU $(& $f $s.ObsCpu) % of a core" } else { 'not running' }); " +
    "Parsec $(if ($s.ParsecRunning) { "video $(& $f $s.ParsecVideo) %" } else { 'not running' }); " +
    "Sunshine $(if ($s.SunshineRunning) { "video $(& $f $s.SunshineVideo) %" } else { 'not running' }); " +
    "NDI $(if ($s.NdiRunning) { "video $(& $f $s.NdiVideo) %" } else { 'not running' }); dwm 3D $(& $f $s.Dwm3d) %; " +
    "display $(if ($s.Display) { $s.Display } else { '?' }), over $($s.Seconds) s)"
}

function Test-PreBoot([string]$Expected = '', [string]$Display = 'auto', $Sample = $null, [int]$Seconds = 10) {
    if (-not $Expected) { $Expected = Get-DefaultCondition }
    if ($Display -eq 'auto') { $Display = [string]$script:ConditionDisplay[$Expected] }
    $s = if ($Sample) { $Sample } else { Measure-Streamers $Seconds }
    $why = @()
    $cond = ''
    if ($s.Blind) { $why += 'the GPU counters are blind (no instance above 0): encoding cannot be read' }
    else {
        $c = Get-ConditionFrom $s.ObsVideo $s.ParsecVideo $s.SunshineVideo ($s.NdiVideo -ge $script:StreamFloors.ndi)
        $cond = $c.Condition
        if (($Expected -in $script:ParsecConditions -or $cond -in $script:ParsecConditions) -and $s.Display -eq $script:NativeDisplay) {
            $cond = 'off-condition'
            if ($Expected -ne 'any') {
                $why += "the display is $($s.Display), the monitor's native mode: Parsec dropped (its session runs the display at $($script:ConditionDisplay['stream-obs-parsec']))"
            }
        } elseif ($Expected -ne 'any' -and $cond -ne $Expected) { $why += "the condition is $cond ($($c.Why)), not $Expected" }
        elseif ($Expected -eq 'stream-ndi-parsec' -and (Get-NdiBand $s.NdiVideo 'stream-ndi-parsec') -in @('below', 'above')) {
            $why += [string]::Format([cultureinfo]::InvariantCulture, "NDI video {0:0.0} % is outside stream-ndi-parsec's band ({1})", [double]$s.NdiVideo, (Format-NdiBand))
        }
        elseif ($Expected -eq 'stream-ndi' -and (Get-NdiBand $s.NdiVideo 'stream-ndi') -eq 'below') {
            $why += [string]::Format([cultureinfo]::InvariantCulture, "NDI video {0:0.0} % is under stream-ndi's floor ({1:0} %)", [double]$s.NdiVideo, $script:NdiFloor.Low)
        }
    }
    if ($Display -and $s.Display -ne $Display -and $s.Display -ne $script:NativeDisplay) { $why += "the display is $($s.Display), not $Display" }
    [pscustomobject]@{ Ok = (-not $why.Count); Condition = $cond; Reason = ($why -join '; '); Text = (Format-StreamerUse $s $(if ($cond) { $cond } else { 'unknown' })); Sample = $s }
}

function Wait-SteadyCondition([string]$Expected = '', [string]$Display = 'auto', [int]$Samples = 5,
    [int]$IntervalSec = 60, [int]$MaxMinutes = 30, [scriptblock]$Measure = $null, [int]$Seconds = 10) {
    if (-not $Expected) { $Expected = Get-DefaultCondition }
    $began = Get-Date
    $run = 0; $log = New-Object System.Collections.Generic.List[string]
    while ($true) {
        $s = if ($Measure) { & $Measure } else { Measure-Streamers $Seconds }
        $t = Test-PreBoot -Expected $Expected -Display $Display -Sample $s
        if ($t.Ok) { $run++ } else { $run = 0 }
        $log.Add(('{0:HH:mm:ss} {1} {2}' -f (Get-Date).ToUniversalTime(), $(if ($t.Ok) { "ok $run/$Samples" } else { "NO ($($t.Reason))" }), $t.Text))
        Write-Host $log[-1]
        if ($run -ge $Samples) { return [pscustomobject]@{ Ok = $true; Condition = $t.Condition; Text = $t.Text; Log = @($log) } }
        if (((Get-Date) - $began).TotalMinutes -ge $MaxMinutes) { return [pscustomobject]@{ Ok = $false; Condition = $t.Condition; Text = $t.Text; Log = @($log) } }
        if ($IntervalSec -gt 0) { Start-Sleep -Seconds ([Math]::Max(0, $IntervalSec - $Seconds)) }
    }
}
