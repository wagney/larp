<#
  test-queue.ps1 - offline tests of the shared machine queue (Porto tasks M15 and M26, ADR 0039;
  adapted from moesuito-dev/victory-native tools/measure/test-queue.ps1 at commit
  de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Everything runs in temporary lock folders under $env:TEMP, never the machine's real LockDir.
  Verifies:
    - All queue-cases.txt parses, states, and selection cases (wire-compatible with victory-native).
    - Liveness, cleanup, FIFO + strict run/build alternation, warm jobs, equal timestamps, stall
      timeouts, wrapper exit code / hang guard / Job-object child cleanup / nested turns.
    - Batch queueing, 2-hour ceiling, quiesce, since_build_s, and ab-run.ps1 AST batch discipline.
    - Cross-repo serialization: both larp.exe and victory.exe are recognized as running games, and
      concurrent larp + victory-native runs queued on one shared LockDir execute strictly one after
      the other with zero overlap (M26 acceptance criterion 4).

  Usage: pwsh -NoProfile -File tools/measure/test-queue.ps1
#>
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Harness.ps1')
. (Join-Path $PSScriptRoot 'MachineQueue.ps1')
$script:failed = 0; $script:passed = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:passed++; Write-Host "ok   $name" } else { $script:failed++; Write-Host "FAIL $name $detail" }
}
function Wait-Until([scriptblock]$Cond, [int]$Sec = 60) {
    $t = [Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt $Sec) { if (& $Cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return [bool](& $Cond)
}
$pwsh = (Get-Process -Id $PID).Path
$lib = Join-Path $PSScriptRoot 'MachineQueue.ps1'
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("m26-queue-test-" + [guid]::NewGuid().ToString('n'))
New-Item -ItemType Directory -Path $tmp | Out-Null
$procs = [System.Collections.Generic.List[System.Diagnostics.Process]]::new()

$participant = Join-Path $tmp 'participant.ps1'
Set-Content -LiteralPath $participant -Encoding utf8 -Value @'
param([string]$Lib, [string]$Dir, [string]$Kind, [string]$Task, [string]$Id, [string]$Events, [int]$HoldMs = 1000,
    [string]$ReleaseFile = '', [int]$StallSec = 600, [int]$QuiesceSec = 0, [int]$Members = 0, [string]$Self = '')
$ErrorActionPreference = 'Stop'
. $Lib
function Say([string]$t) { for ($i = 0; $i -lt 50; $i++) { try { [IO.File]::AppendAllText($Events, "$t`n"); return } catch { Start-Sleep -Milliseconds 20 } } }
try {
    $t = if ($Kind -eq 'warm') { Enter-WarmTurn -LockDir $Dir -Task $Task -PollMs 200 -SettleMs 300 -StallSec $StallSec }
    elseif ($Kind -eq 'battery') { $null }
    else { Enter-MachineTurn -LockDir $Dir -Kind $Kind -Task $Task -PollMs 200 -SettleMs 300 -StallSec $StallSec -QuiesceSec $QuiesceSec }
    Say "take $Id $([DateTime]::UtcNow.Ticks)"
    if ($Kind -eq 'battery') {
        foreach ($m in 1..$Members) {
            $psi = [System.Diagnostics.ProcessStartInfo]::new()
            $psi.FileName = (Get-Process -Id $PID).Path
            $psi.Arguments = "-NoProfile -NonInteractive -File `"$Self`" -Lib `"$Lib`" -Dir `"$Dir`" -Kind run -Task run -Id $Id-m$m -Events `"$Events`" -HoldMs $HoldMs -StallSec $StallSec"
            $psi.UseShellExecute = $false
            $psi.CreateNoWindow = $true
            $child = [System.Diagnostics.Process]::Start($psi)
            $child.WaitForExit()
        }
    } elseif ($ReleaseFile) { while (-not (Test-Path -LiteralPath $ReleaseFile)) { Start-Sleep -Milliseconds 100 } } else { Start-Sleep -Milliseconds $HoldMs }
    Say "release $Id $([DateTime]::UtcNow.Ticks)"
    Exit-MachineTurn $t
} catch { Say ("error $Id " + ($_.Exception.Message -replace '\s+', ' ')) }
'@

function Join-Args([object[]]$A) {
    ($A | ForEach-Object { $s = [string]$_; if ($s -match '[\s"]') { '"' + ($s -replace '"', '\"') + '"' } else { $s } }) -join ' '
}
function Start-Participant([string]$Dir, [string]$Kind, [string]$Task, [string]$Id, [string]$Events, [int]$HoldMs = 1000, [string]$ReleaseFile = '', [int]$StallSec = 600, [int]$QuiesceSec = 0, [int]$Members = 0) {
    $a = @('-NoProfile', '-NonInteractive', '-File', $participant, '-Lib', $lib, '-Dir', $Dir, '-Kind', $Kind, '-Task', $Task, '-Id', $Id,
        '-Events', $Events, '-HoldMs', $HoldMs, '-StallSec', $StallSec, '-QuiesceSec', $QuiesceSec, '-Members', $Members, '-Self', $participant)
    if ($ReleaseFile) { $a += @('-ReleaseFile', $ReleaseFile) }
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $pwsh
    $psi.Arguments = Join-Args $a
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $procs.Add($p)
    return $p
}
function Get-Turns([string]$Dir) { @(Get-Content (Join-Path $Dir 'queue-turns.log') | Where-Object { ($_ -split "`t")[1] -notlike '*-end' }) }
function Read-Events([string]$Events) {
    if (-not (Test-Path -LiteralPath $Events)) { return @() }
    @(Get-Content -LiteralPath $Events | Where-Object { $_ } | ForEach-Object { $f = $_ -split ' ', 3; [pscustomobject]@{ What = $f[0]; Id = $f[1]; Rest = $f[2] } })
}
function Test-NoOverlap([object[]]$Ev) {
    $open = $null
    foreach ($e in $Ev) {
        if ($e.What -eq 'take') { if ($open) { return $false }; $open = $e.Id }
        elseif ($e.What -eq 'release') { if ($open -ne $e.Id) { return $false }; $open = $null }
    }
    return $true
}
function Wait-Request([string]$Dir, [System.Diagnostics.Process]$P, [string]$Prefix) {
    Wait-Until { Test-Path -LiteralPath (Join-Path $Dir "$Prefix-$($P.Id).lock") } 60
}

try {
    # --- 1. shared decisions (queue-cases.txt) ----------------------------------------------------------------
    $base = [datetime]::new(2026, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
    $case = $null; $nParse = 0; $nCase = 0; $nState = 0
    foreach ($line in Get-Content (Join-Path $PSScriptRoot 'queue-cases.txt')) {
        $l = $line.Trim()
        if (-not $l -or $l.StartsWith('#')) { continue }
        if ($l -match '^parse (\S+)(?: \| (.*?))? -> (\S+) (\S+) (\d+)$') {
            $i = Get-QueueLockInfo $Matches[1] $Matches[2]
            $got = if ($i) { "$($i.Kind) $($i.Task) $($i.Pid)" } else { 'none - 0' }
            Check "parse $($Matches[1])" ($got -eq "$($Matches[3]) $($Matches[4]) $($Matches[5])") $got
            $nParse++
        } elseif ($l -match '^state (\S+)(?: \| (.*?))? written (\d+) proc (\S+) now (\d+) -> (\S+)$') {
            $i = Get-QueueLockInfo $Matches[1] $Matches[2]
            $i.Written = [datetime]::FromFileTimeUtc([long]$Matches[3])
            $proc = switch ($Matches[4]) { 'none' { $null } 'unknown' { [long]0 } default { [long]$Matches[4] } }
            $got = Get-QueueLockState $i -ProcStart $proc -NowTicks ([long]$Matches[5])
            Check "state $($Matches[1]) written $($Matches[3]) proc $($Matches[4]) now $($Matches[5])" ($got -eq $Matches[6]) "got $got"
            $nState++
        } elseif ($l -match '^case (.+)$') { $case = @{ Title = $Matches[1]; Locks = @(); Last = ''; Victory = $false; Next = ''; Member = '' } }
        elseif ($l -match '^last (\S+)$') { $case.Last = if ($Matches[1] -eq '-') { '' } else { $Matches[1] } }
        elseif ($l -match '^victory (yes|no)$') { $case.Victory = $Matches[1] -eq 'yes' }
        elseif ($l -match '^member (\S+)$') { $case.Member = $Matches[1] }
        elseif ($l -match '^lock (\S+) (\d+)(?: \| (.*))?$') { $i = Get-QueueLockInfo $Matches[1] $Matches[3]; $i.Written = $base.AddSeconds([int]$Matches[2]); $case.Locks += $i }
        elseif ($l -match '^next (\S+)$') { $case.Next = $Matches[1] }
        elseif ($l -eq 'end') {
            $n = Select-NextTurn $case.Locks $case.Last $case.Victory $case.Member
            $got = if ($n) { $n.Name } else { '-' }
            Check "case: $($case.Title)" ($got -eq $case.Next) "got $got"
            $nCase++
        }
    }
    Check 'shared file has its parses, states and cases' ($nParse -ge 10 -and $nCase -ge 10 -and $nState -ge 10) "$nParse parses, $nState states, $nCase cases"

    # --- 1b. M26: both larp.exe and victory.exe detected as running games ------------------------------------
    $fakeLarp = @([pscustomobject]@{ ProcessName = 'larp'; Id = 101 }, [pscustomobject]@{ ProcessName = 'notepad'; Id = 102 })
    $fakeVictory = @([pscustomobject]@{ ProcessName = 'victory'; Id = 201 })
    $fakeBoth = @([pscustomobject]@{ ProcessName = 'larp'; Id = 101 }, [pscustomobject]@{ ProcessName = 'victory'; Id = 201 })
    $fakeNone = @([pscustomobject]@{ ProcessName = 'cargo'; Id = 301 })
    Check 'game detection: sees larp.exe' (@(Get-QueueRunningGames -Processes $fakeLarp).Count -eq 1 -and (Test-QueueGameRunning -Processes $fakeLarp))
    Check 'game detection: sees victory.exe' (@(Get-QueueRunningGames -Processes $fakeVictory).Count -eq 1 -and (Test-QueueGameRunning -Processes $fakeVictory))
    Check 'game detection: sees both larp and victory' (@(Get-QueueRunningGames -Processes $fakeBoth).Count -eq 2)
    Check 'game detection: ignores unrelated processes' (-not (Test-QueueGameRunning -Processes $fakeNone))
    Check 'queue game names include both larp and victory' ($script:QueueGameNames -contains 'larp' -and $script:QueueGameNames -contains 'victory')

    # --- 2. liveness: dead and reused pids, dashed task ids, no-pid 2 h expiry --------------------------------
    $d = Join-Path $tmp 'live'; New-Item -ItemType Directory $d | Out-Null
    $sleeper = Start-Process -FilePath $pwsh -ArgumentList '-NoProfile', '-Command', 'Start-Sleep 300' -PassThru -WindowStyle Hidden; $procs.Add($sleeper)
    $gone = Start-Process -FilePath $pwsh -ArgumentList '-NoProfile', '-Command', 'exit 0' -PassThru -WindowStyle Hidden; $gone.WaitForExit()
    Start-Sleep -Milliseconds 300
    $start = Get-ProcessStartTicks $sleeper.Id
    $sp = $sleeper.Id
    [IO.File]::WriteAllText((Join-Path $d "BUILD-WANTED-v7a-2-$sp.lock"), "pid=$sp start=$start kind=build task=v7a-2")
    [IO.File]::WriteAllText((Join-Path $d "BUILD-WANTED-reused-$sp.lock"), "pid=$sp start=$($start - 600000000) kind=build task=reused")
    [IO.File]::WriteAllText((Join-Path $d "BUILD-WANTED-early-$sp.lock"), '')
    (Get-Item (Join-Path $d "BUILD-WANTED-early-$sp.lock")).LastWriteTimeUtc = [datetime]::FromFileTimeUtc($start).AddMinutes(-5)
    [IO.File]::WriteAllText((Join-Path $d "BUILD-WANTED-late-$sp.lock"), '')
    [IO.File]::WriteAllText((Join-Path $d "MEASURE-WANTED-run-$($gone.Id).lock"), "pid=$($gone.Id)")
    [IO.File]::WriteAllText((Join-Path $d 'BUILDING-e1.lock'), 'by hand')
    [IO.File]::WriteAllText((Join-Path $d 'BUILDING-old.lock'), 'by hand')
    (Get-Item (Join-Path $d 'BUILDING-old.lock')).LastWriteTimeUtc = [datetime]::UtcNow.AddHours(-3)
    $snap = Get-QueueSnapshot $d
    $live = @($snap.Live | ForEach-Object Name); $dead = @($snap.Dead | ForEach-Object Name)
    $dash = $snap.Live | Where-Object Name -eq "BUILD-WANTED-v7a-2-$sp.lock"
    Check 'liveness: dashed task id, pid and start' ($dash -and $dash.Task -eq 'v7a-2' -and $dash.Pid -eq $sp) ($dash | Out-String)
    Check 'liveness: reused pid is dead' ($dead -contains "BUILD-WANTED-reused-$sp.lock") ($dead -join ',')
    Check 'liveness: lock written before pid started is dead' ($dead -contains "BUILD-WANTED-early-$sp.lock") ($dead -join ',')
    Check 'liveness: lock written after pid started is live' ($live -contains "BUILD-WANTED-late-$sp.lock") ($live -join ',')
    Check 'liveness: dead pid' ($dead -contains "MEASURE-WANTED-run-$($gone.Id).lock") ($dead -join ',')
    Check 'liveness: lock with no pid counts for 2 h with warning' ($live -contains 'BUILDING-e1.lock' -and ($snap.Warnings -join ' ') -match 'BUILDING-e1') ($snap.Warnings -join ' ')
    Check 'liveness: lock with no pid 3 h old is expired, not dead' (@($snap.Expired | ForEach-Object Name) -contains 'BUILDING-old.lock' -and $dead -notcontains 'BUILDING-old.lock')
    Check 'liveness: hand-made lock holds the queue' ($null -eq (Select-NextTurn $snap.Live $snap.LastKind $false))
    $left = @(Get-ChildItem $d -Filter '*.lock' | ForEach-Object Name)
    Check 'cleanup: dead locks deleted by snapshot' (-not ($left | Where-Object { $_ -in "BUILD-WANTED-reused-$sp.lock", "BUILD-WANTED-early-$sp.lock", "MEASURE-WANTED-run-$($gone.Id).lock" })) ($left -join ',')
    Check 'cleanup: expired lock left on disk with live ones' ($left -contains 'BUILDING-old.lock' -and $left -contains 'BUILDING-e1.lock' -and $left -contains "BUILD-WANTED-v7a-2-$sp.lock") ($left -join ',')

    [IO.File]::WriteAllText((Join-Path $d 'MEASURING.lock'), "pid=$($gone.Id) start=1")
    $w0 = (Get-Item (Join-Path $d 'MEASURING.lock')).LastWriteTimeUtc
    Check 'cleanup: rewritten dead lock stays' (-not (Remove-DeadQueueLock (Join-Path $d 'MEASURING.lock') "pid=$($gone.Id) start=2" $w0) -and (Test-Path (Join-Path $d 'MEASURING.lock')))
    [void](Get-QueueSnapshot $d)
    Check 'cleanup: dead MEASURING.lock deleted' (-not (Test-Path (Join-Path $d 'MEASURING.lock')))
    [IO.File]::WriteAllText((Join-Path $d 'MEASURING.lock'), 'auto-run old protocol, no pid')
    (Get-Item (Join-Path $d 'MEASURING.lock')).LastWriteTimeUtc = [datetime]::UtcNow.AddHours(-3)
    [void](Get-QueueSnapshot $d)
    Check 'cleanup: expired MEASURING.lock never deleted' (Test-Path (Join-Path $d 'MEASURING.lock'))

    # --- 2b. M26: concurrent fork (larp) + victory-native runs on one shared LockDir never overlap ------------
    $d = Join-Path $tmp 'shared-repos'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'shared-repos.events'
    $larpRun = Start-Participant $d run run LARP_RUN $ev 1200
    $vnRun = Start-Participant $d run run VN_RUN $ev 1200
    [void](Wait-Until { @(Read-Events $ev | Where-Object What -eq 'release').Count -ge 2 -or @(Read-Events $ev | Where-Object What -eq 'error').Count } 60)
    $e = Read-Events $ev
    $takes = @($e | Where-Object What -eq 'take' | ForEach-Object Id)
    Check 'shared queue: concurrent larp and victory-native runs both finish with zero overlap' ($takes.Count -eq 2 -and (Test-NoOverlap $e) -and -not @($e | Where-Object What -eq 'error').Count) (($e | ForEach-Object { "$($_.What) $($_.Id)" }) -join '; ')
    Check 'shared queue: no lock left behind' (-not @(Get-ChildItem $d -Filter '*.lock').Count)

    # --- 3. FIFO with strict alternation, warm job last, one holder at a time ---------------------------------
    $d = Join-Path $tmp 'order'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'order.events'; $rel = Join-Path $tmp 'order.release'
    $h = Start-Participant $d run run H $ev -ReleaseFile $rel
    Check 'order: first run takes free machine' (Wait-Until { (Read-Events $ev | Where-Object { $_.What -eq 'take' -and $_.Id -eq 'H' }) } 60)
    $r1 = Start-Participant $d run run R1 $ev 1200; [void](Wait-Request $d $r1 'MEASURE-WANTED-run')
    $r2 = Start-Participant $d run run R2 $ev 1200; [void](Wait-Request $d $r2 'MEASURE-WANTED-run')
    $b1 = Start-Participant $d build t1 B1 $ev 1200; [void](Wait-Request $d $b1 'BUILD-WANTED-t1')
    $w = Start-Participant $d warm warm W $ev 1200
    Start-Sleep -Milliseconds 800
    $b2 = Start-Participant $d build t-2 B2 $ev 1200; [void](Wait-Request $d $b2 'BUILD-WANTED-t-2')
    $st = (Show-MachineQueue $d) -join "`n"
    Check 'status: holder and next turn' ($st -match 'holding: MEASURING.lock' -and $st -match "BUILD-WANTED-t1-$($b1.Id)\.lock.*<- next") $st
    New-Item -ItemType File $rel | Out-Null
    [void](Wait-Until { @(Read-Events $ev | Where-Object What -eq 'release').Count -ge 6 -or @(Read-Events $ev | Where-Object What -eq 'error').Count } 120)
    $e = Read-Events $ev
    $takes = @($e | Where-Object What -eq 'take' | ForEach-Object Id) -join ','
    Check 'order: strict alternation, warm job last' ($takes -eq 'H,B1,R1,B2,R2,W') $takes
    Check 'order: never two holders at once' (Test-NoOverlap $e)
    Check 'order: no errors' (-not @($e | Where-Object What -eq 'error').Count)
    $kinds = @(Get-Turns $d | ForEach-Object { ($_ -split "`t")[1] }) -join ','
    Check 'order: turn log records run,build,run,build,run,warm' ($kinds -eq 'run,build,run,build,run,warm') $kinds
    Check 'order: no lock left' (-not @(Get-ChildItem $d -Filter '*.lock').Count)

    # --- 4. equal timestamps: file name decides ---------------------------------------------------------------
    $d = Join-Path $tmp 'ties'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'ties.events'; $rel = Join-Path $tmp 'ties.release'
    $h = Start-Participant $d run run H $ev -ReleaseFile $rel
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.What -eq 'take' }) } 60)
    $ra = Start-Participant $d run run A $ev 800; [void](Wait-Request $d $ra 'MEASURE-WANTED-run')
    $rb = Start-Participant $d run run B $ev 800; [void](Wait-Request $d $rb 'MEASURE-WANTED-run')
    $same = [datetime]::UtcNow
    foreach ($p in $ra, $rb) { (Get-Item (Join-Path $d "MEASURE-WANTED-run-$($p.Id).lock")).LastWriteTimeUtc = $same }
    $first = if ([string]::CompareOrdinal("MEASURE-WANTED-run-$($ra.Id).lock", "MEASURE-WANTED-run-$($rb.Id).lock") -lt 0) { 'A' } else { 'B' }
    New-Item -ItemType File $rel | Out-Null
    [void](Wait-Until { @(Read-Events $ev | Where-Object What -eq 'release').Count -ge 3 } 60)
    $e = Read-Events $ev
    $takes = @($e | Where-Object What -eq 'take' | ForEach-Object Id) -join ','
    Check 'ties: ordinal filename order decides' ($takes -eq "H,$first,$(if ($first -eq 'A') { 'B' } else { 'A' })") $takes
    Check 'ties: never two holders at once' (Test-NoOverlap $e)

    # --- 5. stall limit and moving queue ----------------------------------------------------------------------
    $d = Join-Path $tmp 'stall'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'stall.events'; $rel = Join-Path $tmp 'stall.release'
    $h = Start-Participant $d build stuck H $ev -ReleaseFile $rel
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.What -eq 'take' }) } 60)
    $x = Start-Participant $d run run X $ev -StallSec 3
    $ok = Wait-Until { (Read-Events $ev | Where-Object { $_.What -eq 'error' -and $_.Id -eq 'X' }) } 30
    $msg = (Read-Events $ev | Where-Object { $_.What -eq 'error' -and $_.Id -eq 'X' } | Select-Object -First 1).Rest
    Check 'stall: waiter behind stuck holder fails naming holder' ($ok -and $msg -match 'did not move' -and $msg -match "BUILDING-stuck-$($h.Id)") $msg
    Check 'stall: request removed after stall failure' (-not (Test-Path (Join-Path $d "MEASURE-WANTED-run-$($x.Id).lock")))
    New-Item -ItemType File $rel | Out-Null

    $d = Join-Path $tmp 'moving'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'moving.events'
    $m = foreach ($n in 1..3) { $p = Start-Participant $d run run "M$n" $ev 2000; [void](Wait-Request $d $p 'MEASURE-WANTED-run'); $p }
    $x = Start-Participant $d run run X $ev 200 -StallSec 3
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'X' -and $_.What -in 'release', 'error' }) } 60)
    $e = Read-Events $ev
    $xt = $e | Where-Object { $_.Id -eq 'X' -and $_.What -eq 'take' }
    $xl = Get-Content (Join-Path $d 'queue-turns.log') | Where-Object { ($_ -split "`t")[3] -eq "$($x.Id)" } | Select-Object -First 1
    $waitedSec = if ($xl) { [int](($xl -split "`t")[4]) } else { 0 }
    Check 'stall: no error while queue moves past stall limit' ($xt -and -not ($e | Where-Object What -eq 'error') -and $waitedSec -ge 4) "waited $waitedSec s"

    # --- 6. machine-turn.ps1 wrapper, batches, ceiling, quiesce, Job cleanup, nesting -------------------------
    $d = Join-Path $tmp 'wrap'; New-Item -ItemType Directory $d | Out-Null
    $turn = Join-Path $PSScriptRoot 'machine-turn.ps1'
    & $pwsh -NoProfile -File $turn -LockDir $d -Task t-1 -PollMs 200 -SettleMs 200 -- $pwsh -NoProfile -Command 'exit 3' | Out-Null
    Check 'wrapper: exit code matches child' ($LASTEXITCODE -eq 3) "$LASTEXITCODE"
    $pidFile = Join-Path $tmp 'child.pid'
    $t = [Diagnostics.Stopwatch]::StartNew()
    & $pwsh -NoProfile -File $turn -LockDir $d -Task t-1 -TimeoutSec 2 -PollMs 200 -SettleMs 200 -- $pwsh -NoProfile -Command "`$PID | Set-Content '$pidFile'; Start-Sleep 60" | Out-Null
    $code = $LASTEXITCODE
    $child = if (Test-Path $pidFile) { [int](Get-Content $pidFile) } else { 0 }
    Check 'wrapper: hang guard kills child and exits 124' ($code -eq 124 -and $t.Elapsed.TotalSeconds -lt 30 -and $child -and -not (Get-Process -Id $child -ErrorAction SilentlyContinue)) "exit $code"
    & $pwsh -NoProfile -File $turn -LockDir $d -Task t-1 -PollMs 200 -SettleMs 200 -- cmd /c "echo -p larp --locked -- --test-threads=4" | Out-Null
    Check 'wrapper: command options pass through' ($LASTEXITCODE -eq 0)
    Check 'wrapper: no lock left and 3 build turns logged' (-not @(Get-ChildItem $d -Filter '*.lock').Count -and @(Get-Turns $d).Count -eq 3)

    # Batch via machine-turn.ps1 -Kind batch
    $d = Join-Path $tmp 'batch'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'batch.events'; $rel = Join-Path $tmp 'batch.release'
    $h = Start-Participant $d run run H $ev -ReleaseFile $rel
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.What -eq 'take' -and $_.Id -eq 'H' }) } 60)
    $b = Start-Participant $d build tb B $ev 600; [void](Wait-Request $d $b 'BUILD-WANTED-tb')
    $bt = Start-Process -FilePath $pwsh -PassThru -WindowStyle Hidden -ArgumentList (Join-Args @('-NoProfile', '-File', $turn, '-LockDir', $d, '-Task', 'ab-v16', '-Kind', 'batch',
        '-PollMs', '200', '-SettleMs', '300', '--', $pwsh, '-NoProfile', '-File', $participant, '-Lib', $lib, '-Dir', $d, '-Kind', 'battery', '-Task', 'x', '-Id', 'BT',
        '-Events', $ev, '-HoldMs', '700', '-Members', '2', '-Self', $participant))
    $procs.Add($bt)
    [void](Wait-Request $d $bt 'BATCH-WANTED-ab-v16')
    Check 'batch: companion lock written with request' (Test-Path (Join-Path $d "MEASURE-WANTED-batch-$($bt.Id).lock"))
    New-Item -ItemType File $rel | Out-Null
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.What -eq 'take' -and $_.Id -eq 'BT' }) } 60)
    $b2 = Start-Participant $d build tb2 B2 $ev 300; [void](Wait-Request $d $b2 'BUILD-WANTED-tb2')
    $r2 = Start-Participant $d run run R2 $ev 300; [void](Wait-Request $d $r2 'MEASURE-WANTED-run')
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'R2' -and $_.What -in 'release', 'error' }) -or (Read-Events $ev | Where-Object What -eq 'error') } 120)
    $e = Read-Events $ev
    $takes = @($e | Where-Object What -eq 'take' | ForEach-Object Id) -join ','
    Check 'batch: ordering H,B,BT,BT-m1,BT-m2,B2,R2' ($takes -eq 'H,B,BT,BT-m1,BT-m2,B2,R2') $takes
    Check 'batch: no errors' (-not @($e | Where-Object What -eq 'error').Count)
    Check 'batch: no locks left' (-not @(Get-ChildItem $d -Filter '*.lock').Count)

    # AST discipline: ab-run.ps1 uses Get-BatchMembership and delegates to machine-turn.ps1, never Enter-BatchTurn directly
    $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot 'ab-run.ps1'), [ref]$null, [ref]$errs)
    $calls = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.CommandAst] }, $true) | ForEach-Object { $_.GetCommandName() })
    Check 'ab-run.ps1: runs inside batch via machine-turn.ps1, never calls Enter-BatchTurn directly' (($calls -contains 'Get-BatchMembership') -and -not ($calls | Where-Object { $_ -in 'Enter-BatchTurn', 'Step-BatchTurn' })) ($calls -join ',')

    # 2 h ceiling
    $d = Join-Path $tmp 'ceiling'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'ceiling.events'; $rel = Join-Path $tmp 'ceiling.release'
    $bt = Enter-BatchTurn -LockDir $d -Task 'ab-m26' -PollMs 200 -SettleMs 200 6>$null
    Check 'ceiling: fresh batch has room' (Test-BatchRoom $bt 1500)
    $env:HARNESS_BATCH = $bt.Hold
    $m1 = Start-Participant $d run run M1 $ev -ReleaseFile $rel
    $env:HARNESS_BATCH = $null
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'M1' -and $_.What -eq 'take' }) } 30)
    $bx = Start-Participant $d build tx BX $ev 500; [void](Wait-Request $d $bx 'BUILD-WANTED-tx')
    $bt.Started = [datetime]::UtcNow.AddSeconds(-7190)
    $same = Step-BatchCeiling $bt 60 6>$null
    Check 'ceiling: closes while member measures' ($same.Hold -eq $bt.Hold -and ([IO.File]::ReadAllText($bt.Hold) -match 'closing=1'))
    $env:HARNESS_BATCH = $bt.Hold
    $m2 = Start-Participant $d run run M2 $ev 300
    $env:HARNESS_BATCH = $null
    [void](Wait-Request $d $m2 'MEASURE-WANTED-run')
    New-Item -ItemType File $rel | Out-Null
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'M1' -and $_.What -eq 'release' }) } 30)
    Start-Sleep -Milliseconds 800
    Check 'ceiling: no member starts while closing' (-not (Read-Events $ev | Where-Object { $_.Id -eq 'M2' }))
    $bt2 = Step-BatchCeiling $same 60 6>$null
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'M2' -and $_.What -in 'release', 'error' }) } 30)
    $kinds = @(Get-Turns $d | ForEach-Object { ($_ -split "`t")[1] }) -join ','
    Check 'ceiling: yields to build, re-queues, runs waiting member' ($kinds -eq 'batch,run,build,batch,run') $kinds
    Exit-BatchTurn $bt2
    Check 'ceiling: batch released cleanly' (-not @(Get-ChildItem $d -Filter '*.lock').Count)

    # Quiesce + since_build_s
    $d = Join-Path $tmp 'quiesce'; New-Item -ItemType Directory $d | Out-Null
    $ev = Join-Path $tmp 'quiesce.events'
    $q1 = Start-Participant $d build tq Q1 $ev 300
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'Q1' -and $_.What -eq 'release' }) } 60)
    $qr = Start-Participant $d run run QR $ev 200 -QuiesceSec 4
    [void](Wait-Until { (Read-Events $ev | Where-Object { $_.Id -eq 'QR' -and $_.What -in 'release', 'error' }) } 60)
    $e = Read-Events $ev
    $gap = ([long]($e | Where-Object { $_.Id -eq 'QR' -and $_.What -eq 'take' }).Rest - [long]($e | Where-Object { $_.Id -eq 'Q1' -and $_.What -eq 'release' }).Rest) / 1e7
    Check 'quiesce: run waits at least quiesce seconds after build' ($gap -ge 3.5) "gap $gap s"

    # Job object kills child on wrapper kill
    $d = Join-Path $tmp 'killed'; New-Item -ItemType Directory $d | Out-Null
    $pidFile = Join-Path $tmp 'killed-child.pid'
    $wk = Start-Process -FilePath $pwsh -PassThru -WindowStyle Hidden -ArgumentList (Join-Args @('-NoProfile', '-File', $turn, '-LockDir', $d, '-Task', 'k-1', '-PollMs', '200', '-SettleMs', '200', '--',
        $pwsh, '-NoProfile', '-Command', "`$PID | Set-Content '$pidFile'; Start-Sleep 120"))
    $procs.Add($wk)
    [void](Wait-Until { Test-Path $pidFile } 60)
    $child = [int](Get-Content $pidFile)
    Stop-Process -Id $wk.Id -Force
    $gone = Wait-Until { -not (Get-Process -Id $child -ErrorAction SilentlyContinue) } 15
    Check 'job: killing wrapper kills child' $gone "child $child"
    Check 'job: dead hold cleaned by next snapshot' ((@(Get-QueueSnapshot $d).Dead | ForEach-Object Name) -contains "BUILDING-k-1-$($wk.Id).lock" -and -not (Test-Path (Join-Path $d "BUILDING-k-1-$($wk.Id).lock")))

    # Nested machine-turn
    $d = Join-Path $tmp 'nested'; New-Item -ItemType Directory $d | Out-Null
    $marker = Join-Path $tmp 'nested.ran'
    $out = & $pwsh -NoProfile -File $turn -LockDir $d -Task outer -PollMs 200 -SettleMs 200 -StallSec 20 -- $pwsh -NoProfile -File $turn -LockDir $d -Task inner -PollMs 200 -SettleMs 200 -StallSec 20 -- $pwsh -NoProfile -Command "Set-Content '$marker' x" 2>&1 | Out-String
    Check 'nested: wrapper inside wrapper uses outer turn without deadlock' ($LASTEXITCODE -eq 0 -and (Test-Path $marker) -and $out -match 'inside the build turn') $out
} finally {
    foreach ($p in $procs) { if (-not $p.HasExited) { try { $p.Kill($true) } catch { } } }
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

Write-Host ("{0} passed, {1} failed" -f $script:passed, $script:failed)
exit $(if ($script:failed) { 1 } else { 0 })
