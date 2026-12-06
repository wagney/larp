<#
  machine-turn.ps1 - run one build, warm job, or battery in its turn of the shared machine queue
  (Porto tasks M15 and M26, ADR 0039; adapted from moesuito-dev/victory-native
  tools/measure/machine-turn.ps1 at commit de82dc152f928e74360a0283e1c709933b9efcba,
  GPL-3.0-or-later, Porto and victory-native contributors).

  Usage:
    pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Task m26 -Kind build -- cargo xtask gates --base upstream/main
    pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Task warm -Kind warm -- <larp.exe> shaders <game folder>
    pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Task ab-v19 -Kind batch -Condition clean -- pwsh -NoProfile -File tools/measure/ab-run.ps1 ...
    pwsh -NoProfile -File tools/measure/machine-turn.ps1 -Status
#>
$ErrorActionPreference = 'Stop'
$Task = ''; $Kind = 'build'; $LockDir = ''; $TimeoutMin = -1; $TimeoutSec = 0; $Status = $false; $RunSec = 1500; $Condition = ''
$Switches = ''; $ShellSettings = $false
$StallSec = 8100; $PollMs = 15000; $SettleMs = 5000
$Command = @()
$argv = @($args | ForEach-Object { [string]$_ })
for ($i = 0; $i -lt $argv.Count; $i++) {
    $a = $argv[$i]
    if ($a -eq '--') { $Command = @($argv | Select-Object -Skip ($i + 1) | ForEach-Object { [string]$_ }); break }
    $value = { if ($i + 1 -ge $argv.Count) { throw "$a needs a value" }; $argv[$i + 1] }
    switch ($a) {
        '-Task' { $Task = & $value; $i++ }
        '-Kind' { $Kind = & $value; $i++; if ($Kind -notin 'build', 'warm', 'batch') { throw "-Kind is build, warm or batch, not '$Kind'" } }
        '-RunSec' { $RunSec = [int](& $value); $i++ }
        '-Condition' { $Condition = & $value; $i++; if ($Condition -notin 'stream-obs-parsec', 'stream-ndi', 'stream-ndi-parsec', 'clean') { throw "-Condition is clean (or, on machine A only, stream-obs-parsec, stream-ndi or stream-ndi-parsec), not '$Condition'" } }
        '-LockDir' { $LockDir = & $value; $i++ }
        '-TimeoutMin' { $TimeoutMin = [int](& $value); $i++ }
        '-TimeoutSec' { $TimeoutSec = [int](& $value); $i++ }
        '-StallSec' { $StallSec = [int](& $value); $i++ }
        '-PollMs' { $PollMs = [int](& $value); $i++ }
        '-SettleMs' { $SettleMs = [int](& $value); $i++ }
        '-Switches' { $Switches = & $value; $i++ }
        '-ShellSettings' { $ShellSettings = $true }
        '-Status' { $Status = $true }
        default { throw "unknown option '$a' (the command goes after --)" }
    }
}
. (Join-Path $PSScriptRoot 'Harness.ps1')
. (Join-Path $PSScriptRoot 'MachineQueue.ps1')
$dir = Resolve-QueueDir $LockDir
if ($Status) { Show-MachineQueue $dir; exit 0 }
if (-not $Task) { throw 'which task is this turn for? Pass -Task <id>' }
if (-not $Command.Count) { throw 'which command? Pass it after --: machine-turn.ps1 -Task <id> -- <command> [args]' }

$app = Get-Command -Name $Command[0] -CommandType Application, ExternalScript -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $app) { throw "command not found: $($Command[0])" }
$psi = [System.Diagnostics.ProcessStartInfo]::new()
$psi.UseShellExecute = $false
$psi.WorkingDirectory = (Get-Location).ProviderPath
if ($app.CommandType -eq 'ExternalScript') {
    $psi.FileName = (Get-Process -Id $PID).Path
    foreach ($a in @('-NoProfile', '-File', $app.Source)) { $psi.ArgumentList.Add($a) }
} else {
    $psi.FileName = $app.Source
}
foreach ($a in @($Command | Select-Object -Skip 1)) { $psi.ArgumentList.Add([string]$a) }
if ($TimeoutMin -lt 0) { $TimeoutMin = if ($Kind -eq 'batch') { 0 } else { 60 } }
$limitMs = if ($TimeoutSec -gt 0) { $TimeoutSec * 1000 } elseif ($TimeoutMin -gt 0) { $TimeoutMin * 60000 } else { 0 }
if ($Kind -eq 'batch' -and -not (Test-BatchTask $Task)) { throw "only a battery a task file lists may declare a batch (m5, m13-<arm>, g8, checkpoint-<arm>, ab-<task>), not '$Task'" }

