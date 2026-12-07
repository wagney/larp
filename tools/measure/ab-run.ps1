<#
  ab-run.ps1 - one-command interleaved A/B runner for the larp fork (Porto task M26,
  moesuito-dev/porto#618, ADR 0004, ADR 0039, ADR 0040, ADR 0052; GPL-3.0-or-later).

  Runs an interleaved control (fork main, switch off) vs test (switch on) battery of >= 3 x 300 s
  runs per arm on one machine, queued as a single declared batch through machine-turn.ps1
  (ADR 0039; never overlaps with builds or victory-native runs).

  Per run, auto-run.ps1 collects:
    - larp_gpu::host 5 s fps/ms/draws and "times between presents" (plus optional PresentMon CSV)
    - unelevated process local VRAM, private commit, and working set (<log>.mem.csv)
    - warm check (0 pipelines made in the measured window; names the counter and E21's blind spot)
    - periodic captures every 10-15 s and a JPEG contact sheet (contact-sheet.ps1)

  Runs that are not warm (pipelines made > 0 in the measured window) are marked not-warm and
  replaced up to -MaxWarmRetries times per arm. At the end, summarize_run.py prints the full
  per-run and arm-median comparison (with the 5% noise rule and +-5% VRAM budget check) and writes
  a Markdown report under LogsDir.

  Use -BaselineOnly for single-arm main batteries (such as M26's initial 3x300 s street and
  balcony baselines). Use -DryRun to validate configuration and preview the schedule offline.

  Usage:
    pwsh -NoProfile -File tools/measure/ab-run.ps1 -Task v16 -Switch "LARP_V16_OPT=1" -Scene street
    pwsh -NoProfile -File tools/measure/ab-run.ps1 -Task m26-street -BaselineOnly -Scene street
#>
param(
    [Parameter(Mandatory)][string]$Task,
    [string]$Switch = '',
    [switch]$BaselineOnly,
    [string]$OffSwitches = '',
    [string]$Scene = 'street',
    [int]$Runs = 3,
    [int]$MeasureSec = 300,
    [int]$ShotEverySec = 15,
    [ValidateSet('series-x', 'series-s')][string]$Console = 'series-x',
    [ValidateSet('', 'stream-obs-parsec', 'stream-ndi', 'stream-ndi-parsec', 'clean', 'any')][string]$Condition = '',
    [ValidateSet('ABBA', 'ABAB')][string]$Order = 'ABBA',
    [int]$MaxWarmRetries = 2,
    [switch]$AllowShort,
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
. (Join-Path $PSScriptRoot 'MachineQueue.ps1')
. (Join-Path $PSScriptRoot 'SceneSteps.ps1')
. (Join-Path $PSScriptRoot 'StreamCondition.ps1')
. (Join-Path $PSScriptRoot 'WarmSettings.ps1')

$batchTask = "ab-$Task"
if (-not (Test-BatchTask $batchTask)) {
    throw "-Task '$Task' does not form a valid batch task name '$batchTask' (use letters, digits, dashes, dots, or underscores)"
}
if (-not $BaselineOnly -and -not $Switch.Trim()) {
    throw '-Switch is required for an A/B run (e.g. -Switch "LARP_V16_OPT=1"), or pass -BaselineOnly for a control-only battery'
}
if ($Switch.Trim()) { [void](ConvertFrom-SwitchList $Switch) }
if ($OffSwitches.Trim()) { [void](ConvertFrom-SwitchList $OffSwitches) }

if ($Runs -lt 1) { throw "-Runs must be >= 1, not $Runs" }
if ($Runs -lt 3 -and -not $AllowShort) {
    throw "an A/B requires at least 3 runs per arm (got -Runs $Runs); pass -AllowShort only for debugging (not citable)"
}
if ($MeasureSec -lt 300 -and -not $AllowShort) {
    throw "an A/B requires at least 300 s per run (got -MeasureSec $MeasureSec); pass -AllowShort only for debugging (not citable)"
}
if ($ShotEverySec -lt 1 -or $ShotEverySec -gt 30) {
    throw "-ShotEverySec should be 10-15 s (allowed 1-30 s), got $ShotEverySec"
}

$sceneDef = Get-Scene -Name $Scene -Path $ScenesFile
$condChoice = Resolve-Condition -Given $Condition -Config $Config -ScriptRoot $PSScriptRoot
$condName = $condChoice.Condition

$cfg = Get-HarnessConfig -Config $Config -LogsDir $LogsDir -CacheDir $CacheDir -DataDir $DataDir -ScenesDir $ScenesDir -Binary $Binary -Game $Game -FsrPath $FsrPath -DlssPath $DlssPath
$lockDir = $cfg.LockDir
$logsDirResolved = $cfg.LogsDir

$offSw = $OffSwitches.Trim()
$onSw = if ($BaselineOnly) { '' } else { (@($offSw, $Switch.Trim()) | Where-Object { $_ }) -join ';' }

function Build-Schedule([int]$Count, [string]$Pattern, [bool]$SingleArm) {
    $sched = [System.Collections.Generic.List[string]]::new()
    if ($SingleArm) {
        for ($i = 1; $i -le $Count; $i++) { $sched.Add('off') }
        return $sched.ToArray()
    }
    for ($i = 0; $i -lt $Count; $i++) {
        if ($Pattern -eq 'ABBA' -and ($i % 2 -eq 1)) {
            $sched.Add('on'); $sched.Add('off')
        } else {
            $sched.Add('off'); $sched.Add('on')
        }
    }
    $sched.ToArray()
}

$schedule = Build-Schedule -Count $Runs -Pattern $Order -SingleArm:$BaselineOnly

if ($DryRun) {
    Write-Host "DRY RUN: ab-run.ps1 (no lock taken, no game launched)"
    Write-Host "  Batch task : $batchTask (LockDir: $lockDir)"
    $dryFsr = if ($cfg.FsrPath) { $cfg.FsrPath } elseif ($env:LARP_FSR_PATH) { "$($env:LARP_FSR_PATH) (from LARP_FSR_PATH)" } else { '(UNSET - required when LARP_UPSCALER=fsr)' }
    Write-Host "  CacheDir   : $(if ($cfg.CacheDir) { $cfg.CacheDir } else { '(UNSET - required by control.cmd)' })"
    Write-Host "  DataDir    : $(if ($cfg.DataDir) { $cfg.DataDir } else { '(UNSET - required by control.cmd)' })"
    Write-Host "  FsrPath    : $dryFsr"
    Write-Host "  FrameRate  : $FrameRate (the game's frame limit, ADR 0054)"
    Write-Host "  Reflex     : $Reflex"
    Write-Host "  Scene      : $Scene (canonical: $(if ($sceneDef.AliasOf) { $sceneDef.AliasOf } else { $Scene }))"
    Write-Host "  Console    : $Console (frame generation off)"
    Write-Host "  Condition  : $(Format-ConditionChoice $condChoice)"
    Write-Host "  Window     : ${Runs}x${MeasureSec} s per arm, shots every ${ShotEverySec} s, max warm retries/arm=$MaxWarmRetries"
    Write-Host "  Off arm    : $(if ($offSw) { $offSw } else { '(fork main control, switch off)' })"
    if (-not $BaselineOnly) { Write-Host "  On arm     : $onSw" }
    Write-Host "  Schedule   : $($schedule -join ', ')"
    return
}

# Queue discipline (ADR 0039): re-invoke inside machine-turn.ps1 -Kind batch when not already inside a batch.
$member = Get-BatchMembership $lockDir
if (-not $member) {
    $turnScript = Join-Path $PSScriptRoot 'machine-turn.ps1'
    $pwsh = (Get-Process -Id $PID).Path
    $forward = @(
        '-NoProfile', '-File', $PSCommandPath,
        '-Task', $Task, '-Scene', $Scene, '-Runs', $Runs, '-MeasureSec', $MeasureSec,
        '-ShotEverySec', $ShotEverySec, '-Console', $Console, '-Condition', $condName,
        '-Order', $Order, '-MaxWarmRetries', $MaxWarmRetries
    )
    if ($Switch) { $forward += @('-Switch', $Switch) }
    if ($BaselineOnly) { $forward += '-BaselineOnly' }
    if ($OffSwitches) { $forward += @('-OffSwitches', $OffSwitches) }
    if ($AllowShort) { $forward += '-AllowShort' }
    if ($Windowed) { $forward += '-Windowed' }
    if ($PresentMon) { $forward += '-PresentMon' }
    if ($PresentMonExe) { $forward += @('-PresentMonExe', $PresentMonExe) }
    if ($Config) { $forward += @('-Config', $Config) }
    if ($LogsDir) { $forward += @('-LogsDir', $LogsDir) }
    if ($CacheDir) { $forward += @('-CacheDir', $CacheDir) }
    if ($DataDir) { $forward += @('-DataDir', $DataDir) }
    if ($Binary) { $forward += @('-Binary', $Binary) }
    if ($Game) { $forward += @('-Game', $Game) }
    if ($FsrPath) { $forward += @('-FsrPath', $FsrPath) }
    if ($DlssPath) { $forward += @('-DlssPath', $DlssPath) }
    $forward += @('-FrameRate', $FrameRate, '-Reflex', $Reflex)
    if ($Sha) { $forward += @('-Sha', $Sha) }
    if ($Note) { $forward += @('-Note', $Note) }
    if ($ScenesFile) { $forward += @('-ScenesFile', $ScenesFile) }
    if ($ScenesDir) { $forward += @('-ScenesDir', $ScenesDir) }

    & $pwsh -NoProfile -File $turnScript -Kind batch -Task $batchTask -LockDir $lockDir -- $pwsh @forward
    exit $LASTEXITCODE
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
$pwsh = (Get-Process -Id $PID).Path
$shotsBase = Join-Path $logsDirResolved 'shots'
New-Item -ItemType Directory -Force -Path $shotsBase | Out-Null

$records = [System.Collections.Generic.List[object]]::new()
$warmCounts = @{ off = 0; on = 0 }
$retriesUsed = @{ off = 0; on = 0 }
$slotIndex = 0
$queue = [System.Collections.Generic.Queue[string]]::new()
foreach ($arm in $schedule) { $queue.Enqueue($arm) }

Write-Host "=== AB-RUN START: task=$Task scene=$Scene console=$Console runs=${Runs}x${MeasureSec}s condition=$condName ==="
while ($queue.Count -gt 0) {
    $arm = $queue.Dequeue()
    $slotIndex++
    $armSw = if ($arm -eq 'on') { $onSw } else { $offSw }
    $shotPrefix = Join-Path $shotsBase ("ab-{0}-{1}-{2}-r{3:D2}-{4}" -f $Task, $Scene, $arm, $slotIndex, $stamp)
    $runNote = (@("ab:$Task arm:$arm slot:$slotIndex", $Note) | Where-Object { $_ }) -join ' / '

    $runArgs = @(
        '-NoProfile', '-File', $autoRun,
        '-Scene', $Scene, '-Console', $Console,
        '-MeasureSec', $MeasureSec, '-ShotEverySec', $ShotEverySec,
        '-Kind', 'ab', '-Condition', $condName,
        '-Shots', $shotPrefix, '-Note', $runNote
    )
    if ($armSw) { $runArgs += @('-Switches', $armSw) }
    if ($Windowed) { $runArgs += '-Windowed' }
    if ($PresentMon) { $runArgs += '-PresentMon' }
    if ($PresentMonExe) { $runArgs += @('-PresentMonExe', $PresentMonExe) }
    if ($Config) { $runArgs += @('-Config', $Config) }
    if ($LogsDir) { $runArgs += @('-LogsDir', $LogsDir) }
    if ($CacheDir) { $runArgs += @('-CacheDir', $CacheDir) }
    if ($DataDir) { $runArgs += @('-DataDir', $DataDir) }
    if ($Binary) { $runArgs += @('-Binary', $Binary) }
    if ($Game) { $runArgs += @('-Game', $Game) }
    if ($FsrPath) { $runArgs += @('-FsrPath', $FsrPath) }
    if ($DlssPath) { $runArgs += @('-DlssPath', $DlssPath) }
    $runArgs += @('-FrameRate', $FrameRate, '-Reflex', $Reflex)
    if ($Sha) { $runArgs += @('-Sha', $Sha) }
    if ($ScenesFile) { $runArgs += @('-ScenesFile', $ScenesFile) }
    if ($ScenesDir) { $runArgs += @('-ScenesDir', $ScenesDir) }

    Write-Host ("--- Slot #{0}: arm={1} switches='{2}' ---" -f $slotIndex, $arm, $(if ($armSw) { $armSw } else { '(off)' }))
    $out = & $pwsh @runArgs 2>&1 | Tee-Object -Variable captured
    $rc = $LASTEXITCODE
    $outLines = @($captured | ForEach-Object { "$_" })
    $res = Parse-ResultLine $outLines

    $verdict = Test-RunResultAccepted -ExitCode $rc -Result $res
    if (-not $verdict.Accepted) {
        $reason = $verdict.Reason
        $records.Add([pscustomobject]@{ Arm = $arm; Slot = $slotIndex; Ok = $false; Warm = $reason; Reason = $reason; Result = $res })
        if ($reason -eq 'exited-early' -and $retriesUsed[$arm] -lt $MaxWarmRetries) {
            $retriesUsed[$arm]++
            Write-Host "WARNING: slot #$slotIndex (arm=$arm) EXITED EARLY during the measurement window (log: $($res.Log)); rejected from arm results and scheduling replacement retry $($retriesUsed[$arm])/$MaxWarmRetries"
            $queue.Enqueue($arm)
        } else {
            Write-Host "WARNING: slot #$slotIndex (arm=$arm) rejected ($reason); recording failure and continuing schedule"
        }
        continue
    }

    $records.Add([pscustomobject]@{ Arm = $arm; Slot = $slotIndex; Ok = $true; Warm = $res.Warm; Reason = 'ok'; Result = $res })
    if ($res.Warm -eq 'warm') {
        $warmCounts[$arm]++
    } else {
        if ($retriesUsed[$arm] -lt $MaxWarmRetries) {
            $retriesUsed[$arm]++
            Write-Host "WARNING: slot #$slotIndex (arm=$arm) was NOT WARM (pipelines-made=$($res.PipelinesMade)); scheduling replacement retry $($retriesUsed[$arm])/$MaxWarmRetries"
            $queue.Enqueue($arm)
        } else {
            Write-Host "WARNING: slot #$slotIndex (arm=$arm) was NOT WARM and warm retry limit ($MaxWarmRetries) was reached"
        }
    }
}

$offSpecs = @(); $onSpecs = @(); $sheetArgs = @()
foreach ($rec in $records) {
    if (-not $rec.Ok -or -not $rec.Result) { continue }
    $r = $rec.Result
    $spec = if ($r.From -and $r.To) { "$($r.Log)@$($r.From)-$($r.To)" } else { $r.Log }
    if ($rec.Arm -eq 'on') { $onSpecs += $spec } else { $offSpecs += $spec }
    if ($r.Sheet -and $r.Sheet -ne 'none') {
        $stem = [System.IO.Path]::GetFileNameWithoutExtension($r.Log)
        $sheetArgs += @('--sheet', "$stem=$($r.Sheet)")
    }
}

$reportLines = [System.Collections.Generic.List[string]]::new()
$reportLines.Add(('## A/B Measurement Report: `{0}` (`{1}`, `{2}`, FG off)' -f $Task, $Scene, $Console))
$reportLines.Add('')
$reportLines.Add(('- **UTC timestamp:** {0}' -f $stamp))
$reportLines.Add(('- **Condition:** {0}' -f $condName))
$ctrlDesc = if ($offSw) { '`{0}`' -f $offSw } else { 'fork `main` control (switch off)' }
$reportLines.Add(('- **Control (`off`):** {0}' -f $ctrlDesc))
if (-not $BaselineOnly) { $reportLines.Add(('- **Test (`on`):** `{0}`' -f $onSw)) }
$reportLines.Add(('- **Schedule:** {0} (warm counts: off={1}, on={2})' -f ($schedule -join ', '), $warmCounts['off'], $warmCounts['on']))
$reportLines.Add('')

if ($BaselineOnly) {
    if ($offSpecs.Count) {
        $sumOut = Invoke-Summarize (@('--markdown') + $sheetArgs + $offSpecs)
        foreach ($l in @($sumOut)) { $reportLines.Add("$l") }
    } else {
        $reportLines.Add("No successful baseline runs recorded.")
    }
} else {
    if ($offSpecs.Count -and $onSpecs.Count) {
        $sumOut = Invoke-Summarize (@('--ab', '--markdown') + $sheetArgs + @('--off') + $offSpecs + @('--on') + $onSpecs)
        # The summarizer exits 3 when the arms are not comparable (MIXED
        # CONDITIONS, ARMS DIFFER, NOT DECLARED). Dropping it here made an A/B
        # that cannot be compared read as success to anything looking at the
        # exit status, which is how the harness's own gates judge a run.
        if ($LASTEXITCODE -ne 0) { $script:notComparable = $LASTEXITCODE }
        foreach ($l in @($sumOut)) { $reportLines.Add("$l") }
    } else {
        $reportLines.Add("Incomplete A/B: off=$($offSpecs.Count) run(s), on=$($onSpecs.Count) run(s).")
        # An A/B with one arm missing is not a verdict either: there is no
        # second arm to compare against. Its own code, so a caller can tell it
        # from the summarizer's "the arms are not comparable" (3).
        $script:notComparable = 4
        $script:incomplete = $true
    }
}

$failedSlots = @($records | Where-Object { -not $_.Ok })
if ($failedSlots.Count) {
    $reportLines.Add('')
    $reportLines.Add('#### Rejected / failed slots (excluded from arm medians)')
    foreach ($f in $failedSlots) {
        $fLog = if ($f.Result -and $f.Result.Log) { $f.Result.Log } else { 'no log' }
        $fWin = if ($f.Result -and $f.Result.From -and $f.Result.To) { "$($f.Result.From)-$($f.Result.To) UTC" } else { 'no window' }
        $reportLines.Add(('- slot #{0} (`{1}`): `{2}` (log: `{3}`, window: `{4}`)' -f $f.Slot, $f.Arm, $f.Reason, $fLog, $fWin))
    }
}

$reportPath = Join-Path $logsDirResolved ("ab-{0}-{1}-{2}.md" -f $Task, $Scene, $stamp)
Set-Content -LiteralPath $reportPath -Value ($reportLines -join "`n") -Encoding utf8
Write-Host ""
Write-Host ($reportLines -join "`n")
Write-Host ""
Write-Host "REPORT saved to: $reportPath"
if ($script:notComparable) {
    # Only 3 means "the arms cannot be compared"; any other code is the
    # summarizer failing for another reason, and saying "not comparable" for
    # it would name the wrong problem.
    $why = if ($script:incomplete) {
        'incomplete A/B: one arm has no accepted run'
    } elseif ($script:notComparable -eq 3) {
        'the arms are not comparable (MIXED CONDITIONS, ARMS DIFFER or NOT DECLARED in the report)'
    } else {
        'the summarizer failed; see its message above'
    }
    Write-Host "A/B REPORT NOT A VERDICT ($why), exit $script:notComparable"
    exit $script:notComparable
}
