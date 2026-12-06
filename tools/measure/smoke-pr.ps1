<#
  smoke-pr.ps1 - reviewer's smoke runner for class B PRs in the larp fork
  (Porto tasks M26 and ADR 0032 section 1, moesuito-dev/porto#618; GPL-3.0-or-later).

  Runs one switch-on smoke sized per ADR 0032:
    - pass-through (hooks, counters, probes that write no GPU state): 120 s window, shots every 18 s (6-8 captures)
    - gpu-state (commands, memory, descriptors, textures, presentation; default when in doubt): 300 s window, shots every 15 s

  Optionally checks the switch-off inert path (either from an existing -InertLog or via -CheckInert,
  which runs a short switch-off boot) and extracts the PR's own metric line (-MetricPattern).
  Prints a ready-to-paste Markdown block containing the log path, contact sheet, warm check
  (with E21 blind-spot note), inert line, and metric summary.

  Usage:
    pwsh -NoProfile -File tools/measure/smoke-pr.ps1 -Task v21c -Switches "LARP_V21C_COMPUTE=1" -SmokeKind gpu-state -MetricPattern "v21c:"
    pwsh -NoProfile -File tools/measure/smoke-pr.ps1 -Task pr12 -Switches "LARP_M25_TIMINGS=1" -SmokeKind pass-through -CheckInert
#>
param(
    [Parameter(Mandatory)][string]$Task,
    [string]$Switches = '',
    [ValidateSet('pass-through', 'gpu-state')][string]$SmokeKind = 'gpu-state',
    [string]$Scene = 'street',
    [ValidateSet('series-x', 'series-s')][string]$Console = 'series-x',
    [ValidateSet('', 'stream-obs-parsec', 'stream-ndi', 'stream-ndi-parsec', 'clean', 'any')][string]$Condition = '',
    # Regex matched against the smoke log to extract the PoC's own metric line(s) (ADR 0032 section 3).
    [string]$MetricPattern = '',
    # Existing switch-off log to inspect for inertness, OR pass -CheckInert to run a quick switch-off check.
    [string]$InertLog = '',
    [string]$InertPattern = '',
    [switch]$CheckInert,
    [switch]$Windowed,
    [switch]$PresentMon,
    [string]$PresentMonExe = '',
    [string]$Config = '',
    [string]$LogsDir = '',
    [string]$CacheDir = '',
    [string]$DataDir = '',
    [string]$Binary = '',
    [string]$Game = '',
    [string]$FsrPath = '',
    [string]$DlssPath = '',
    [ValidateSet(30, 40, 60, 120, 240)][int]$FrameRate = 60,
    [ValidateSet('off', 'on', 'boost')][string]$Reflex = 'off',
    [string]$Sha = '',
    [string]$Note = '',
    [string]$ScenesFile = '',
    [string]$ScenesDir = '',
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Harness.ps1')
. (Join-Path $PSScriptRoot 'SceneSteps.ps1')
. (Join-Path $PSScriptRoot 'StreamCondition.ps1')
. (Join-Path $PSScriptRoot 'WarmSettings.ps1')

if ($Switches.Trim()) { [void](ConvertFrom-SwitchList $Switches) }
$sceneDef = Get-Scene -Name $Scene -Path $ScenesFile
$condChoice = Resolve-Condition -Given $Condition -Config $Config -ScriptRoot $PSScriptRoot
$condName = $condChoice.Condition
$cfg = Get-HarnessConfig -Config $Config -LogsDir $LogsDir -CacheDir $CacheDir -DataDir $DataDir -ScenesDir $ScenesDir -Binary $Binary -Game $Game -FsrPath $FsrPath -DlssPath $DlssPath

# ADR 0032 section 1 smoke sizing
if ($SmokeKind -eq 'pass-through') {
    $measureSec = 120
    $shotEverySec = 18
    $sheetCount = 8
    $sheetCols = 4
} else {
    $measureSec = 300
    $shotEverySec = 15
    $sheetCount = 6
    $sheetCols = 3
}

$switchNames = @()
if ($Switches.Trim()) {
    $swMap = ConvertFrom-SwitchList $Switches
    $switchNames = @($swMap.Keys)
}

if ($DryRun) {
    Write-Host "DRY RUN: smoke-pr.ps1 (no lock taken, no game launched)"
    Write-Host "  Task        : $Task"
    $dryFsr = if ($cfg.FsrPath) { $cfg.FsrPath } elseif ($env:LARP_FSR_PATH) { "$($env:LARP_FSR_PATH) (from LARP_FSR_PATH)" } else { '(UNSET - required when LARP_UPSCALER=fsr)' }
    Write-Host "  CacheDir    : $(if ($cfg.CacheDir) { $cfg.CacheDir } else { '(UNSET - required by control.cmd)' })"
    Write-Host "  DataDir     : $(if ($cfg.DataDir) { $cfg.DataDir } else { '(UNSET - required by control.cmd)' })"
    Write-Host "  FsrPath     : $dryFsr"
    Write-Host "  FrameRate   : $FrameRate (the game's frame limit, ADR 0054)"
    Write-Host "  Reflex      : $Reflex"
    Write-Host "  SmokeKind   : $SmokeKind (${measureSec} s, shots every ${shotEverySec} s -> contact sheet ${sheetCount} tiles)"
    Write-Host "  Scene       : $Scene (canonical: $(if ($sceneDef.AliasOf) { $sceneDef.AliasOf } else { $Scene }))"
    Write-Host "  Console     : $Console (frame generation off)"
    Write-Host "  Condition   : $(Format-ConditionChoice $condChoice)"
    Write-Host "  Switches    : $(if ($Switches) { $Switches } else { '(none)' })"
    Write-Host "  CheckInert  : $CheckInert (InertLog: $(if ($InertLog) { $InertLog } else { 'none' }))"
    Write-Host "  MetricRegex : $(if ($MetricPattern) { $MetricPattern } else { '(default summarize_run.py line)' })"
    return
}

function Invoke-Summarize([string[]]$SummaryArgs) {
    $scriptPath = Join-Path $PSScriptRoot 'summarize_run.py'
    $py = Get-Command 'py' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($py) {
        & $py.Source -3 -B -I -X utf8 $scriptPath @SummaryArgs
    } else {
        $python = Get-Command 'python' -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $python) { throw 'Python 3 not found on PATH (needed for summarize_run.py)' }
        & $python.Source -B -I -X utf8 $scriptPath @SummaryArgs
    }
}

function Parse-ResultLine([string[]]$OutputLines) {
    ConvertFrom-ResultLine $OutputLines
}

$stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss', [cultureinfo]::InvariantCulture)
$autoRun = Join-Path $PSScriptRoot 'auto-run.ps1'
$contactSheet = Join-Path $PSScriptRoot 'contact-sheet.ps1'
$pwsh = (Get-Process -Id $PID).Path
$shotsBase = Join-Path $cfg.LogsDir 'shots'
New-Item -ItemType Directory -Force -Path $shotsBase | Out-Null

# 1. Optional switch-off inert check
$inertLogPath = $InertLog
if ($CheckInert -and -not $inertLogPath) {
    Write-Host "=== SMOKE-PR: switch-off inert check for $Task ==="
    $inertArgs = @(
        '-NoProfile', '-File', $autoRun,
        '-Scene', $Scene, '-Console', $Console,
        '-SettleSec', 5, '-MeasureSec', 15, '-ShotEverySec', 0,
        '-Kind', 'smoke', '-Condition', $condName,
        '-Note', "smoke-inert:$Task"
    )
    if ($Windowed) { $inertArgs += '-Windowed' }
    if ($Config) { $inertArgs += @('-Config', $Config) }
    if ($LogsDir) { $inertArgs += @('-LogsDir', $LogsDir) }
    if ($CacheDir) { $inertArgs += @('-CacheDir', $CacheDir) }
    if ($DataDir) { $inertArgs += @('-DataDir', $DataDir) }
    if ($Binary) { $inertArgs += @('-Binary', $Binary) }
    if ($Game) { $inertArgs += @('-Game', $Game) }
    if ($FsrPath) { $inertArgs += @('-FsrPath', $FsrPath) }
    if ($DlssPath) { $inertArgs += @('-DlssPath', $DlssPath) }
    $inertArgs += @('-FrameRate', $FrameRate, '-Reflex', $Reflex)
    if ($Sha) { $inertArgs += @('-Sha', $Sha) }
    if ($ScenesFile) { $inertArgs += @('-ScenesFile', $ScenesFile) }
    if ($ScenesDir) { $inertArgs += @('-ScenesDir', $ScenesDir) }

    & $pwsh @inertArgs 2>&1 | Tee-Object -Variable inertCaptured | Out-Host
    $inertRes = Parse-ResultLine (@($inertCaptured | ForEach-Object { "$_" }))
    if ($inertRes -and $inertRes.Log) { $inertLogPath = $inertRes.Log }
}

$inertSummary = 'not checked (pass -InertLog <path> or -CheckInert)'
if ($inertLogPath -and (Test-Path -LiteralPath $inertLogPath)) {
    $inertContent = Get-Content -LiteralPath $inertLogPath
    if ($InertPattern) {
        $hits = @($inertContent | Where-Object { $_ -match $InertPattern } | Select-Object -First 3)
        $inertSummary = if ($hits.Count) { ($hits -join ' | ') } else { "no line matched -InertPattern '$InertPattern' in $inertLogPath" }
    } elseif ($switchNames.Count) {
        $activeHits = @()
        foreach ($sw in $switchNames) {
            $activeHits += @($inertContent | Where-Object { $_ -match ("^" + [regex]::Escape($sw) + "=(?!0$|off$|false$|no$)") })
        }
        $inertSummary = if ($activeHits.Count -eq 0) {
            "switch-off confirmed in $(Split-Path -Leaf $inertLogPath): $($switchNames -join ', ') absent/off in Active LARP_* env"
        } else {
            "WARNING: switch unexpectedly active in $(Split-Path -Leaf $inertLogPath): $($activeHits -join '; ')"
        }
    } else {
        $inertSummary = "inspected $(Split-Path -Leaf $inertLogPath)"
    }
}

# 2. Switch-on smoke run
Write-Host "=== SMOKE-PR: $SmokeKind smoke (${measureSec}s, shots every ${shotEverySec}s) for $Task ==="
$shotPrefix = Join-Path $shotsBase ("smoke-{0}-{1}-{2}" -f $Task, $Scene, $stamp)
$runNote = (@("smoke-pr:$Task kind:$SmokeKind", $Note) | Where-Object { $_ }) -join ' / '
$smokeArgs = @(
    '-NoProfile', '-File', $autoRun,
    '-Scene', $Scene, '-Console', $Console,
    '-MeasureSec', $measureSec, '-ShotEverySec', $shotEverySec,
    '-Kind', 'smoke', '-Condition', $condName,
    '-Shots', $shotPrefix, '-Note', $runNote
)
if ($Switches) { $smokeArgs += @('-Switches', $Switches) }
if ($Windowed) { $smokeArgs += '-Windowed' }
if ($PresentMon) { $smokeArgs += '-PresentMon' }
if ($PresentMonExe) { $smokeArgs += @('-PresentMonExe', $PresentMonExe) }
if ($Config) { $smokeArgs += @('-Config', $Config) }
if ($LogsDir) { $smokeArgs += @('-LogsDir', $LogsDir) }
if ($CacheDir) { $smokeArgs += @('-CacheDir', $CacheDir) }
if ($DataDir) { $smokeArgs += @('-DataDir', $DataDir) }
if ($Binary) { $smokeArgs += @('-Binary', $Binary) }
if ($Game) { $smokeArgs += @('-Game', $Game) }
if ($FsrPath) { $smokeArgs += @('-FsrPath', $FsrPath) }
if ($DlssPath) { $smokeArgs += @('-DlssPath', $DlssPath) }
$smokeArgs += @('-FrameRate', $FrameRate, '-Reflex', $Reflex)
if ($Sha) { $smokeArgs += @('-Sha', $Sha) }
if ($ScenesFile) { $smokeArgs += @('-ScenesFile', $ScenesFile) }
if ($ScenesDir) { $smokeArgs += @('-ScenesDir', $ScenesDir) }

& $pwsh @smokeArgs 2>&1 | Tee-Object -Variable smokeCaptured | Out-Host
$smokeRc = $LASTEXITCODE
$smokeLines = @($smokeCaptured | ForEach-Object { "$_" })
$res = Parse-ResultLine $smokeLines
$verdict = Test-RunResultAccepted -ExitCode $smokeRc -Result $res
$exitedEarly = ($res -and $res.ExitedEarly -eq 'yes')
if (-not $res -or -not $res.Log -or (-not $verdict.Accepted -and -not $exitedEarly)) {
    throw "smoke run failed ($($verdict.Reason)); see output above"
}

# Build contact sheet with ADR 0032 tile count (overwriting default 6-tile sheet if pass-through wants 8)
$sheetPath = "$shotPrefix-sheet.jpg"
try {
    & $pwsh -NoProfile -File $contactSheet -Prefix $shotPrefix -Out $sheetPath -Count $sheetCount -Cols $sheetCols | Out-Host
} catch {
    Write-Host "WARNING: contact-sheet.ps1 failed: $_"
    $sheetPath = $res.Sheet
}

$logSpec = if ($res.From -and $res.To) { "$($res.Log)@$($res.From)-$($res.To)" } else { $res.Log }
$stem = [System.IO.Path]::GetFileNameWithoutExtension($res.Log)
$sumArgs = @('--markdown')
if ($sheetPath -and $sheetPath -ne 'none') { $sumArgs += @('--sheet', "$stem=$sheetPath") }
$sumArgs += $logSpec
$summaryMd = (Invoke-Summarize $sumArgs) -join "`n"

$pocMetricLines = @()
if ($MetricPattern) {
    $pocMetricLines = @(Get-Content -LiteralPath $res.Log | Where-Object { $_ -match $MetricPattern } | Select-Object -Last 5)
}

$md = [System.Collections.Generic.List[string]]::new()
$statusBanner = if ($exitedEarly) { ' [FAILED - EXITED EARLY]' } else { '' }
$md.Add(('### Reviewer Smoke Output (`{0}`, `{1}`, `{2}`, `{3}`, FG off){4}' -f $Task, $SmokeKind, $Scene, $Console, $statusBanner))
$md.Add('')
$md.Add(('- **Log:** `{0}` (window `{1}-{2} UTC`)' -f $res.Log, $res.From, $res.To))
$md.Add(('- **Exited early:** {0}' -f $(if ($exitedEarly) { '`yes` (**FAILED**: game exited during measurement window)' } else { '`no`' })))
$md.Add(('- **Contact sheet:** `{0}` (black frames: {1}, first after lit: {2})' -f $sheetPath, $res.BlackFrames, $res.FirstAfterLit))
$swDesc = if ($Switches) { '`{0}`' -f $Switches } else { '(none)' }
$md.Add(('- **Switch(es):** {0}' -f $swDesc))
$md.Add(('- **Switch-off inert check:** {0}' -f $inertSummary))
$md.Add(('- **Warm check:** `{0}` (pipelines made in window: {1}; E21 probe: {2})' -f $res.Warm, $res.PipelinesMade, $res.E21Probe))
if ($MetricPattern) {
    $metricVal = if ($pocMetricLines.Count) { '`{0}`' -f ($pocMetricLines -join ' | ') } else { 'no log lines matched `{0}`' -f $MetricPattern }
    $md.Add(('- **PoC metric line(s):** {0}' -f $metricVal))
}
$md.Add('')
$md.Add($summaryMd)

$outMd = $md -join "`n"
Write-Host ""
Write-Host $outMd
if ($exitedEarly) {
    throw "smoke run FAILED: game exited early during measurement window (log: $($res.Log))"
}