if ($Condition -and $Kind -ne 'batch') { throw '-Condition goes with -Kind batch' }
if (($Switches -or $ShellSettings) -and $Kind -ne 'warm') { throw '-Switches and -ShellSettings go with -Kind warm' }
if ($Switches -and $ShellSettings) { throw '-Switches adds to the control''s settings; with -ShellSettings, set them in the shell' }

$warmSettings = $null; $warmSource = ''
if ($Kind -eq 'warm') {
    . (Join-Path $PSScriptRoot 'WarmSettings.ps1')
    if ($ShellSettings) {
        $warmSettings = Get-EnvSettings $psi.Environment
        $warmSource = 'shell'
    } else {
        $warmSettings = Get-RunSettings $Switches
        Set-ChildSettings $psi.Environment $warmSettings
        $warmSource = if ($Switches) { "control+$Switches" } else { 'control' }
    }
    $controlDir = Resolve-ControlWorkDir
    if (-not (Test-Path -LiteralPath $controlDir -PathType Container)) { throw "the control's folder (HARNESS_WORKDIR, or the harness config's WorkDir) does not exist: $controlDir" }
    $psi.WorkingDirectory = (Resolve-Path -LiteralPath $controlDir).ProviderPath
    $cacheDir = Resolve-LarpCacheDir $psi.Environment $psi.WorkingDirectory
    Write-Host ("warm: settings {0} ({1} LARP_* set, {2}){3}; in {4}; cache {5}" -f $warmSource, $warmSettings.Count, (Get-SettingsHash $warmSettings),
        $(if ($ShellSettings) { " - NOT the control's: a control run may not read this variant" } else { '' }), $psi.WorkingDirectory, $(if ($cacheDir) { $cacheDir } else { '?' }))
}

$steady = $null
if ($Condition) {
    . (Join-Path $PSScriptRoot 'StreamCondition.ps1')
    $steady = {
        Write-Host "queue: checking that condition $Condition is steady (five one-minute samples) before the batch queues"
        $w = Wait-SteadyCondition -Expected $Condition
        if (-not $w.Ok) {
            $who = if ($Condition -like 'stream-*') { " ($Condition is machine A's streaming condition; on any other machine pass -Condition clean)" } else { '' }
            throw "the condition $Condition was not steady for five consecutive minutes in 30$($who): $($w.Text)"
        }
    }
    try { & $steady } catch { Write-Host "queue: $_; the battery does not start"; exit 3 }
    $psi.Environment['HARNESS_STEADY'] = $Condition
}

$turn = $null
$code = 1
$hold = $null
try {
    $turn = if ($Kind -eq 'warm') {
        Enter-WarmTurn -LockDir $dir -Task $Task -StallSec $StallSec -PollMs $PollMs -SettleMs $SettleMs
    } elseif ($Kind -eq 'batch') {
        Enter-BatchTurn -LockDir $dir -Task $Task -Note ($Command -join ' ') -StallSec $StallSec -PollMs $PollMs -SettleMs $SettleMs
    } else {
        Enter-MachineTurn -LockDir $dir -Kind build -Task $Task -StallSec $StallSec -PollMs $PollMs -SettleMs $SettleMs
    }
    $hold = if ($turn.Hold) { $turn.Hold } else { $turn.Inherited }
    Write-Host ("queue: turn taken ({0}, after {1:N0} s): {2}" -f [System.IO.Path]::GetFileName($hold), $turn.Waited, ($Command -join ' '))
    if ($Kind -eq 'batch') { $psi.Environment['HARNESS_BATCH'] = $hold } else { $psi.Environment['HARNESS_MACHINE_TURN'] = $hold }
    if (-not [MachineQueueNative]::KillChildrenWithMe()) { Write-Host 'queue: no Job object (the child would outlive a killed wrapper)' }
    $child = [System.Diagnostics.Process]::Start($psi)
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $tick = [math]::Max(100, [math]::Min(5000, $PollMs))
    $hung = $false
    while (-not $child.WaitForExit($tick)) {
        if ($limitMs -gt 0 -and $clock.ElapsedMilliseconds -ge $limitMs) { $hung = $true; break }
        if ($Kind -eq 'batch') { $turn = Step-BatchCeiling $turn $RunSec $steady }
    }
    if ($hung) {
        $child.Kill($true)
        [void]$child.WaitForExit(30000)
        Write-Host ("queue: the command passed its hang guard ({0} s) and was killed with its children; exit 124" -f ($limitMs / 1000))
        $code = 124
    } else {
        $child.WaitForExit()
        $code = $child.ExitCode
    }
    if ($Kind -eq 'warm' -and $code -eq 0) {
        try {
            $manifest = Write-WarmManifest $cacheDir $warmSource $warmSettings ($Command -join ' ') $Task
            if ($manifest) { Write-Host "warm: settings recorded in $manifest" }
        } catch { Write-Host "warm: the manifest was not written: $_" }
    }
} finally {
    if ($Kind -eq 'batch') { Exit-BatchTurn $turn } else { Exit-MachineTurn $turn }
}
exit $code
