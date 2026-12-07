<#
  auto-run.ps1 - unattended measurement runner for the larp fork
  (Porto task M26; adapted from moesuito-dev/victory-native tools/measure/auto-run.ps1 at commit
  de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Incorporates the four larp harness adjustments from moesuito-dev/porto#604:
    1. Targets the larp process (while refusing to launch if either larp or victory is already running).
    2. Reads larp_gpu::host frame lines (with fallback support for victory_gpu::host).
    3. Sends Shift (configurable via -LoadKey) on the start screen instead of Enter.
    4. Runs larp.exe via control.cmd with Series X (frame generation off), arm LARP_* switches, and
       NO_COLOR=1, writing logs, boot/window/memory CSVs, and contact sheets where the harness expects.

  Warm check (M26 item 3): checks larp_gpu::host's "without a host pipeline (N being made)" counter
  (peak gauge), larp_gpu::pipeline::blobs' cumulative "made_without=" delta (diagnostics builds),
  and E21's mid-game pipeline/shader translation probe (LARP_E21_PROBE=1, PR #15) inside [m0, m1].
  Until E21's probe is active, every run prints that "being made" does not see the mid-game shader
  translation path.

  Usage:
    pwsh -NoProfile -File tools/measure/auto-run.ps1 -Scene street -MeasureSec 300 -ShotEverySec 15
    pwsh -NoProfile -File tools/measure/auto-run.ps1 -RestoreSave <save> -Binary <larp.exe> -Game <title.exe>
#>
[CmdletBinding()]
param(
    [string]$Bat = '',
    [int]$SettleSec = 30,
    [int]$MeasureSec = 90,
    [int]$SceneDraws = 300,
    [int]$LoadTimeoutSec = 300,
    # Opt-in smoke preset (M24). Never counts as a measured result.
    [switch]$Fast,
    [string]$Shots = '',
    [int]$ShotEverySec = 0,
    [string]$HoldKey = '',
    # Start-screen load key sent while draws < 50 (larp uses Shift; porto#604 item 3).
    [string]$LoadKey = 'Shift',
    [string]$Scene = '',
    [string]$Steps = '',
    [string]$ScenesFile = '',
    [string]$ScenesDir = '',
    [string]$Interactive = '',
    [switch]$InteractiveFromLaunch,
    [int]$InteractiveIdleSec = 600,
    [int]$MarkDraws = 0,
    [double]$MarkHoldSec = 0,
    [int]$MarkTimeoutSec = 0,
    [int]$MarkTries = 0,
    [string]$ArmFile = '',
    # Series X is the main measured build in the larp fork (ADR 0004, ADR 0052).
    [ValidateSet('', 'series-s', 'series-x')][string]$Console = '',
    [string]$DataRoot = '',
    [switch]$KeepSaves,
    [string]$RestoreSave = '',
    [string]$CacheDir = '',
    [string]$DataDir = '',
    [switch]$Windowed,
    [switch]$Borderless,
    [switch]$WindowedKeepWait,
    [int]$SwitchAfterSceneSec = 0,
    [string]$Ledger = '',
    [ValidateSet('smoke', 'ab', 'probe', 'checkpoint', 'loads', 'other')][string]$Kind = 'other',
    [string]$Label = '',
    [string]$Note = '',
    [string]$Sha = '',
    [string]$Config = '',
    [string]$LogsDir = '',
    [string]$Binary = '',
    [string]$Game = '',
    [string]$WorkDir = '',
    [string]$ShaderReplaceDir = '',
    [string]$FsrPath = '',
    [string]$DlssPath = '',
    [ValidateSet(30, 40, 60, 120, 240)][int]$FrameRate = 60,
    [ValidateSet('off', 'on', 'boost')][string]$Reflex = 'off',
    [string]$Switches = '',
    [int]$CompilerWaitSec = 900,
    [switch]$NoBootSample,
    [switch]$NoMemSample,
    [switch]$PresentMon,
    [string]$PresentMonExe = '',
    [ValidateSet('stream-obs-parsec', 'stream-ndi', 'stream-ndi-parsec', 'clean', 'any')][string]$Condition = 'any'
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'LoadLedger.ps1')
. (Join-Path $PSScriptRoot 'Harness.ps1')
. (Join-Path $PSScriptRoot 'MachineQueue.ps1')
. (Join-Path $PSScriptRoot 'FocusGuard.ps1')
. (Join-Path $PSScriptRoot 'SceneSteps.ps1')
. (Join-Path $PSScriptRoot 'WindowSwitch.ps1')
. (Join-Path $PSScriptRoot 'PresentMon.ps1')

$pmExe = $null
if ($PresentMon) {
    $pmExe = Find-PresentMon $PresentMonExe
    if (-not $pmExe) { throw '-PresentMon: PresentMon executable not found (pass -PresentMonExe, set LARP_PRESENTMON, or put PresentMon*.exe on PATH)' }
}
$control = -not $Bat
if ($control) { $Bat = Join-Path $PSScriptRoot 'control.cmd' }
elseif ($Console) { throw '-Console applies only to the control launcher (without -Bat): a custom launcher picks its own console' }
if (-not (Test-Path -LiteralPath $Bat)) { throw "launcher not found: $Bat" }
if ($KeepSaves -and -not $DataRoot) { throw '-KeepSaves requires an isolated -DataRoot: real saves must never evolve without restore' }

$loadKeyObj = Get-SceneKey $LoadKey

$cacheDirBefore = $env:LARP_CACHE_DIR
$setLarpCacheDir = $false
$dataDirBefore = $env:LARP_DATA_DIR
$setLarpDataDir = $false
$skipBinkBefore = $env:LARP_SKIP_BINK
$wantLarpDataDir = ''
if ($DataRoot) {
    if (-not (Test-Path -LiteralPath $DataRoot)) { throw "isolated data folder not found: $DataRoot" }
    $title = Get-ChildItem -LiteralPath $DataRoot -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^[0-9A-Fa-f]{8}$' } | Select-Object -First 1
    if (-not $title) { throw "isolated data folder has no title directory (<8 hex>): $DataRoot" }
    $real = Get-HarnessConfig -Config $Config -Bat $Bat -LogsDir $LogsDir -ScenesDir $ScenesDir
    $bad = Test-IsolatedDataRoot -DataRoot $DataRoot -RealDataDir $real.DataDir -Protected @($real.RestoreSave, $real.ScenesDir, $real.SavesKeep)
    if ($bad) { throw "-DataRoot refused: $bad" }
    $DataDir = $title.FullName
    $wantLarpDataDir = $DataRoot
}

$cfg = Get-HarnessConfig -Config $Config -Bat $Bat -LogsDir $LogsDir -CacheDir $CacheDir -DataDir $DataDir -RestoreSave $RestoreSave `
    -ScenesDir $ScenesDir -Binary $Binary -Game $Game -WorkDir $WorkDir -ShaderReplaceDir $ShaderReplaceDir `
    -FsrPath $FsrPath -DlssPath $DlssPath
$larpDataRoot = if ($wantLarpDataDir) { $wantLarpDataDir } else { Resolve-LarpDataRoot $cfg.DataDir }

# Read the Scene parameter once into $sceneName; keep the load timestamp in $sceneAt
# so PowerShell's case-insensitive [string]$Scene parameter constraint never coerces it.
$sceneName = $Scene
if ($Fast) {
    if ($sceneName -or $Steps -or $Interactive) { throw '-Fast is for plain loads only: cannot combine with -Scene, -Steps, or -Interactive' }
    if ($KeepSaves) { throw '-Fast uses a fixed save: cannot combine with -KeepSaves' }
    if ($SwitchAfterSceneSec -gt 0) { throw '-Fast cannot combine with -SwitchAfterSceneSec' }
    if (-not $PSBoundParameters.ContainsKey('Kind')) { $Kind = 'smoke' }
    elseif ($Kind -ne 'smoke') { throw "-Fast is smoke-only: -Kind $Kind is not allowed" }
    if (-not $RestoreSave) { $RestoreSave = $cfg.RestoreSave }
    if (-not $RestoreSave) { throw '-Fast needs a fixed save: pass -RestoreSave or set RestoreSave in harness.psd1' }
    if (-not $PSBoundParameters.ContainsKey('SettleSec')) { $SettleSec = 5 }
    if (-not $PSBoundParameters.ContainsKey('MeasureSec')) { $MeasureSec = 15 }
    if (-not $PSBoundParameters.ContainsKey('LoadTimeoutSec')) { $LoadTimeoutSec = 120 }
    $NoBootSample = $true
    $Note = (@('fast preset: -Fast (smoke only; not a measured run; no boot sampler)', $Note) | Where-Object { $_ }) -join ' / '
    Write-Host 'WARNING: -Fast smoke preset (LARP_SKIP_BINK=1, settle 5 s, window 15 s, load timeout 120 s, no boot sampler); NOT valid for A/B or visual verdicts'
}

$sceneDef = $null; $sceneSave = ''; $sceneChecks = @{}; $sceneInScene = ''
if ($sceneName) {
    $sceneDef = Get-Scene -Name $sceneName -Path $ScenesFile
    foreach ($k in 'HoldKey', 'Steps', 'SettleSec', 'MeasureSec', 'ShotEverySec', 'SceneDraws', 'LoadTimeoutSec') {
        if (-not $PSBoundParameters.ContainsKey($k)) { Set-Variable -Name $k -Value $sceneDef[$k] }
    }
    if (-not $PSBoundParameters.ContainsKey('RestoreSave')) { $sceneSave = Resolve-SceneSave $sceneDef $cfg.RestoreSave $cfg.ScenesDir; $RestoreSave = $sceneSave }
    else { $sceneSave = $RestoreSave }
    # Verify frozen save digest whenever the scene defines one, including with explicit -RestoreSave (ADR 0022).
    if (-not $KeepSaves) { Assert-SceneSaveDigest $sceneDef $RestoreSave }
    if (-not $Console -and $sceneDef.Console) { $Console = "$($sceneDef.Console)" }
    $realScene = if ($sceneDef.AliasOf) { $sceneDef.AliasOf } else { $sceneName }
    $Label = Resolve-SceneLabel $realScene $(if ($Console) { $Console } else { 'series-x' }) $Label
    $sceneChecks = $sceneDef.Checks; $sceneInScene = "$($sceneDef.InScene)"
    if ($sceneDef.AliasOf) { Write-Host "scene $sceneName = $($sceneDef.AliasOf)" }
    if (-not $Shots) { $Shots = Join-Path (Join-Path $cfg.LogsDir 'shots') ("m26-{0}-{1:yyyyMMdd-HHmmss}" -f $sceneName, (Get-Date).ToUniversalTime()) }
    Write-Host ("scene {0}: save {1}; hold-key {2}; steps '{3}'; settle {4} s; measure {5} s; valid when: {6}" -f $sceneName, $RestoreSave,
        $(if ($HoldKey) { $HoldKey } else { '-' }), $Steps, $SettleSec, $MeasureSec, $sceneDef.Valid)
}
if ($Interactive -and -not $Shots) { $Shots = Join-Path (Join-Path $cfg.LogsDir 'shots') ("m26-interactive-{0:yyyyMMdd-HHmmss}" -f (Get-Date).ToUniversalTime()) }
$consoleName = if ($Console) { $Console } else { 'series-x' }
if ($consoleName -eq 'series-s') {
    Write-Host 'NOTE: Series S profile requested (not the main Series X build; label any row as Series S per AGENTS.md rule 4)'
}

$drawMark = $null; $markNote = ''; $manualNote = ''; $script:validity = ''; $script:validityNote = ''
if ($sceneDef -and $sceneDef.DrawMark) {
    $drawMark = @{
        Draws      = $(if ($MarkDraws) { $MarkDraws } else { [int]$sceneDef.DrawMark.Draws })
        HoldSec    = $(if ($MarkHoldSec) { $MarkHoldSec } else { [double]$sceneDef.DrawMark.HoldSec })
        TimeoutSec = $(if ($MarkTimeoutSec) { $MarkTimeoutSec } else { [int]$sceneDef.DrawMark.TimeoutSec })
        Tries      = $(if ($MarkTries) { $MarkTries } else { [int]$sceneDef.DrawMark.Tries })
    }
    foreach ($st in (ConvertFrom-SceneSteps $sceneDef.Reload)) {
        if (($st.Op -in @('expect', 'seek')) -and -not $sceneChecks.ContainsKey($st.Check)) { throw "scene Reload needs check $($st.Check)" }
    }
}

$stepList = ConvertFrom-SceneSteps $Steps
foreach ($st in $stepList) {
    if (($st.Op -in @('expect', 'seek')) -and -not $sceneChecks.ContainsKey($st.Check)) { throw "step '$($st.Op) $($st.Check)' requires a -Scene with that check in Checks" }
    if ($st.Op -eq 'end') { throw "'end' is only allowed in interactive mode" }
}
$stepParts = Split-SceneSteps $stepList

if ($Windowed -and $WindowedKeepWait) { throw '-Windowed and -WindowedKeepWait are mutually exclusive' }
if ($SwitchAfterSceneSec -lt 0) { throw "-SwitchAfterSceneSec must be >= 0, not $SwitchAfterSceneSec" }
if ($SwitchAfterSceneSec -gt 0) {
    if ($Windowed -or $WindowedKeepWait) { throw '-SwitchAfterSceneSec cannot combine with -Windowed or -WindowedKeepWait' }
    if ($sceneName -or $stepList.Count -or $Interactive) { throw '-SwitchAfterSceneSec is only for plain loads (no -Scene, -Steps, or -Interactive)' }
    if ($SwitchAfterSceneSec -gt $SettleSec) { throw "-SwitchAfterSceneSec ($SwitchAfterSceneSec) must be <= -SettleSec ($SettleSec)" }
}
$requestedWindowMode = Get-RequestedWindowMode -Windowed:$Windowed -KeepWait:$WindowedKeepWait -LateSec $SwitchAfterSceneSec

$heldKeys = New-Object System.Collections.Generic.List[object]
$logs = $cfg.LogsDir
$binDir = $cfg.LockDir
if (-not (Test-Path -LiteralPath $logs)) { New-Item -ItemType Directory -Force -Path $logs | Out-Null }
if (-not (Test-Path -LiteralPath $binDir)) { New-Item -ItemType Directory -Force -Path $binDir | Out-Null }
if ($RestoreSave -and -not $cfg.DataDir) { throw 'where is the title data folder? Pass -DataDir or set DataDir in harness.psd1' }

if ($control) {
    if (-not $cfg.Binary -or -not $cfg.Game) { throw 'control launcher needs larp.exe and the title executable: pass -Binary and -Game, or set Binary and Game in harness.psd1' }
    if (-not $cfg.CacheDir) { throw 'control launcher requires an explicit CacheDir (LARP_CACHE_DIR): pass -CacheDir or set CacheDir in harness.psd1 (never fall back to %LOCALAPPDATA%)' }
    if (-not $cfg.DataDir -or -not $larpDataRoot) { throw 'control launcher requires an explicit DataDir (parent sets LARP_DATA_DIR): pass -DataDir or set DataDir in harness.psd1 (never fall back to %LOCALAPPDATA%)' }
    if (Test-UnderLocalAppData $cfg.CacheDir) { throw "control launcher refuses CacheDir under %LOCALAPPDATA% ('$($cfg.CacheDir)'): set CacheDir outside %LOCALAPPDATA% in harness.psd1 or pass -CacheDir" }
    if ((Test-UnderLocalAppData $cfg.DataDir) -or (Test-UnderLocalAppData $larpDataRoot)) { throw "control launcher refuses DataDir under %LOCALAPPDATA% ('$($cfg.DataDir)'): set DataDir outside %LOCALAPPDATA% in harness.psd1 or pass -DataDir" }
    $harnessSwitches = if ($Fast) { (@($Switches, 'LARP_SKIP_BINK=1') | Where-Object { $_ }) -join ';' } else { $Switches }
    $effectiveFsrPath = if ($cfg.FsrPath) { $cfg.FsrPath } else { [string]$env:LARP_FSR_PATH }
    $effectiveDlssPath = if ($cfg.DlssPath) { $cfg.DlssPath } else { [string]$env:LARP_DLSS_PATH }
    [void](Assert-ControlUpscalerReady -Switches $harnessSwitches -FsrPath $effectiveFsrPath)
    $env:HARNESS_BINARY = $cfg.Binary
    $env:HARNESS_GAME = $cfg.Game
    $env:HARNESS_LOGS = $logs
    $env:HARNESS_CACHE_DIR = $cfg.CacheDir
    $env:HARNESS_DATA_DIR = $larpDataRoot
    $env:HARNESS_WORKDIR = $cfg.WorkDir
    $env:HARNESS_SHADER_REPLACE = $cfg.ShaderReplaceDir
    $env:HARNESS_FSR_PATH = $effectiveFsrPath
    $env:HARNESS_DLSS_PATH = $effectiveDlssPath
    $env:HARNESS_FRAME_RATE = [string]$FrameRate
    $env:HARNESS_REFLEX = $Reflex
    $env:HARNESS_SWITCHES = $harnessSwitches
    $env:HARNESS_SHA = $Sha
    $env:HARNESS_CONSOLE = $consoleName
    if ($Note) { $env:HARNESS_NOTE = $Note } else { $env:HARNESS_NOTE = '' }
    $exePath = $cfg.Binary
} else {
    $exePath = Get-LauncherExe $Bat
}
if (-not $Ledger) { $Ledger = Join-Path $logs 'load-ledger.csv' }
Write-Host ("harness: logs {0}; locks {1}; cache {2}; data {3}; console {4}; load-key {5}{6}" -f $logs, $binDir,
    $(if ($cfg.CacheDir) { $cfg.CacheDir } else { '?' }),
    $(if ($cfg.DataDir) { $cfg.DataDir } else { '?' }), $consoleName, $loadKeyObj.Name,
    $(if ($cfg.Config) { "; config $($cfg.Config)" } else { '' }))

$warnings = New-Object System.Collections.Generic.List[string]
$renamed = if ($exePath) { Test-ExeRenamed ([System.IO.Path]::GetFileName($exePath)) $Ledger } else { '' }
if ($renamed) { $warnings.Add("NEW EXECUTABLE: $renamed"); Write-Host "WARNING: NEW EXECUTABLE - $renamed" }

[byte]$holdVk = 0; [byte]$holdScan = 0; [uint32]$holdExt = 0
if ($HoldKey) { $hk = Get-SceneKey $HoldKey; $holdVk = $hk.Vk; $holdScan = $hk.Scan; $holdExt = if ($hk.Ext) { 1 } else { 0 } }

Add-Type -AssemblyName System.Drawing
if (-not ('LarpHarnessNative.U' -as [type])) {
    Add-Type -Namespace LarpHarnessNative -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
public struct RECT { public int Left, Top, Right, Bottom; }
public struct POINT { public int X, Y; }
'@
}

$script:focusStamped = $false; $script:focusWarned = $false; $script:switchEvents = ''
function Focus-Window([IntPtr]$h) {
    $first = if (-not $script:focusStamped) { $script:focusStamped = $true; New-WindowEvent 'focus-before' } else { $null }
    $fg = [LarpHarnessNative.U]::GetForegroundWindow()
    $p = 0
    $fgThread = [LarpHarnessNative.U]::GetWindowThreadProcessId($fg, [ref]$p)
    $me = [LarpHarnessNative.U]::GetCurrentThreadId()
    [void][LarpHarnessNative.U]::AttachThreadInput($me, $fgThread, $true)
    [LarpHarnessNative.U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [LarpHarnessNative.U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
    [void][LarpHarnessNative.U]::ShowWindow($h, 9)
    $ok = [LarpHarnessNative.U]::SetForegroundWindow($h)
    [void][LarpHarnessNative.U]::AttachThreadInput($me, $fgThread, $false)
    if ($first) { Write-WindowEvents @($first, (New-WindowEvent 'focus-after' "SetForegroundWindow $ok")) $script:switchEvents }
    if (-not $ok -and -not $script:focusWarned) {
        $script:focusWarned = $true
        Write-Host 'WARNING: SetForegroundWindow returned False (larp ignores keyboard input without foreground focus; run on an active interactive desktop)'
    }
    return $ok
}
[void][LarpHarnessNative.U]::SetProcessDPIAware()

function Shot([IntPtr]$h, [string]$path) {
    $r = New-Object LarpHarnessNative.U+RECT
    [void][LarpHarnessNative.U]::GetClientRect($h, [ref]$r)
    $o = New-Object LarpHarnessNative.U+POINT
    [void][LarpHarnessNative.U]::ClientToScreen($h, [ref]$o)
    $w = $r.Right - $r.Left; $hh = $r.Bottom - $r.Top
    if ($w -le 0 -or $hh -le 0) { Write-Host "no client rect for $path"; return }
    $bmp = New-Object System.Drawing.Bitmap $w, $hh
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($o.X, $o.Y, 0, 0, $bmp.Size)
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $sum = 0.0; $n = 0; $peak = 0
    for ($gy = 4; $gy -lt 14; $gy++) { for ($gx = 0; $gx -lt 24; $gx++) {
        $c = $bmp.GetPixel([int](($gx + 0.5) * $w / 24), [int](($gy + 0.5) * $hh / 14))
        $sum += 0.299 * $c.R + 0.587 * $c.G + 0.114 * $c.B; $n++
        $m = [Math]::Max($c.R, [Math]::Max($c.G, $c.B)); if ($m -gt $peak) { $peak = $m }
    } }
    $luma = if ($n) { $sum / $n } else { 0 }
    $g.Dispose(); $bmp.Dispose()
    Write-Host ("screenshot {0} ({1}x{2}) {3:HH:mm:ss} UTC luma={4:N1}{5}" -f $path, $w, $hh, (Get-Date).ToUniversalTime(), $luma, $(if ($luma -lt 4) { '  WARNING: BLACK FRAME' } else { '' }))
    [pscustomobject]@{ Luma = [double]$luma; Peak = [int]$peak }
}

# Pure black-frame verdict helper (12-level history; luma < 4 or peak < 8 is black; AfterLit = black && !last).
function Measure-ShotLevel {
    [CmdletBinding()]
param([object[]]$Levels = @(), [double]$Luma, [int]$Peak, [bool]$LastBlack = $false, [int]$Limit = 12)
    $series = [System.Collections.Generic.List[int]]::new()
    foreach ($l in @($Levels)) { if ($null -ne $l) { [void]$series.Add([int]$l) } }
    [void]$series.Add([int]$Peak)
    while ($series.Count -gt $Limit) { $series.RemoveAt(0) }
    $byLuma = $Luma -lt 4; $byPeak = $Peak -lt 8
    [pscustomobject]@{
        Levels = $series.ToArray(); Luma = $Luma; Peak = $Peak; ByLuma = $byLuma; ByPeak = $byPeak
        Black = ($byLuma -or $byPeak); AfterLit = (($byLuma -or $byPeak) -and -not $LastBlack)
    }
}

function Format-BlackWarning([int]$Index, [datetime]$At, [object]$Verdict, [string]$SinceBuild = '', [bool]$SawLit = $true) {
    $ci = [cultureinfo]::InvariantCulture
    $peaks = @(foreach ($l in @($Verdict.Levels)) { ([int]$l).ToString('0', $ci) }) -join ','
    $what = if ($SawLit) { 'after lit' } else { 'initial' }
    return ('WARNING: BLACK FRAME {0}: shot #{1} {2:HH:mm:ss} UTC luma={3} (below 4: {4}) peak={5} (below 8: {6}) peaks=[{7}] since_build_s={8}' -f
        $what, $Index, $At.ToUniversalTime(), ([double]$Verdict.Luma).ToString('0.0', $ci), $(if ($Verdict.ByLuma) { 'yes' } else { 'no' }),
        ([int]$Verdict.Peak), $(if ($Verdict.ByPeak) { 'yes' } else { 'no' }), $peaks, $(if ($SinceBuild) { $SinceBuild } else { '?' }))
}

function Add-ShotLevel([object]$Shot, [string]$SinceBuild = '') {
    $v = Measure-ShotLevel -Levels $script:shotLevels -Luma $Shot.Luma -Peak $Shot.Peak -LastBlack $script:lastShotBlack
    $script:shotLevels = $v.Levels; $script:lastShotBlack = $v.Black; $script:shotIndex++
    if (-not $v.Black) { $script:sawLit = $true; return $v }
    $script:blackFrames++
    if (-not $v.AfterLit) { return $v }
    $at = (Get-Date).ToUniversalTime()
    if ($script:sawLit -and -not $script:firstAfterLit) { $script:firstAfterLit = $at }
    Write-Host (Format-BlackWarning -Index $script:shotIndex -At $at -Verdict $v -SinceBuild $SinceBuild -SawLit $script:sawLit)
    return $v
}

function Press-LoadKey {
    $e = New-WindowEvent 'load-key' $loadKeyObj.Name
    $downFlags = [uint32]$(if ($loadKeyObj.Ext) { 1 } else { 0 })
    $upFlags = $downFlags -bor 2
    [LarpHarnessNative.U]::keybd_event($loadKeyObj.Vk, $loadKeyObj.Scan, $downFlags, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
    [LarpHarnessNative.U]::keybd_event($loadKeyObj.Vk, $loadKeyObj.Scan, $upFlags, [UIntPtr]::Zero)
    Write-WindowEvents @($e) $script:switchEvents
}

function Last-Draws([string]$logPath) {
    $line = Get-Content -LiteralPath $logPath -Tail 400 -ErrorAction SilentlyContinue |
        Where-Object { $_ -match '(?:larp|victory)_gpu::host: [0-9.]+ fps, .* ([0-9]+) draws/frame' } | Select-Object -Last 1
    if ($line -and $line -match ' ([0-9]+) draws/frame') { return [int]$Matches[1] }
    return -1
}

function Test-LogPipelineHold([string]$logPath) {
    try {
        $text = Read-Shared $logPath
        if (-not $text) { return $false }
        return (Test-StartupPipelineHold ($text -split "`r?`n"))
    } catch { return $false }
}

function Test-InUtcWindow([string]$t, [string]$a, [string]$b) {
    if ($a -gt $b) { return ($t -ge $a -or $t -le $b) }
    return ($t -ge $a -and $t -le $b)
}

if ($ArmFile) { Remove-Item -LiteralPath $ArmFile -Force -ErrorAction SilentlyContinue }
$launched = $false; $log = $null; $sceneAt = $null; $winSwitch = $null; $exitedEarly = $false; $failure = ''
$cacheState = ''; $ledgerCache = ''; $cacheLine = ''; $pipelinesMade = 0; $e21ProbeVal = 'absent'; $sheetOut = 'none'; $memFinalPath = 'none'
$pinnedSettings = $null
$guard = $null
$sampler = $null; $sampleTmp = Join-Path $logs "boot-sample-run-$PID.csv"; $sampleStop = "$sampleTmp.stop"; $sampleReady = "$sampleTmp.ready"
$winSampler = $null; $winTmp = Join-Path $logs "window-sample-run-$PID.csv"; $winStop = "$winTmp.stop"; $winReady = "$winTmp.ready"
$memSampler = $null; $memTmp = Join-Path $logs "mem-sample-run-$PID.csv"; $memStop = "$memTmp.stop"; $memReady = "$memTmp.ready"
$m0 = $null; $m1 = $null
$q0 = $null; $q1 = $null
$pmCapture = $null; $pmTmp = Join-Path $logs "presentmon-run-$PID.csv"
$turn = $null
$sceneRestored = $false
$backupDigest = if (($sceneName -or $Interactive) -and $cfg.RestoreSave) { Get-SaveDigest $cfg.RestoreSave } else { '' }

if ($control -and (Test-RunningAsAdmin)) {
    throw 'control launcher refuses to run as Administrator: GPU drivers keep a separate shader cache under elevation (close this elevated shell and run from a standard user terminal)'
}

try {
    if ($larpDataRoot -and $Switches -notmatch '(?i)(?:^|;)\s*LARP_DATA_DIR=') {
        $env:LARP_DATA_DIR = $larpDataRoot
        $setLarpDataDir = $true
    }
    if ($cfg.CacheDir -and $Switches -notmatch '(?i)(?:^|;)\s*LARP_CACHE_DIR=') {
        $env:LARP_CACHE_DIR = $cfg.CacheDir
        $setLarpCacheDir = $true
    }
    $turn = Enter-MachineTurn -LockDir $binDir -Kind run -Note "auto-run $([System.IO.Path]::GetFileName($Bat))"

    $found = @(Get-Interference)
    if ($found.Count) {
        $warnings.Add("INTERFERENCE at start: $($found -join ', ')")
        Write-Host "WARNING: INTERFERENCE - running alongside the run: $($found -join ', ')"
        if ($found -match '^build:') {
            Write-Host 'WARNING: compiler running without a lock; waiting for it to finish'
            $left = @(Wait-CompilerFree -TimeoutSec $CompilerWaitSec)
            if ($left.Count) { throw "an unqueued build ran for $CompilerWaitSec s inside MEASURING.lock ($($left -join ', ')); released lock without measuring" }
        }
    }

    $runningGames = @(Get-RunningGameProcesses)
    if ($runningGames.Count) {
        $names = ($runningGames | ForEach-Object { "$($_.ProcessName)($($_.Id))" }) -join ', '
        throw "a game process is already running ($names); close it first"
    }

    if ($RestoreSave -and -not $KeepSaves) {
        $src = Join-Path $RestoreSave 'saves'
        if (-not (Test-Path $src)) { throw "save backup not found: $src" }
        $dst = Join-Path $cfg.DataDir 'saves'
        $keep = $cfg.SavesKeep
        & robocopy $dst (Join-Path $keep 'saves') /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
        & robocopy $src $dst /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
        if ($LASTEXITCODE -ge 8) { throw "robocopy failed restoring save ($LASTEXITCODE)" }
        Write-Host "save restored from $RestoreSave"
        $playerDir = Get-ChildItem -LiteralPath $src -Recurse -Directory -Filter 'v*' -ErrorAction SilentlyContinue | Where-Object { $_.Parent.Name -like 'Player~*' } | Select-Object -First 1
        $script:playerNote = if ($playerDir) { "player $($playerDir.Name)" } else { 'no player container' }
        if ($sceneName -or $Interactive) { $sceneRestored = $true }
    }

    if ($control) {
        $pinnedSettings = Enter-PinnedSettingsIni $cfg.DataDir
        Write-Host ("settings.ini pinned at {0} (restored in finally; previous: {1})" -f $pinnedSettings.Path, $(if ($pinnedSettings.Existed) { Split-Path -Leaf $pinnedSettings.BackupPath } else { 'none' }))
    }

    $pre = $null
    try { $pre = Test-PreBoot -Expected $Condition } catch { Write-Host "WARNING: pre-boot check failed: $_" }
    if ($pre) {
        Write-Host ("PRE-BOOT {0}: {1}{2}" -f $(if ($pre.Ok) { 'ok' } else { 'NO' }), $pre.Text, $(if ($pre.Reason) { " - $($pre.Reason)" } else { '' }))
        if (-not $pre.Ok -and $Condition -ne 'any') {
            throw "PRE-BOOT SKIPPED: condition $Condition$(if ($Condition -like 'stream-*') { ' (machine A streaming condition; contributors pass -Condition clean)' }) is not met: $($pre.Reason)"
        }
    }

    if (-not $NoBootSample) {
        Remove-Item -LiteralPath $sampleTmp, $sampleStop, $sampleReady -Force -ErrorAction SilentlyContinue
        $sArgs = '-NoProfile -File "{0}" -Out "{1}" -StopFile "{2}" -Ready "{3}" -Game larp -MaxSec {4}' -f (Join-Path $PSScriptRoot 'boot-sampler.ps1'),
            $sampleTmp, $sampleStop, $sampleReady, ($LoadTimeoutSec + 120)
        $sampler = Start-Process -FilePath 'pwsh' -ArgumentList $sArgs -WindowStyle Hidden -PassThru
        for ($i = 0; $i -lt 60 -and -not (Test-Path -LiteralPath $sampleReady); $i++) { Start-Sleep -Milliseconds 250 }
        if (-not (Test-Path -LiteralPath $sampleReady)) { $warnings.Add('boot sampler was not ready within 15 s'); Write-Host 'WARNING: boot sampler was not ready within 15 s' }
    }

    $before = @(Get-ChildItem $logs -Filter 'log*.txt' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name)
    $t0 = Get-Date
    $sinceInfo = Get-SinceBuildInfo $binDir $t0.ToUniversalTime()
    $sinceBuild = if ($null -eq $sinceInfo.Seconds) { '' } else { [string]$sinceInfo.Seconds }
    if ($Fast -and -not $control) { $env:LARP_SKIP_BINK = '1' }
    Start-Process -FilePath 'cmd.exe' -ArgumentList "/c `"`"$Bat`" < NUL`"" -WindowStyle Minimized | Out-Null
    $launched = $true

    for ($i = 0; $i -lt 60 -and -not $log; $i++) {
        Start-Sleep -Seconds 1
        $new = Get-ChildItem $logs -Filter 'log*.txt' -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Name } | Sort-Object LastWriteTime | Select-Object -Last 1
        if ($new) { $log = $new.FullName }
    }
    if (-not $log) { throw 'new log file did not appear within 60 s' }
    Write-Host "log: $log"

    $proc = $null
    $gameWindow = Wait-GameWindow -Tries 120 -ProcessName 'larp'
    if ($gameWindow) { $proc = $gameWindow.Process }
    if (-not $proc) { throw 'larp.exe window did not appear within 120 s' }

    # Start unelevated memory and VRAM sampler targeting the launched larp PID.
    if (-not $NoMemSample) {
        Remove-Item -LiteralPath $memTmp, $memStop, $memReady -Force -ErrorAction SilentlyContinue
        $mArgs = '-NoProfile -File "{0}" -Out "{1}" -StopFile "{2}" -Ready "{3}" -ProcessId {4} -EverySec 2 -MaxSec {5}' -f (Join-Path $PSScriptRoot 'sysmem-sampler.ps1'),
            $memTmp, $memStop, $memReady, $proc.Id, ($LoadTimeoutSec + $SettleSec + $MeasureSec + 600)
        $memSampler = Start-Process -FilePath 'pwsh' -ArgumentList $mArgs -WindowStyle Hidden -PassThru
        for ($i = 0; $i -lt 40 -and -not (Test-Path -LiteralPath $memReady); $i++) { Start-Sleep -Milliseconds 250 }
        if (-not (Test-Path -LiteralPath $memReady)) { $warnings.Add('memory/VRAM sampler was not ready within 10 s'); Write-Host 'WARNING: memory/VRAM sampler was not ready within 10 s' }
    }

    $script:switchEvents = Get-SwitchEventPath $log
    if ($WindowedKeepWait) {
        $winSwitch = Invoke-WindowSwitch -Window $proc.MainWindowHandle -Windowed -KeepWait -DetectedAt $gameWindow.At -EventFile $script:switchEvents
    } elseif ($SwitchAfterSceneSec -gt 0) {
        $winSwitch = Invoke-WindowSwitch -Window $proc.MainWindowHandle -Windowed -StartDetail "windowed until the scene + $SwitchAfterSceneSec s" -DetectedAt $gameWindow.At -EventFile $script:switchEvents
        $winSwitch.Mode = 'windowed-late'
    } else {
        $winSwitch = Invoke-WindowSwitch -Window $proc.MainWindowHandle -Windowed:$Windowed -DetectedAt $gameWindow.At -EventFile $script:switchEvents
    }

    function Invoke-LateSwitch($Api = $null) {
        $waitMs = [int][Math]::Max(0, $SwitchAfterSceneSec * 1000 - ([DateTime]::UtcNow - $sceneAt).TotalMilliseconds)
        $late = Invoke-WindowSwitch -Window $proc.MainWindowHandle -WaitMs $waitMs -StartEvent 'scene' -StartDetail "borderless switch at scene + $SwitchAfterSceneSec s (in $waitMs ms)" -DetectedAt $sceneAt -EventFile $script:switchEvents -Api $Api
        $winSwitch.Mode = $late.Mode -replace '^borderless', 'borderless-late'
        if ($late.Monitor) { $winSwitch.Monitor = $late.Monitor }
        if ($proc.HasExited) { $warnings.Add('the game had exited by the late switch'); Write-Host 'WARNING: the game had exited by the late switch' }
    }

    function Send-SceneKey($k, [bool]$down) {
        $e = if ($down -and ($k.Vk -eq $loadKeyObj.Vk -or $k.Vk -eq 0x0D)) { New-WindowEvent 'key' "$($k.Name) (scene step)" } else { $null }
        $flags = [uint32]$(if ($k.Ext) { 1 } else { 0 }); if (-not $down) { $flags = $flags -bor 2 }
        [LarpHarnessNative.U]::keybd_event($k.Vk, $k.Scan, $flags, [UIntPtr]::Zero)
        if ($e) { Write-WindowEvents @($e) $script:switchEvents }
    }

    function Grab([IntPtr]$h) {
        $r = New-Object LarpHarnessNative.U+RECT; [void][LarpHarnessNative.U]::GetClientRect($h, [ref]$r)
        $o = New-Object LarpHarnessNative.U+POINT; [void][LarpHarnessNative.U]::ClientToScreen($h, [ref]$o)
        $w = $r.Right - $r.Left; $hh = $r.Bottom - $r.Top
        if ($w -le 0 -or $hh -le 0) { return $null }
        $bmp = New-Object System.Drawing.Bitmap $w, $hh
        $g = [System.Drawing.Graphics]::FromImage($bmp); $g.CopyFromScreen($o.X, $o.Y, 0, 0, $bmp.Size); $g.Dispose()
        $bmp
    }

    $script:liveDir = ''
    function Save-Live([string]$tag = '', [switch]$Keep) {
        if ($proc.HasExited) { return $null }
        $bmp = $null
        try { $bmp = Grab $proc.MainWindowHandle } catch { Write-Host "WARNING: capture failed: $_"; return $null }
        if (-not $bmp) { return $null }
        $half = New-Object System.Drawing.Bitmap ([int]($bmp.Width / 2)), ([int]($bmp.Height / 2))
        $g = [System.Drawing.Graphics]::FromImage($half); $g.DrawImage($bmp, 0, 0, $half.Width, $half.Height); $g.Dispose()
        $name = '{0}-live-{1:HHmmss}{2}.jpg' -f $Shots, (Get-Date).ToUniversalTime(), $(if ($tag) { "-$tag" } else { '' })
        try {
            if ($Shots) { $half.Save($name, [System.Drawing.Imaging.ImageFormat]::Jpeg) }
            if ($script:liveDir) { $half.Save((Join-Path $script:liveDir 'live.jpg'), [System.Drawing.Imaging.ImageFormat]::Jpeg) }
        } catch { Write-Host "WARNING: capture failed: $_" }
        $half.Dispose()
        if ($Keep) { return $bmp }
        $bmp.Dispose(); $null
    }

    function Wait-Watched([double]$sec, [bool]$guarded) {
        $until = (Get-Date).AddSeconds($sec)
        while ((Get-Date) -lt $until -and -not $proc.HasExited) {
            $chunk = [Math]::Min(4.5, [Math]::Max(0.05, ($until - (Get-Date)).TotalSeconds))
            if ($guarded) { Wait-Guarded $chunk } else { Start-Sleep -Milliseconds ([int]($chunk * 1000)) }
            [void](Save-Live)
        }
    }

    $script:checkTag = ''
    $grabCheck = { Save-Live -tag $script:checkTag -Keep }
    $drawsNow = { Last-Draws $log }
    function Exit-Menus {
        if (-not $sceneInScene -or $proc.HasExited) { return }
        $script:checkTag = 'backout'
        $bk = Get-SceneKey 'Backspace'
        $r = Invoke-SceneBackout $sceneChecks[$sceneInScene] $grabCheck $drawsNow { Send-SceneKey $bk $true; Start-Sleep -Milliseconds 200; Send-SceneKey $bk $false; Write-Host 'backout: Backspace' }
        Write-Host $(if ($r.Ok) { "back in scene ($($r.Detail))" } else { "WARNING: still in menu after $($r.Tries) Backspace ($($r.Detail))" })
    }

    $script:stepShot = 0
    $script:shotLevels = @(); $script:lastShotBlack = $false; $script:sawLit = $false; $script:shotIndex = 0
    $script:blackFrames = 0; $script:firstAfterLit = $null
    function Invoke-SceneSteps([object[]]$list, [bool]$guarded) {
        if (-not $list.Count) { return }
        [void](Focus-Window $proc.MainWindowHandle)
        Start-Sleep -Milliseconds 500
        foreach ($s in $list) {
            if ($proc.HasExited) { return }
            switch ($s.Op) {
                'tap' {
                    for ($i = 0; $i -lt $s.Count; $i++) {
                        if ($i) { Start-Sleep -Milliseconds 600 }
                        Send-SceneKey $s.Key $true; Start-Sleep -Milliseconds $s.Ms; Send-SceneKey $s.Key $false
                    }
                    Write-Host ("step {0:HH:mm:ss} UTC: {1}{2}" -f (Get-Date).ToUniversalTime(), $s.Key.Name, $(if ($s.Count -gt 1) { " x$($s.Count)" } else { '' }))
                    Start-Sleep -Milliseconds 300
                    [void](Save-Live)
                }
                'hold' { Send-SceneKey $s.Key $true; $heldKeys.Add($s.Key); Write-Host "step: hold $($s.Key.Name)" }
                'release' { Send-SceneKey $s.Key $false; foreach ($x in @($heldKeys.ToArray() | Where-Object { $_.Name -eq $s.Key.Name })) { [void]$heldKeys.Remove($x) }; Write-Host "step: release $($s.Key.Name)" }
                'wait' { Wait-Watched $s.Sec $guarded }
                'shot' {
                    $script:stepShot++
                    if ($Shots) {
                        try {
                            $sh = Shot $proc.MainWindowHandle ("{0}-s{1:D2}.png" -f $Shots, $script:stepShot)
                            if ($sh) { [void](Add-ShotLevel $sh $sinceBuild) }
                        } catch { Write-Host "WARNING: capture failed: $_" }
                    }
                }
                'seek' {
                    $script:checkTag = "seek-$($s.Check)"
                    $sk = $s.Key; $sms = $s.Ms
                    $r = Invoke-SceneSeek $sceneChecks[$s.Check] $grabCheck $drawsNow { Send-SceneKey $sk $true; Start-Sleep -Milliseconds $sms; Send-SceneKey $sk $false; Write-Host "step: $($sk.Name) (seeking $($s.Check))" } $s.Count { Wait-Watched 6 $guarded }
                    if (-not $r.Ok) {
                        Write-Host "WARNING: CHECKPOINT $($s.Check) FAILED after $($r.Taps) taps ($($r.Detail)); backing out and closing"
                        Exit-Menus
                        throw "CHECKPOINT $($s.Check) failed: $($r.Detail)"
                    }
                    Write-Host "checkpoint $($s.Check) ok after $($r.Taps) taps ($($r.Detail))"
                }
                'expect' {
                    $script:checkTag = "expect-$($s.Check)"
                    $r = Wait-SceneExpect $sceneChecks[$s.Check] $grabCheck $drawsNow $s.Sec
                    if (-not $r.Ok) {
                        Write-Host "WARNING: CHECKPOINT $($s.Check) FAILED after $($r.Tries) captures ($($r.Detail)); backing out and closing"
                        Exit-Menus
                        throw "CHECKPOINT $($s.Check) failed: $($r.Detail)"
                    }
                    Write-Host "checkpoint $($s.Check) ok ($($r.Detail))"
                }
            }
        }
    }

    function Wait-DrawMark {
        $series = @{}
        $tries = [int]$drawMark.Tries
        for ($try = 1; $try -le $tries; $try++) {
            $t0w = (Get-Date).ToUniversalTime(); $until = (Get-Date).AddSeconds([int]$drawMark.TimeoutSec); $lastShot = Get-Date
            $series = @{}
            Write-Host ("draw mark: try {0}/{1}: waiting for {2}+ draws for {3} s, max {4} s, no input" -f $try, $tries, $drawMark.Draws, $drawMark.HoldSec, $drawMark.TimeoutSec)
            while ((Get-Date) -lt $until) {
                if ($proc.HasExited) { $script:exitedEarly = $true; throw "the game exited while waiting for the draw mark (log: $log)" }
                Start-Sleep -Seconds 2
                $tail = Get-Content -LiteralPath $log -Tail 600 -ErrorAction SilentlyContinue
                foreach ($p in (Read-DrawSeries $tail)) { if ($p.Time -ge $t0w) { $series[$p.Time.Ticks] = $p } }
                $h = Find-DrawHold @($series.Values) ([int]$drawMark.Draws) ([double]$drawMark.HoldSec)
                if (((Get-Date) - $lastShot).TotalSeconds -ge 15) { [void](Save-Live -tag 'mark'); $lastShot = Get-Date }
                if ($h.Reached) {
                    $secs = ($h.At - $t0w).TotalSeconds
                    $script:markNote = "draw mark: reached on try $try of $tries, $('{0:N0}' -f $secs) s after wait began, $($drawMark.Draws)+ draws for $($drawMark.HoldSec) s ($('{0:HH:mm:ss}' -f $h.Start)-$('{0:HH:mm:ss}' -f $h.At) UTC), peak $($h.Peak)"
                    Write-Host "DRAW MARK: $($script:markNote)"
                    $script:validity = 'valid'; $script:validityNote = $script:markNote
                    [void](Save-Live -tag 'mark-reached')
                    return
                }
            }
            $script:markNote = "draw mark: NOT reached on try $try of $tries (peak $($h.Peak) in $($drawMark.TimeoutSec) s)"
            Write-Host "draw mark: $($script:markNote)"
            if ($try -lt $tries) {
                Write-Host 'draw mark: reloading save (Reload steps, checked)'
                Invoke-SceneSteps (ConvertFrom-SceneSteps $sceneDef.Reload) $false
            }
        }
        $script:markNote = "INVALID: draw mark ($($drawMark.Draws)+ draws for $($drawMark.HoldSec) s) not reached in $tries tries of $($drawMark.TimeoutSec) s"
        $script:validity = 'invalid'; $script:validityNote = $script:markNote
        Write-Host "WARNING: $($script:markNote)"
        throw $script:markNote
    }

    function Write-InteractiveStatus([int]$n, [int]$done) {
        Set-Content -LiteralPath (Join-Path $Interactive 'status.txt') -Encoding utf8 -Value ("{0:o} n={1} draws={2} consumed={3}" -f (Get-Date).ToUniversalTime(), $n, (Last-Draws $log), $done)
    }

    function Invoke-Interactive {
        $script:liveDir = $Interactive
        New-Item -ItemType Directory -Force -Path $Interactive | Out-Null
        $inp = Join-Path $Interactive 'input.txt'
        if (-not (Test-Path -LiteralPath $inp)) { Set-Content -LiteralPath $inp -Value '' -Encoding utf8 }
        $done = @(Get-Content -LiteralPath $inp).Count
        $idle = Get-Date; $n = 0
        Write-Host "INTERACTIVE: captures at $Interactive\live.jpg; steps in $inp (one line at a time; measure, end)"
        while ($true) {
            if ($proc.HasExited) { return 'exited' }
            $n++
            [void](Save-Live)
            if ((Last-Draws $log) -ge $SceneDraws -and -not $script:interScene) { $script:interScene = (Get-Date).ToUniversalTime() }
            Write-InteractiveStatus $n $done
            $lines = @(Get-Content -LiteralPath $inp)
            if ($lines.Count -gt $done) {
                foreach ($line in $lines[$done..($lines.Count - 1)]) {
                    $done++
                    if (-not "$line".Trim()) { continue }
                    $idle = Get-Date
                    Write-Host ("INTERACTIVE {0:HH:mm:ss} UTC: {1}" -f (Get-Date).ToUniversalTime(), $line)
                    $st = $null
                    try { $st = ConvertFrom-SceneSteps $line } catch { Write-Host "INTERACTIVE: line rejected: $_"; continue }
                    $run = @()
                    foreach ($x in $st) {
                        if ($x.Op -in 'measure', 'end') { Invoke-SceneSteps $run $false; return $x.Op }
                        if ($x.Op -eq 'expect' -and -not $sceneChecks.ContainsKey($x.Check)) { Write-Host "INTERACTIVE: unknown check $($x.Check)"; continue }
                        $run += $x
                    }
                    Invoke-SceneSteps $run $false
                    [void](Save-Live)
                    Write-InteractiveStatus $n $done
                }
            }
            if (((Get-Date) - $idle).TotalSeconds -gt $InteractiveIdleSec) { Write-Host "INTERACTIVE: $InteractiveIdleSec s idle; ending"; return 'end' }
            Start-Sleep -Seconds 4
        }
    }

    if ($Shots) { New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Shots) | Out-Null }

    $sceneAt = $null
    $presses = 0
    $script:interScene = $null
    $interResult = ''
    if ($Interactive -and $InteractiveFromLaunch) {
        $interResult = Invoke-Interactive
        if ($interResult -eq 'exited') { $exitedEarly = $true; throw "the game exited in interactive mode (log: $log)" }
        if ($interResult -eq 'end') { $sceneAt = $script:interScene; Exit-Menus; throw 'INTERACTIVE: ended without measurement' }
        $sceneAt = (Get-Date).ToUniversalTime()
    } elseif ($sceneDef -and $sceneDef.BootSteps) {
        Invoke-SceneSteps (ConvertFrom-SceneSteps $sceneDef.BootSteps) $false
        if ($proc.HasExited) { $exitedEarly = $true; throw "the game exited during BootSteps (log: $log)" }
        $sceneAt = (Get-Date).ToUniversalTime()
    } else {
        $deadline = (Get-Date).AddSeconds($LoadTimeoutSec)
        $sawHold = $false; $inHold = $false
        while ((Get-Date) -lt $deadline) {
            if ($proc.HasExited) { $exitedEarly = $true; throw "the game exited during load (log: $log)" }
            $d = Last-Draws $log
            if ($d -ge $SceneDraws) { $sceneAt = (Get-Date).ToUniversalTime(); break }
            $inHold = Test-LogPipelineHold $log
            if ($inHold) {
                if (-not $sawHold) {
                    $sawHold = $true
                    Write-Host 'load: waiting for larp startup pipeline hold to finish before sending load-key'
                }
            } else {
                if ($sawHold) {
                    $sawHold = $false
                    Write-Host 'load: startup pipeline hold released; sending load-key'
                }
                if ($d -lt 50) {
                    [void](Focus-Window $proc.MainWindowHandle)
                    Start-Sleep -Milliseconds 300
                    Press-LoadKey
                    $presses++
                }
            }
            if ($sceneName -or $KeepSaves) { [void](Save-Live) }
            Start-Sleep -Seconds 4
        }
    }
    if (-not $sceneAt) {
        $holdHint = if ($inHold) { '; still in larp startup pipeline hold - warm the cache with LARP_PRELOAD=1 or raise -LoadTimeoutSec' } else { '' }
        throw "the scene did not load within $LoadTimeoutSec s ($presses $($loadKeyObj.Name) presses$holdHint; log: $log)"
    }
    Write-Host ("scene (UTC): {0:HH:mm:ss}  ({1} {2})" -f $sceneAt, $presses, $loadKeyObj.Name)
    if ($sampler) { New-Item -ItemType File -Force -Path $sampleStop | Out-Null }

    if (-not $NoBootSample) {
        Remove-Item -LiteralPath $winTmp, $winStop, $winReady -Force -ErrorAction SilentlyContinue
        $wArgs = '-NoProfile -File "{0}" -Out "{1}" -StopFile "{2}" -Ready "{3}" -Game larp -MaxSec {4}' -f (Join-Path $PSScriptRoot 'boot-sampler.ps1'),
            $winTmp, $winStop, $winReady, ($SettleSec + $MeasureSec + 3600)
        $winSampler = Start-Process -FilePath 'pwsh' -ArgumentList $wArgs -WindowStyle Hidden -PassThru
        for ($i = 0; $i -lt 60 -and -not (Test-Path -LiteralPath $winReady); $i++) { Start-Sleep -Milliseconds 250 }
        if (-not (Test-Path -LiteralPath $winReady)) { $warnings.Add('window sampler was not ready within 15 s'); Write-Host 'WARNING: window sampler was not ready within 15 s' }
    }
    if ($pmExe) {
        $pmCapture = Start-PresentMonCapture $pmExe $proc.Id $pmTmp $warnings
        if ($pmCapture) { Write-Host ("PresentMon: capturing pid {0} to {1}" -f $proc.Id, $pmTmp) }
    }

    if (-not $interResult) {
        if ($SwitchAfterSceneSec -gt 0) {
            $settleFrom = [DateTime]::UtcNow
            Invoke-LateSwitch
            $settleLeft = $SettleSec * 1000 - ([DateTime]::UtcNow - $settleFrom).TotalMilliseconds
            if ($settleLeft -gt 0) { Start-Sleep -Milliseconds ([int]$settleLeft) }
        } else {
            if ($stepList.Count -or $Interactive) { Wait-Watched $SettleSec $false } else { Start-Sleep -Seconds $SettleSec }
        }
        Invoke-SceneSteps $stepParts.Before $false
        if ($drawMark) { Wait-DrawMark }
        if ($sceneDef -and $sceneDef.Manual) {
            Write-Host "MANUAL: the $MeasureSec s window starts now; the harness sends no input. Drive (vehicle moving for at least 120 s across captures)."
            $manualNote = 'manual window: no harness input; validity pending human check of the contact sheet'
            $script:validity = 'pending'; $script:validityNote = 'pending: human confirmation of contact sheet required'
        }
        if ($Interactive) {
            $interResult = Invoke-Interactive
            if ($interResult -eq 'exited') { $exitedEarly = $true; throw "the game exited in interactive mode (log: $log)" }
            if ($interResult -eq 'end') { Exit-Menus; throw 'INTERACTIVE: ended without measurement' }
        }
    }

    if ($HoldKey) {
        [void](Focus-Window $proc.MainWindowHandle)
        Start-Sleep -Milliseconds 500
        [LarpHarnessNative.U]::keybd_event($holdVk, $holdScan, $holdExt, [UIntPtr]::Zero)
        Write-Host "holding key $HoldKey during measurement"
    }

    $guard = New-FocusGuard -Window $proc.MainWindowHandle -GamePid $proc.Id `
        -OnRestored $(if ($HoldKey -or $stepList.Count) { {
                    Start-Sleep -Milliseconds 300
                    if ($HoldKey) { [LarpHarnessNative.U]::keybd_event($holdVk, $holdScan, $holdExt, [UIntPtr]::Zero) }
                    foreach ($k in $heldKeys.ToArray()) { Send-SceneKey $k $true }
                } } else { $null })

    function Wait-Guarded([double]$sec) {
        $until = (Get-Date).AddSeconds($sec)
        while ((Get-Date) -lt $until -and -not $proc.HasExited) {
            Start-Sleep -Milliseconds ([int][Math]::Min(2000, [Math]::Max(0, ($until - (Get-Date)).TotalMilliseconds)))
            $line = Step-FocusGuard $guard
            if ($line) { Write-Host $line }
        }
    }

    if ($proc.HasExited) { $exitedEarly = $true; throw "the game exited before the measurement window began (log: $log)" }
    $m0 = (Get-Date).ToUniversalTime(); $q0 = [Diagnostics.Stopwatch]::GetTimestamp()
    if ($ArmFile) { Set-Content -LiteralPath $ArmFile -Value ('armed {0:o}' -f $m0); Write-Host ("arm file created at {0:HH:mm:ss} UTC ({1})" -f $m0, $ArmFile) }

    $script:shotLevels = @(); $script:lastShotBlack = $false; $script:sawLit = $false; $script:shotIndex = 0
    $script:blackFrames = 0; $script:firstAfterLit = $null
    if ($Shots) {
        try {
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Shots) | Out-Null
            [void](Focus-Window $proc.MainWindowHandle)
            Start-Sleep -Milliseconds 800
            foreach ($n in 1..3) {
                $shot = Shot $proc.MainWindowHandle ("{0}-{1}.png" -f $Shots, $n)
                if ($shot) { [void](Add-ShotLevel $shot $sinceBuild) }
                Start-Sleep -Seconds 2
            }
        } catch { Write-Host "WARNING: capture failed: $_" }
    }

    $end = (Get-Date).AddSeconds($MeasureSec)
    Invoke-SceneSteps $stepParts.Inside $true
    if ($Shots -and $ShotEverySec -gt 0) {
        while ((Get-Date) -lt $end -and -not $proc.HasExited) {
            Wait-Guarded ([Math]::Min($ShotEverySec, [Math]::Max(1, ($end - (Get-Date)).TotalSeconds)))
            try {
                $shot = Shot $proc.MainWindowHandle ("{0}-t{1:HHmmss}.png" -f $Shots, (Get-Date).ToUniversalTime())
                if ($shot) { [void](Add-ShotLevel $shot $sinceBuild) }
            } catch { Write-Host "WARNING: capture failed: $_" }
        }
    } else {
        Wait-Guarded ([Math]::Max(0, ($end - (Get-Date)).TotalSeconds))
    }

    $m1 = (Get-Date).ToUniversalTime(); $q1 = [Diagnostics.Stopwatch]::GetTimestamp()
    if ($ArmFile) { Remove-Item -LiteralPath $ArmFile -Force -ErrorAction SilentlyContinue; Write-Host ("arm file removed at {0:HH:mm:ss} UTC" -f $m1) }

    $focusNote = Format-FocusGuard $guard
    if ($focusNote) { $warnings.Add($focusNote); Write-Host "WARNING: $focusNote" }
    if ($HoldKey) { [LarpHarnessNative.U]::keybd_event($holdVk, $holdScan, ($holdExt -bor 2), [UIntPtr]::Zero) }
    foreach ($k in $heldKeys.ToArray()) { Send-SceneKey $k $false }
    $heldKeys.Clear()

    $found = @(Get-Interference)
    if ($found.Count) { $warnings.Add("INTERFERENCE at end of measurement: $($found -join ', ')"); Write-Host "WARNING: INTERFERENCE - running at end of measurement: $($found -join ', ')" }
    if ($proc.HasExited) { $exitedEarly = $true; Write-Host 'WARNING: the game exited during the measurement window' }

    # Close cleanly via SC_CLOSE; terminate only after 30 s.
    $endKind = Stop-GameGently $proc -TimeoutSec 30
    Write-Host "game closed: $endKind"
    if ($endKind -like 'killed*') { Write-Host 'force-killed (did not exit within 30 s of SC_CLOSE)' }
    Start-Sleep -Seconds 3
    [void](Stop-LaunchedGame -Since $t0)

    # Warm check (M26 item 3 & Measurement Rules):
    # A run counts as warm ONLY with 0 pipelines made in its measured window [m0, m1].
    # Counters read (via Measure-WarmWindow in Harness.ps1):
    #   1. larp_gpu::host: "without a host pipeline (N being made)" (peak queue depth)
    #   2. larp_gpu::pipeline::blobs: "made_without=N" delta (diagnostics builds only; blobs.rs:712-742)
    #   3. E21 mid-game pipeline/translation probe (LARP_E21_PROBE=1, PR #15 porto-e21probe)
    try {
        $w0 = '{0:HH:mm:ss}' -f $m0; $w1 = '{0:HH:mm:ss}' -f $m1
        $fs = [System.IO.File]::Open($log, 'Open', 'Read', 'ReadWrite')
        $sr = New-Object System.IO.StreamReader($fs)
        $lines = $sr.ReadToEnd() -split "`r?`n"
        $sr.Close()
        $warmRes = Measure-WarmWindow -LogLines $lines -FromUtc $w0 -ToUtc $w1
        $pipelinesMade = $warmRes.PipelinesMade
        $e21ProbeVal = $warmRes.E21ProbeVal
        $cacheState = $warmRes.WarmState
        $ledgerCache = $warmRes.LedgerCache
        $blobsPart = if ($warmRes.BlobsDiagSeen) { "; blobs_made_without_delta=$($warmRes.BlobsMadeDelta)" } else { '' }
        $e21Part = if ($warmRes.E21Active) { "$($warmRes.E21ProbeVal) (makes=$($warmRes.E21Makes), translations=$($warmRes.E21Translations))" } else { 'absent' }
        $missPart = if ($null -ne $warmRes.ShaderMisses) { [string]$warmRes.ShaderMisses } else { 'unknown' }
        $cacheLine = ("WARM CHECK ({0}): counter={1}; being_made_peak={2} ({3} lines){4}; e21_probe={5}; shader_cache_misses={6}" -f
            $cacheState, $warmRes.CountersDesc, $warmRes.BeingMadePeak, $warmRes.BeingMadeLines, $blobsPart, $e21Part, $missPart)
        Write-Host $cacheLine
        if (-not $warmRes.E21Active) {
            Write-Host 'WARM CHECK NOTE (E21 blind spot): larp''s "being made" counter does not see the mid-game shader translation path (moesuito-dev/porto E21); until E21''s probe (LARP_E21_PROBE=1) is active, mid-game shader translations are not counted here.'
        }
        if (-not $warmRes.IsWarm) {
            Write-Host "WARNING: NOT WARM: $pipelinesMade pipeline(s) made in the measured window (rule requires 0); mark this run not-warm and replace it after warming with LARP_PRELOAD=1 via machine-turn.ps1 -Kind warm"
            if ($control -and ($null -eq $warmRes.ShaderMisses -or $warmRes.ShaderMisses -gt 20)) {
                . (Join-Path $PSScriptRoot 'WarmSettings.ps1')
                $envNow = @{}; foreach ($e in Get-ChildItem env:) { $envNow[$e.Name] = $e.Value }
                $verdict = Get-WarmVerdict (Resolve-LarpCacheDir $envNow $cfg.WorkDir) (Get-RunSettings $Switches)
                Write-Host "cache manifest: $verdict"
                $cacheLine += " / $verdict"
            }
        }
    } catch { Write-Host "WARNING: warm check failed: $_" }

    if ($Shots) {
        $candidateSheet = "$Shots-sheet.jpg"
        try {
            $sheetLines = & pwsh -NoProfile -File (Join-Path $PSScriptRoot 'contact-sheet.ps1') -Prefix $Shots -Out $candidateSheet 2>&1
            if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $candidateSheet)) {
                $sheetOut = $candidateSheet
                $sheetLines | Select-Object -First 1 | ForEach-Object { Write-Host $_ }
            }
        } catch { Write-Host "WARNING: contact sheet not generated: $_" }
    }

    if (-not $NoMemSample -and $log) {
        $memFinalPath = Get-MemSamplePath $log
    }

    $exitedEarlyText = if ($exitedEarly) { 'yes' } else { 'no' }
    "RESULT log=$log scene={0:HH:mm:ss} from={1:HH:mm:ss} to={2:HH:mm:ss} warm={3} pipelines-made={4} e21-probe={5} exited-early={6} black-frames={7} first-after-lit={8} sheet={9} mem={10}" -f
        $sceneAt, $m0, $m1, $(if ($cacheState) { $cacheState } else { 'unknown' }), $pipelinesMade, $e21ProbeVal, $exitedEarlyText,
        $script:blackFrames, $(if ($script:firstAfterLit) { '{0:yyyy-MM-ddTHH:mm:ss}Z' -f $script:firstAfterLit } else { 'none' }),
        $sheetOut, $memFinalPath

    if ($exitedEarly) {
        throw "the game exited early during the measurement window (log: $log)"
    }
} catch {
    $failure = "$_"
    throw
} finally {
    if ($ArmFile) { Remove-Item -LiteralPath $ArmFile -Force -ErrorAction SilentlyContinue }
    if ($HoldKey) { [LarpHarnessNative.U]::keybd_event($holdVk, $holdScan, ($holdExt -bor 2), [UIntPtr]::Zero) }
    try {
        foreach ($k in $heldKeys.ToArray()) {
            $f = [uint32]$(if ($k.Ext) { 3 } else { 2 })
            [LarpHarnessNative.U]::keybd_event($k.Vk, $k.Scan, $f, [UIntPtr]::Zero)
        }
    } catch { Write-Host "WARNING: releasing held keys failed: $_" }

    # Gently close scene/interactive runs; plain load failures stop immediately so boot stalls stay unmasked.
    if ($launched -and $proc -and -not $proc.HasExited -and ($sceneName -or $Interactive -or $stepList.Count)) {
        try { Write-Host "game closed: $(Stop-GameGently $proc -TimeoutSec 20)" } catch { Write-Host "WARNING: SC_CLOSE failed: $_" }
    }
    if ($launched) { [void](Stop-LaunchedGame -Since $t0) }
    if ($pinnedSettings) { Exit-PinnedSettingsIni $pinnedSettings }

    if ($sceneRestored -and $cfg.RestoreSave -and $cfg.DataDir -and (Test-Path -LiteralPath (Join-Path $cfg.RestoreSave 'saves'))) {
        & robocopy (Join-Path $cfg.RestoreSave 'saves') (Join-Path $cfg.DataDir 'saves') /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
        if ($LASTEXITCODE -ge 8) { Write-Host "WARNING: street save did not restore ($LASTEXITCODE)" } else { Write-Host "street save restored from $($cfg.RestoreSave)" }
    }
    if ($backupDigest) {
        $after = Get-SaveDigest $cfg.RestoreSave
        if ($after -eq $backupDigest) { Write-Host "street backup intact ($after)" }
        else { $warnings.Add("STREET BACKUP CHANGED ($backupDigest -> $after)"); Write-Host "WARNING: STREET BACKUP CHANGED ($backupDigest -> $after): $($cfg.RestoreSave)" }
    }

    if ($sampler) {
        New-Item -ItemType File -Force -Path $sampleStop | Out-Null
        if (-not $sampler.WaitForExit(10000)) { Stop-Process -Id $sampler.Id -Force -ErrorAction SilentlyContinue }
        if ($log -and (Test-Path -LiteralPath $sampleTmp)) { Move-Item -LiteralPath $sampleTmp -Destination (Get-BootSamplePath $log) -Force }
        Remove-Item -LiteralPath $sampleTmp, $sampleStop, $sampleReady -Force -ErrorAction SilentlyContinue
    }
    if ($winSampler) {
        New-Item -ItemType File -Force -Path $winStop | Out-Null
        if (-not $winSampler.WaitForExit(10000)) { Stop-Process -Id $winSampler.Id -Force -ErrorAction SilentlyContinue }
        if ($log -and (Test-Path -LiteralPath $winTmp)) { Move-Item -LiteralPath $winTmp -Destination (Get-WindowSamplePath $log) -Force }
        Remove-Item -LiteralPath $winTmp, $winStop, $winReady -Force -ErrorAction SilentlyContinue
    }
    if ($memSampler) {
        New-Item -ItemType File -Force -Path $memStop | Out-Null
        if (-not $memSampler.WaitForExit(10000)) { Stop-Process -Id $memSampler.Id -Force -ErrorAction SilentlyContinue }
        if ($log -and (Test-Path -LiteralPath $memTmp)) { Move-Item -LiteralPath $memTmp -Destination (Get-MemSamplePath $log) -Force }
        Remove-Item -LiteralPath $memTmp, $memStop, $memReady -Force -ErrorAction SilentlyContinue
    }

    $pmProblem = Complete-PresentMonCapture $pmExe $pmCapture $pmTmp $log -QpcFrom $q0 -QpcTo $q1 -UtcFrom $m0 -UtcTo $m1
    if ($pmProblem) { Write-Host "WARNING: $pmProblem"; $warnings.Add($pmProblem) }

    if ($launched) {
        try {
            $queueNote = if ($turn -and $turn.QuiescedSec) { "quiesce $($turn.QuiescedSec) s after a build" } else { '' }
            if ($turn -and $turn.Member) { $queueNote = (@($queueNote, "batch $($turn.Member)") | Where-Object { $_ }) -join ', ' }
            if ($sinceInfo -and $sinceInfo.Note) { $queueNote = (@($queueNote, $sinceInfo.Note) | Where-Object { $_ }) -join ', ' }
            $sceneNote = if ($sceneName) { (@("scene $sceneName", "console $consoleName", $script:playerNote, $markNote, $manualNote) | Where-Object { $_ }) -join ' / ' } else { '' }
            $rowNote = (@($Note, $sceneNote, $cacheLine, $failure) + @($warnings) + @($queueNote) | Where-Object { $_ }) -join ' / '
            if ($log -and (Test-Path -LiteralPath $log)) {
                $outcome = ''
                if (-not $exitedEarly -and -not $sceneAt -and -not (Select-String -LiteralPath $log -Pattern '^(?:larp|VIctory): unhandled exception' -Quiet)) { $outcome = 'failed' }
                $row = New-LedgerRow -LogPath $log -Kind $Kind -Label $Label -Sha $Sha -Outcome $outcome -Cache $(if ($ledgerCache) { $ledgerCache } else { 'unknown' }) -PreBoot $pre `
                    -FocusLost $(if ($guard) { [string]$guard.Lost } else { '' }) -FocusLostSec $(if ($guard) { $guard.LostSec.ToString('0', [cultureinfo]::InvariantCulture) } else { '' }) `
                    -Note $rowNote -ExitedEarly:$exitedEarly -SceneDraws $SceneDraws -SinceBuild $sinceBuild -WindowFrom $m0 -WindowTo $m1 -WindowQpcFrom $q0 -WindowQpcTo $q1 `
                    -WindowMode $(if ($winSwitch) { $winSwitch.Mode } else { $requestedWindowMode }) -WindowMonitor $(if ($winSwitch) { $winSwitch.Monitor } else { '' })
                if ($row.outcome -eq 'crashed') { $row.phase = if ($sceneAt) { 'run' } else { 'load' } }
                if ($sceneName) {
                    $v = $script:validity
                    if ($v -eq 'valid' -and $failure) { $v = 'invalid'; $script:validityNote = "run failed after the mark: $failure" }
                    if ($v -eq 'pending' -and $failure) { $v = 'invalid'; $script:validityNote = "manual run failed: $failure" }
                    if (-not $v -and ($drawMark -or ($sceneDef -and $sceneDef.Manual))) {
                        $v = 'invalid'
                        $script:validityNote = "run ended before the $(if ($drawMark) { 'draw mark' } else { 'manual window' }): $(if ($failure) { $failure } else { $row.outcome })"
                    }
                    $row | Add-Member -NotePropertyName validity -NotePropertyValue $v -Force
                    $row | Add-Member -NotePropertyName validity_note -NotePropertyValue $script:validityNote -Force
                }
            } else {
                $row = [pscustomobject]@{
                    id = '{0:yyyyMMddTHHmmssZ}-nolog' -f $t0.ToUniversalTime()
                    started_utc = $t0.ToUniversalTime().ToString('o')
                    kind = $Kind; label = $Label; sha = $Sha; outcome = 'failed'; note = $rowNote; crash_class = ''; since_build_s = $sinceBuild
                }
            }
            Add-LedgerRow $Ledger $row
            Write-Host ("LEDGER {0} {1} {2} {3}" -f $row.outcome, $row.crash_class, $row.id, $Ledger)
            if ($PresentMon) {
                Write-Host ("PRESENTMON frames={0} ft_p50={1} ft_p95={2} ft_p99={3} dropped={4}" -f
                    $row.pm_frames, $row.pm_ft_p50, $row.pm_ft_p95, $row.pm_ft_p99, $row.pm_dropped)
            }
            if ($row.PSObject.Properties['boot_samples'] -and $row.boot_samples) {
                Write-Host ("BOOT condition={0} obs_running={1} obs_cpu_mean={2} obs_cpu_max={3} obs_video_mean={4} obs_3d_mean={5} parsec_running={6} parsec_video_mean={7} sunshine_running={8} ndi_running={9} ndi_cpu_mean={10} video_mean={11} other_compute_mean={12} other_compute_max={13} other_3d_mean={14} other_3d_max={15} dwm_3d_mean={16} confounded={17} samples={18} sampler_cpu={19}" -f
                    $row.condition, $row.obs_running, $row.obs_cpu_mean, $row.obs_cpu_max, $row.obs_video_mean, $row.obs_3d_mean, $row.parsec_running,
                    $row.parsec_video_mean, $row.sunshine_running, $row.ndi_running, $row.ndi_cpu_mean, $row.video_mean, $row.other_compute_mean,
                    $row.other_compute_max, $row.other_3d_mean, $row.other_3d_max, $row.dwm_3d_mean, $row.confounded, $row.boot_samples, $row.sampler_cpu)
                if ($row.confounded -eq 'yes') { Write-Host 'WARNING: CONFOUNDED BOOT (other compute/3D > 20 %, NDI > 50 %, OBS CPU > 40 %, or OBS 3D > 10 %)' }
                if ($row.confounded -eq 'blind') { Write-Host 'WARNING: GPU COUNTERS BLIND (game showed 0 % on its own engines during boot): excluded as no sample' }
                if ("$($row.ndi_band)" -in @('below', 'above', 'dropped')) { Write-Host "WARNING: NDI VIDEO OUT OF BAND ($($row.ndi_video_mean) %, $($row.ndi_band), expected $(Format-NdiBand $row.condition))" }
                if ($row.condition -eq 'off-condition') { Write-Host 'WARNING: OFF-CONDITION BOOT (does not match clean or a defined machine A stream-* condition)' }
            }
            if ($row.PSObject.Properties['window_samples'] -and $row.window_samples) {
                Write-Host ("WINDOW samples={0} ndi_video_mean={1} ndi_video_min={2} ndi_video_max={3} ndi_cpu_mean={4} ndi_cpu_max={5} parsec_video_mean={6} ndi_band={7} (boot: ndi_video_mean={8} ndi_band={9})" -f
                    $row.window_samples, $row.window_ndi_video_mean, $row.window_ndi_video_min, $row.window_ndi_video_max, $row.window_ndi_cpu_mean,
                    $row.window_ndi_cpu_max, $row.window_parsec_video_mean, $row.window_ndi_band, $row.ndi_video_mean, $row.ndi_band)
            }
            if ($row.crash_class -eq 'new') { Write-Host "WARNING: NEW CRASH: $($row.class_reason)" }
            if ($row.crash_class -eq 'known-with-hook') { Write-Host "WARNING: known-with-hook crash: $($row.class_reason)" }
        } catch { Write-Host "WARNING: load ledger update failed: $_" }
    }

    Exit-MachineTurn $turn
    if ($setLarpCacheDir) { $env:LARP_CACHE_DIR = $cacheDirBefore }
    if ($setLarpDataDir) { $env:LARP_DATA_DIR = $dataDirBefore }
    $env:LARP_SKIP_BINK = $skipBinkBefore
}
