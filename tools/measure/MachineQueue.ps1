<#
  MachineQueue.ps1 - one shared queue per machine for game runs, builds, warm jobs, and batches
  (Porto tasks M15 and M26, ADR 0039; adapted from moesuito-dev/victory-native
  tools/measure/MachineQueue.ps1 at commit de82dc152f928e74360a0283e1c709933b9efcba,
  GPL-3.0-or-later, Porto and victory-native contributors).

  Dot-sourced by auto-run.ps1, machine-turn.ps1, ab-run.ps1, and test-queue.ps1. Uses the exact
  same lock folder (harness.psd1's LockDir) and wire format as victory-native, and detects BOTH
  larp.exe and victory.exe so a fork run and a victory-native run never overlap on one machine.

  Lock files in LockDir (pid is the last dash-separated field; MEASURING.lock stores it in its body):
    MEASURE-WANTED-run-<pid>.lock    a run waiting for its turn
    MEASURING.lock                   the run measuring
    BUILD-WANTED-<task>-<pid>.lock   a build waiting for its turn
    BUILDING-<task>-<pid>.lock       the build holding its turn
    BUILDING-warm-<pid>.lock         a warm job (runs only when nothing waits or holds)
    BATCH-WANTED-<task>-<pid>.lock   a battery waiting for its turn (queues as a run)
    BATCH-<task>-<pid>.lock          the battery holding the machine for its member runs (at most 2 h)
    MEASURE-WANTED-<other>.lock      legacy batch lock: builds wait for it
#>

$script:QueueStallSec = 8100        # 2 h 15 min without the queue moving
$script:QueueLegacySec = 7200       # a lock with no pid counts for 2 h
$script:QueueTurnLog = 'queue-turns.log'
$script:QueueTicksSlack = 20000000  # 2 s, in FILETIME ticks
$script:QueueQuiesceSec = 60        # between a build's (or warm job's) end and the next MEASURING take
$script:QueueBatchSec = 7200        # ceiling of one batch lock
$script:QueueHoldKinds = @('run-hold', 'build-hold', 'warm-hold', 'batch-hold')
$script:QueueWaitKinds = @('run-wait', 'build-wait', 'batch-wait')
$script:QueueGameNames = @('larp', 'victory')

# Allowed batch task IDs (ADR 0039 section 3): m5, g8, m13-<arm>, checkpoint-<arm>, ab-<task>.
function Test-BatchTask([string]$Task) {
    $Task -cmatch '^(m5|g8)$' -or $Task -cmatch '^(m13|checkpoint|ab)-[A-Za-z0-9][A-Za-z0-9_.-]*$'
}

# Lock folder: -LockDir, else harness.psd1's LockDir (shared with victory-native), else "bin" beside LogsDir.
function Resolve-QueueDir([string]$LockDir = '', [string]$ScriptRoot = $PSScriptRoot) {
    if ($LockDir) { return $LockDir }
    if (-not (Get-Command Find-HarnessConfig -ErrorAction SilentlyContinue)) { . (Join-Path $PSScriptRoot 'Harness.ps1') }
    $path = Find-HarnessConfig '' $ScriptRoot
    if ($path) {
        $file = Import-PowerShellDataFile -LiteralPath $path
        if ($file.LockDir) { return [string]$file.LockDir }
        if ($file.LogsDir) { return [System.IO.Path]::Combine([System.IO.Path]::GetDirectoryName(([string]$file.LogsDir).TrimEnd('\', '/')), 'bin') }
    }
    throw 'where is the lock folder? Pass -LockDir, or set LockDir (or LogsDir) in harness.psd1'
}

if (-not ('MachineQueueNative' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MachineQueueNative {
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [DllImport("kernel32.dll")] static extern bool GetProcessTimes(IntPtr h, out long created, out long exited, out long kernel, out long user);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateJobObject(IntPtr attributes, string name);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr job, int infoClass, IntPtr info, uint length);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();

    // -1: no such process (or exited); 0: alive, start unreadable; else creation FILETIME (UTC).
    public static long ProcessStart(int pid) {
        if (pid <= 0) return -1;
        IntPtr h = OpenProcess(0x1000, false, pid);   // PROCESS_QUERY_LIMITED_INFORMATION
        if (h == IntPtr.Zero) return Marshal.GetLastWin32Error() == 87 ? -1 : 0;   // 87: no such process
        try {
            uint code;
            if (!GetExitCodeProcess(h, out code) || code != 259) return -1;   // 259: STILL_ACTIVE
            long created, exited, kernel, user;
            return GetProcessTimes(h, out created, out exited, out kernel, out user) ? created : 0;
        } finally { CloseHandle(h); }
    }

    [StructLayout(LayoutKind.Sequential)] struct Basic {
        public long PerProcessUserTimeLimit; public long PerJobUserTimeLimit; public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize; public UIntPtr MaximumWorkingSetSize; public uint ActiveProcessLimit;
        public UIntPtr Affinity; public uint PriorityClass; public uint SchedulingClass;
    }
    [StructLayout(LayoutKind.Sequential)] struct IoCounters { public ulong A, B, C, D, E, F; }
    [StructLayout(LayoutKind.Sequential)] struct Extended {
        public Basic BasicLimits; public IoCounters Io; public UIntPtr ProcessMemoryLimit; public UIntPtr JobMemoryLimit;
        public UIntPtr PeakProcessMemoryUsed; public UIntPtr PeakJobMemoryUsed;
    }
    static IntPtr job = IntPtr.Zero;

    public static bool KillChildrenWithMe() {
        if (job != IntPtr.Zero) return true;
        IntPtr j = CreateJobObject(IntPtr.Zero, null);
        if (j == IntPtr.Zero) return false;
        Extended info = new Extended();
        info.BasicLimits.LimitFlags = 0x2000;   // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        int length = Marshal.SizeOf(typeof(Extended));
        IntPtr p = Marshal.AllocHGlobal(length);
        try {
            Marshal.StructureToPtr(info, p, false);
            if (!SetInformationJobObject(j, 9, p, (uint)length)) { CloseHandle(j); return false; }
        } finally { Marshal.FreeHGlobal(p); }
        if (!AssignProcessToJobObject(j, GetCurrentProcess())) { CloseHandle(j); return false; }
        job = j;
        return true;
    }
}
'@
}

function Get-ProcessStartTicks([int]$Id) {
    $s = [MachineQueueNative]::ProcessStart($Id)
    if ($s -lt 0) { return $null }
    return [long]$s
}

# Detect whether larp.exe or victory.exe is currently running (excluding Cargo test binaries).
function Get-QueueRunningGames {
    param([object[]]$Processes = $null)
    if ($null -eq $Processes) {
        $Processes = @(Get-Process -Name 'larp', 'victory' -ErrorAction SilentlyContinue)
    }
    $names = [System.Collections.Generic.List[string]]::new()
    foreach ($p in $Processes) {
        $raw = if ($p.PSObject.Properties['ProcessName'] -and $p.ProcessName) { [string]$p.ProcessName } else { [string]$p.Name }
        $n = $raw -replace '(?i)\.exe$', ''
        if ($n -match '-[0-9a-f]{16}$') { continue }
        $nl = $n.ToLowerInvariant()
        if ($script:QueueGameNames -contains $nl -and -not $names.Contains("$nl.exe")) {
            $names.Add("$nl.exe")
        }
    }
    @($names | Sort-Object)
}

function Test-QueueGameRunning {
    param([object[]]$Processes = $null)
    return [bool]((Get-QueueRunningGames -Processes $Processes).Count -gt 0)
}

function Get-QueueLockInfo([string]$Name, [string]$Content = '') {
    if ($Name -notmatch '\.lock$') { return $null }
    $base = $Name.Substring(0, $Name.Length - 5)
    $kind = $null; $rest = ''
    if ($base -ceq 'MEASURING') { $kind = 'run-hold' }
    elseif ($base.StartsWith('MEASURE-WANTED-run-', [StringComparison]::Ordinal)) { $kind = 'run-wait'; $rest = 'run-' + $base.Substring(19) }
    elseif ($base.StartsWith('MEASURE-WANTED-', [StringComparison]::Ordinal)) { $kind = 'legacy-batch'; $rest = $base.Substring(15) }
    elseif ($base.StartsWith('BUILD-WANTED-', [StringComparison]::Ordinal)) { $kind = 'build-wait'; $rest = $base.Substring(13) }
    elseif ($base.StartsWith('BATCH-WANTED-', [StringComparison]::Ordinal)) { $kind = 'batch-wait'; $rest = $base.Substring(13) }
    elseif ($base.StartsWith('BATCH-', [StringComparison]::Ordinal)) { $kind = 'batch-hold'; $rest = $base.Substring(6) }
    elseif ($base -ceq 'BUILDING-warm' -or $base -cmatch '^BUILDING-warm-\d+$') { $kind = 'warm-hold'; $rest = $base.Substring(9) }
    elseif ($base.StartsWith('BUILDING-', [StringComparison]::Ordinal)) { $kind = 'build-hold'; $rest = $base.Substring(9) }
    if (-not $kind -or ($kind -ne 'run-hold' -and (-not $rest -or $rest -ceq 'run-'))) { return $null }
    $task = $rest; $id = 0
    if ($kind -eq 'run-hold') { $task = 'run' }
    else {
        $cut = $rest.LastIndexOf('-')
        if ($cut -gt 0 -and $rest.Substring($cut + 1) -match '^\d+$') {
            $task = $rest.Substring(0, $cut)
            $n = [long]0
            if ([long]::TryParse($rest.Substring($cut + 1), [ref]$n) -and $n -le [int]::MaxValue) { $id = [int]$n }
        }
    }
    $start = [long]0; $req = ''; $reqAt = [long]0
    $n = [long]0
    if (-not $id -and $Content -match '(?:^|\s)pid=(\d+)(?:\s|$)' -and [long]::TryParse($Matches[1], [ref]$n) -and $n -le [int]::MaxValue) { $id = [int]$n }
    if ($Content -match '(?:^|\s)start=(\d+)(?:\s|$)' -and [long]::TryParse($Matches[1], [ref]$n)) { $start = $n }
    if ($Content -match '(?:^|\s)req=(\S+)') { $req = $Matches[1] }
    if ($Content -match '(?:^|\s)reqat=(\d+)(?:\s|$)' -and [long]::TryParse($Matches[1], [ref]$n)) { $reqAt = $n }
    $batch = if ($Content -match '(?:^|\s)batch=(\S+)') { $Matches[1] } else { '' }
    $closing = $Content -match '(?:^|\s)closing=1(?:\s|$)'
    $taken = $Content -match '(?:^|\s)taken=1(?:\s|$)'
    [pscustomobject]@{
        Name = $Name; Kind = $kind; Task = $task; Pid = $id; Start = $start; Req = $req; ReqAt = $reqAt
        Batch = $batch; Closing = $closing; Taken = $taken; Written = [datetime]::MinValue; Live = $true; Legacy = $false
    }
}

function Get-QueueLockState($Info, [object]$ProcStart = 'ask', [long]$NowTicks = 0) {
    if (-not $NowTicks) { $NowTicks = [datetime]::UtcNow.ToFileTimeUtc() }
    $written = $Info.Written.ToFileTimeUtc()
    if (-not $Info.Pid) { if (($NowTicks - $written) -lt ([long]$script:QueueLegacySec * 10000000)) { return 'live' } else { return 'expired' } }
    $s = if ($ProcStart -is [string] -and $ProcStart -eq 'ask') { Get-ProcessStartTicks $Info.Pid } else { $ProcStart }
    if ($null -eq $s) { return 'dead' }
    if ($s -eq 0) { return 'live' }
    if ($Info.Start) { if ([math]::Abs($s - $Info.Start) -le $script:QueueTicksSlack) { return 'live' } else { return 'dead' } }
    if ($s -le ($written + $script:QueueTicksSlack)) { return 'live' } else { return 'dead' }
}

function Remove-DeadQueueLock([string]$Path, [string]$Content, [datetime]$Written) {
    try {
        $now = [System.IO.File]::ReadAllText($Path)
        if ($now -cne $Content -or (Get-Item -LiteralPath $Path).LastWriteTimeUtc -ne $Written) { return $false }
        Remove-Item -LiteralPath $Path -Force -ErrorAction Stop
        return $true
    } catch { return $false }
}

function Compare-QueueOrder($A, $B) {
    $c = $A.Written.Ticks.CompareTo($B.Written.Ticks)
    if ($c) { return $c }
    return [math]::Sign([string]::CompareOrdinal($A.Name, $B.Name))
}

function Sort-QueueRequests([object[]]$Requests) {
    $list = [System.Collections.Generic.List[object]]::new()
    foreach ($r in $Requests) { if ($r) { $list.Add($r) } }
    $list.Sort([System.Comparison[object]] { param($a, $b) Compare-QueueOrder $a $b })
    return , $list.ToArray()
}

<#
  Select whose turn is next from live locks. $GameRunning is true when either larp.exe or
  victory.exe is running with no lock (keeping builds out while a game is active).
#>
function Select-NextTurn([object[]]$Live, [string]$LastKind = '', [bool]$GameRunning = $false, [string]$Member = '') {
    $Live = @($Live | Where-Object { $_ })
    $batchOf = { param($name) $i = Get-QueueLockInfo $name; if ($i) { "$($i.Task)|$($i.Pid)" } else { '' } }
    $pending = @($Live | Where-Object { $_.Kind -eq 'batch-wait' } | ForEach-Object { "$($_.Task)|$($_.Pid)" })
    if ($Member) {
        $hold = @($Live | Where-Object { $_.Kind -eq 'batch-hold' -and $_.Name -eq $Member }) | Select-Object -First 1
        if ($hold) {
            if ($hold.Closing -or -not $hold.Taken) { return $null }
            if (@($Live | Where-Object { $_.Kind -in $script:QueueHoldKinds -and $_.Name -ne $Member }).Count) { return $null }
            $members = Sort-QueueRequests @($Live | Where-Object { $_.Kind -eq 'run-wait' -and $_.Batch -eq $Member })
            if ($members.Count) { return $members[0] } else { return $null }
        }
        if ((& $batchOf $Member) -in $pending) { return $null }
    }
    if (@($Live | Where-Object { $_.Kind -in $script:QueueHoldKinds }).Count) { return $null }
    $batchPids = @($Live | Where-Object { $_.Kind -in 'batch-wait', 'batch-hold' } | ForEach-Object { $_.Pid })
    $buildsOut = $GameRunning -or [bool](@($Live | Where-Object { $_.Kind -eq 'legacy-batch' -and -not ($_.Pid -and $_.Pid -in $batchPids) }).Count)
    $waits = Sort-QueueRequests @($Live | Where-Object {
            ($_.Kind -eq 'run-wait' -and -not ($_.Batch -and (& $batchOf $_.Batch) -in $pending)) -or $_.Kind -eq 'batch-wait' -or ($_.Kind -eq 'build-wait' -and -not $buildsOut) })
    if (-not $waits.Count) { return $null }
    $prefer = switch ($LastKind) { 'run' { @('build-wait') } 'batch' { @('build-wait') } 'build' { @('run-wait', 'batch-wait') } 'warm' { @('run-wait', 'batch-wait') } default { @() } }
    foreach ($w in $waits) { if ($w.Kind -in $prefer) { return $w } }
    return $waits[0]
}

function Read-QueueTurnLog([string]$LockDir) {
    $p = Join-Path $LockDir $script:QueueTurnLog
    if (-not (Test-Path -LiteralPath $p)) { return @() }
    for ($try = 0; $try -lt 20; $try++) {
        try {
            $fs = [System.IO.File]::Open($p, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read,
                [System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete)
            try { $text = (New-Object System.IO.StreamReader($fs)).ReadToEnd() } finally { $fs.Close() }
            return @($text -split "`r?`n" | Where-Object { $_ })
        } catch { Start-Sleep -Milliseconds 50 }
    }
    Write-Host "queue: could not read the turn log $p"
    return @()
}

function Get-QueueLastKind([string]$LockDir) {
    $lines = @(Read-QueueTurnLog $LockDir)
    for ($i = $lines.Count - 1; $i -ge 0; $i--) {
        $f = $lines[$i] -split "`t"
        if ($f.Count -ge 2 -and $f[1] -and -not $f[1].EndsWith('-end')) { return $f[1] }
    }
    return ''
}

function Get-SinceBuildInfo([string]$LockDir, [datetime]$At = [datetime]::UtcNow) {
    $atUtc = $At.ToUniversalTime()
    $styles = [System.Globalization.DateTimeStyles]::AdjustToUniversal -bor [System.Globalization.DateTimeStyles]::AssumeUniversal
    $entries = foreach ($line in @(Read-QueueTurnLog $LockDir)) {
        $f = $line -split "`t"
        if ($f.Count -lt 4) { continue }
        $t = [datetime]::MinValue
        if (-not [datetime]::TryParse($f[0], [cultureinfo]::InvariantCulture, $styles, [ref]$t)) { continue }
        if ($t -gt $atUtc) { continue }
        [pscustomobject]@{ T = $t; Kind = $f[1]; Key = "$($f[2])|$($f[3])"; Note = $(if ($f.Count -ge 6) { $f[5] } else { '' }) }
    }
    $entries = @($entries | Sort-Object T)
    $open = @{}; $lastEnd = $null; $lastEndNote = ''; $lastStart = $null
    foreach ($e in $entries) {
        switch ($e.Kind) {
            { $_ -in 'build', 'warm' } { $k = "$($e.Kind)|$($e.Key)"; $open[$k] = $e.T; $lastStart = [pscustomobject]@{ T = $e.T; K = $k } }
            { $_ -in 'build-end', 'warm-end' } {
                $open.Remove(($e.Kind -replace '-end$', '') + "|$($e.Key)")
                if (-not $lastEnd -or $e.T -ge $lastEnd) { $lastEnd = $e.T; $lastEndNote = $e.Note }
            }
        }
    }
    if ($lastStart -and $open.ContainsKey($lastStart.K)) {
        $next = $entries | Where-Object { $_.T -gt $lastStart.T } | Select-Object -First 1
        return [pscustomobject]@{ Seconds = $null; Note = 'build end unknown'; QuiesceFrom = $(if ($next) { $next.T } else { $lastStart.T }) }
    }
    if (-not $lastEnd) { return [pscustomobject]@{ Seconds = $null; Note = ''; QuiesceFrom = $null } }
    [pscustomobject]@{
        Seconds = [int][math]::Floor(($atUtc - $lastEnd).TotalSeconds)
        Note = $(if ($lastEndNote -eq 'approx') { 'build end approximate' } else { '' })
        QuiesceFrom = $lastEnd
    }
}

function Get-SinceBuildSec([string]$LockDir, [datetime]$At = [datetime]::UtcNow) { (Get-SinceBuildInfo $LockDir $At).Seconds }

function Get-QueueSnapshot([string]$LockDir, [object[]]$Processes = $null) {
    $nowTicks = [datetime]::UtcNow.ToFileTimeUtc()
    $live = @(); $dead = @(); $expired = @(); $warn = @()
    foreach ($f in @(Get-ChildItem -LiteralPath $LockDir -Filter '*.lock' -File -ErrorAction SilentlyContinue)) {
        $content = ''
        try { $content = [System.IO.File]::ReadAllText($f.FullName) } catch { continue }
        $i = Get-QueueLockInfo $f.Name $content
        if (-not $i) { continue }
        try { $i.Written = $f.LastWriteTimeUtc } catch { continue }
        $i.Legacy = -not $i.Pid
        $state = Get-QueueLockState $i -NowTicks $nowTicks
        $i.Live = $state -eq 'live'
        switch ($state) {
            'live' { $live += $i; if ($i.Legacy) { $warn += "lock with no pid, counted for 2 h from its write time: $($i.Name)" } }
            'dead' {
                $dead += $i
                if ((Remove-DeadQueueLock $f.FullName $content $i.Written) -and $i.Kind -in 'build-hold', 'warm-hold') {
                    Add-QueueTurnLog $LockDir ($i.Kind -replace '-hold$', '-end') $i.Task $i.Pid 0 -At $i.Written -Note 'approx'
                }
            }
            default { $expired += $i; $warn += "lock with no pid, over 2 h old, ignored and left for a person: $($i.Name)" }
        }
    }
    $games = @(Get-QueueRunningGames -Processes $Processes)
    $running = $games.Count -gt 0
    [pscustomobject]@{
        Live = $live; Dead = $dead; Expired = $expired; Warnings = $warn; LastKind = (Get-QueueLastKind $LockDir)
        RunningGames = $games
        GameRunning = $running
        VictoryRunning = $running
    }
}

function Add-QueueTurnLog([string]$LockDir, [string]$Kind, [string]$Task, [int]$OwnerPid, [double]$WaitedSec, [datetime]$At = [datetime]::MinValue, [string]$Note = '') {
    $when = if ($At -eq [datetime]::MinValue) { [datetime]::UtcNow } else { $At.ToUniversalTime() }
    $line = "{0}`t{1}`t{2}`t{3}`t{4}{5}`n" -f $when.ToString('yyyy-MM-ddTHH:mm:ss.fffZ'), $Kind, $Task, $OwnerPid, [math]::Round($WaitedSec), $(if ($Note) { "`t$Note" } else { '' })
    for ($i = 0; $i -lt 20; $i++) {
        try { [System.IO.File]::AppendAllText((Join-Path $LockDir $script:QueueTurnLog), $line); return } catch { Start-Sleep -Milliseconds 50 }
    }
    Write-Host "queue: could not write the turn log: $line"
}

function New-QueueLockFile([string]$Path, [string]$Content) {
    try {
        $fs = [System.IO.File]::Open($Path, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::ReadWrite)
    } catch [System.IO.IOException] { return $false }
    try { $b = [System.Text.Encoding]::UTF8.GetBytes($Content); $fs.Write($b, 0, $b.Length) } finally { $fs.Close() }
    return $true
}

function Format-QueueLock($i, [datetime]$Now = [datetime]::UtcNow) {
    '{0} ({1}{2}, {3:N0} s old)' -f $i.Name, $i.Kind, $(if ($i.Pid) { ", pid $($i.Pid)" } else { ', no pid' }), ($Now - $i.Written).TotalSeconds
}

function Confirm-QueueHold([string]$LockDir, [string]$HoldName, [string]$ReqName, [long]$ReqAt, [int]$SettleMs, [string]$Ignore = '') {
    $mine = [pscustomobject]@{ Name = $ReqName; Written = [datetime]::FromFileTimeUtc($ReqAt) }
    for ($round = 0; $round -lt 4; $round++) {
        Start-Sleep -Milliseconds $SettleMs
        $snap = Get-QueueSnapshot $LockDir
        $others = @($snap.Live | Where-Object { $_.Kind -in $script:QueueHoldKinds -and $_.Name -ne $HoldName -and $_.Name -ne $Ignore })
        if (-not $others.Count) { return $true }
        $yield = $false
        foreach ($o in $others) {
            if ($o.Kind -eq 'warm-hold' -and $o.Pid) { continue }
            if (-not $o.ReqAt -or -not $o.Req) { $yield = $true; break }
            $theirs = [pscustomobject]@{ Name = $o.Req; Written = [datetime]::FromFileTimeUtc($o.ReqAt) }
            if ((Compare-QueueOrder $theirs $mine) -lt 0) { $yield = $true; break }
        }
        if ($yield) { break }
    }
    Remove-Item -LiteralPath (Join-Path $LockDir $HoldName) -Force -ErrorAction SilentlyContinue
    return $false
}

function Enter-MachineTurn {
    param(
        [Parameter(Mandatory)][string]$LockDir,
        [ValidateSet('run', 'build', 'batch')][string]$Kind = 'run',
        [string]$Task = 'run',
        [string]$Note = '',
        [int]$StallSec = $script:QueueStallSec,
        [int]$PollMs = 15000,
        [int]$SettleMs = 5000,
        [int]$QuiesceSec = $script:QueueQuiesceSec,
        [int]$OwnerPid = $PID
    )
    if ($Kind -eq 'run') { $Task = 'run' }
    if ($Task -notmatch '^[A-Za-z0-9][A-Za-z0-9_.-]*$') { throw "a task id is letters, digits, '.', '_' and '-': '$Task'" }
    if ($Kind -eq 'build' -and $Task -eq 'warm') { throw "'warm' is the warm jobs' name; give the build another task id" }
    if ($Kind -eq 'batch' -and -not (Test-BatchTask $Task)) { throw "only a battery a task file lists may declare a batch (m5, m13-<arm>, g8, checkpoint-<arm>, ab-<task>; ADR 0039 section 3), not '$Task'" }
    if (-not (Test-Path -LiteralPath $LockDir)) { New-Item -ItemType Directory -Force -Path $LockDir | Out-Null }
    $inherited = Get-InheritedTurn $LockDir
    if ($Kind -eq 'build' -and $inherited) {
        Write-Host "queue: inside the build turn of $([System.IO.Path]::GetFileName($inherited)); not queueing again"
        return [pscustomobject]@{ LockDir = $LockDir; Kind = 'build'; Task = $Task; Pid = $OwnerPid; Hold = $null; Inherited = $inherited; Waited = 0 }
    }
    $member = if ($Kind -eq 'run') { Get-BatchMembership $LockDir } else { '' }
    $myStart = Get-ProcessStartTicks $OwnerPid
    if (-not $myStart) { $myStart = 0 }
    $reqName = switch ($Kind) { 'run' { "MEASURE-WANTED-run-$OwnerPid.lock" } 'build' { "BUILD-WANTED-$Task-$OwnerPid.lock" } 'batch' { "BATCH-WANTED-$Task-$OwnerPid.lock" } }
    $holdName = switch ($Kind) { 'run' { 'MEASURING.lock' } 'build' { "BUILDING-$Task-$OwnerPid.lock" } 'batch' { "BATCH-$Task-$OwnerPid.lock" } }
    $req = Join-Path $LockDir $reqName
    $note = ($Note -replace '\s+', '_')
    $extra = if ($member) { " batch=$member" } else { '' }
    $request = { "pid=$OwnerPid start=$myStart kind=$Kind task=$Task$extra at=$([datetime]::UtcNow.ToString('o')) note=$note" }
    [System.IO.File]::WriteAllText($req, (& $request))
    $reqAt = (Get-Item -LiteralPath $req).LastWriteTimeUtc.ToFileTimeUtc()
    $companion = $null
    if ($Kind -eq 'batch') {
        $companion = Join-Path $LockDir "MEASURE-WANTED-batch-$OwnerPid.lock"
        [System.IO.File]::WriteAllText($companion, "pid=$OwnerPid start=$myStart kind=batch task=$Task at=$([datetime]::UtcNow.ToString('o'))")
    }
    if ($member) { Write-Host "queue: a member run of $member" }
    $total = [System.Diagnostics.Stopwatch]::StartNew()
    $still = [System.Diagnostics.Stopwatch]::StartNew()
    $sig = $null; $said = $false; $warnedExpired = $false; $quiesced = 0
    try {
        while ($true) {
            $snap = Get-QueueSnapshot $LockDir
            foreach ($w in $snap.Warnings) { if (-not $said) { Write-Host "queue: $w" } }
            $me = $snap.Live | Where-Object { $_.Name -eq $reqName } | Select-Object -First 1
            if (-not $me) {
                [System.IO.File]::WriteAllText($req, (& $request))
                $reqAt = (Get-Item -LiteralPath $req).LastWriteTimeUtc.ToFileTimeUtc()
                Write-Host "queue: our request $reqName was gone; written again"
                continue
            }
            $batchHere = $member -and @($snap.Live | Where-Object { $_.Name -eq $member -or ($_.Kind -eq 'batch-wait' -and $_.Name -eq ($member -replace '^BATCH-', 'BATCH-WANTED-')) }).Count
            $holderLives = $false
            if ($member -and -not $batchHere) { $mi = Get-QueueLockInfo $member; $holderLives = $mi -and $mi.Pid -and $null -ne (Get-ProcessStartTicks $mi.Pid) }
            if ($member -and -not $batchHere -and -not $holderLives) {
                Write-Host "queue: the batch $member is gone; queueing as an ordinary run"
                $member = ''
                $extra = ''
                [System.IO.File]::WriteAllText($req, (& $request))
                (Get-Item -LiteralPath $req).LastWriteTimeUtc = [datetime]::FromFileTimeUtc($reqAt)
            }
            $holders = @($snap.Live | Where-Object { $_.Kind -in $script:QueueHoldKinds -and $_.Name -ne $member })
            $ahead = @($snap.Live | Where-Object { $_.Kind -in $script:QueueWaitKinds -and (-not $member -or $_.Batch -eq $member) -and (Compare-QueueOrder $_ $me) -lt 0 }).Count
            $now = (@($holders | ForEach-Object Name | Sort-Object) -join ',') + "|$ahead"
            if ($now -ne $sig) { $sig = $now; $still.Restart() }
            $next = if ($member -and -not $batchHere) { $null } else { Select-NextTurn $snap.Live $snap.LastKind $snap.GameRunning $member }
            if ($next -and $next.Name -eq $reqName) {
                $info = if ($Kind -eq 'run') { Get-SinceBuildInfo $LockDir } else { $null }
                if ($info -and $info.QuiesceFrom) {
                    $ago = [int][math]::Floor(([datetime]::UtcNow - $info.QuiesceFrom).TotalSeconds)
                    if ($ago -lt $QuiesceSec) {
                        $rest = $QuiesceSec - $ago
                        Write-Host "queue: quiesce, $rest s more (the last build ended $ago s ago$(if ($info.Note) { ", $($info.Note)" }); $QuiesceSec s after a build before a run)"
                        Start-Sleep -Seconds $rest
                        $quiesced += $rest
                        continue
                    }
                }
                $content = "pid=$OwnerPid start=$myStart kind=$Kind task=$Task req=$reqName reqat=$reqAt$extra at=$([datetime]::UtcNow.ToString('o')) note=$note"
                $holdPath = Join-Path $LockDir $holdName
                if (New-QueueLockFile $holdPath $content) {
                    if (Confirm-QueueHold $LockDir $holdName $reqName $reqAt $SettleMs $member) {
                        Add-QueueTurnLog $LockDir $Kind $Task $OwnerPid $total.Elapsed.TotalSeconds
                        if ($Kind -eq 'batch') { [System.IO.File]::WriteAllText($holdPath, "$content taken=1") }
                        Remove-Item -LiteralPath $req -Force -ErrorAction SilentlyContinue
                        $atTake = if ($Kind -eq 'run') { Get-SinceBuildInfo $LockDir } else { $null }
                        if ($quiesced) { Write-Host "queue: quiesce held $quiesced s before this run" }
                        return [pscustomobject]@{
                            LockDir = $LockDir; Kind = $Kind; Task = $Task; Pid = $OwnerPid; Hold = $holdPath; Waited = $total.Elapsed.TotalSeconds
                            Member = $member; QuiescedSec = $quiesced; SinceBuildSec = $(if ($atTake) { $atTake.Seconds }); SinceBuildNote = $(if ($atTake) { $atTake.Note } else { '' })
                            Started = [datetime]::UtcNow; Companion = $companion
                            StallSec = $StallSec; PollMs = $PollMs; SettleMs = $SettleMs; QuiesceSec = $QuiesceSec; Note = $Note
                        }
                    }
                } elseif (-not $warnedExpired -and ($snap.Expired | Where-Object { $_.Name -eq $holdName })) {
                    Write-Host "queue: $holdName has no pid and is over 2 h old; it blocks this run's turn until a person removes it (if no run is measuring)"
                    $warnedExpired = $true
                }
            }
            if (-not $said) {
                $who = if ($holders.Count) { ($holders | ForEach-Object { Format-QueueLock $_ }) -join '; ' } else { 'nothing' }
                Write-Host "queue: waiting for the turn ($reqName; holding: $who; $ahead request(s) ahead)"
                $said = $true
            }
            if ($still.Elapsed.TotalSeconds -ge $StallSec) {
                $who = if ($holders.Count) { ($holders | ForEach-Object { Format-QueueLock $_ }) -join '; ' } else { 'nothing' }
                $old = if ($snap.Expired) { "; expired locks left for a person: $(($snap.Expired | ForEach-Object { Format-QueueLock $_ }) -join '; ')" } else { '' }
                throw "the queue did not move for $StallSec s (holding: $who; $ahead request(s) ahead of $reqName$old; lock folder $LockDir)"
            }
            Start-Sleep -Milliseconds $PollMs
        }
    } catch {
        Remove-Item -LiteralPath $req -Force -ErrorAction SilentlyContinue
        if ($companion) { Remove-Item -LiteralPath $companion -Force -ErrorAction SilentlyContinue }
        throw
    }
}

function Get-BatchMembership([string]$LockDir) {
    $h = $env:HARNESS_BATCH
    if (-not $h) { return '' }
    try {
        $dir = Split-Path -Parent $h
        if (-not (Test-Path -LiteralPath $dir)) { return '' }
        if ((Resolve-Path -LiteralPath $dir).ProviderPath.TrimEnd('\') -ine (Resolve-Path -LiteralPath $LockDir).ProviderPath.TrimEnd('\')) { return '' }
        $name = Split-Path -Leaf $h
        foreach ($candidate in @($name, ($name -replace '^BATCH-', 'BATCH-WANTED-'))) {
            $p = Join-Path $dir $candidate
            if (-not (Test-Path -LiteralPath $p)) { continue }
            $i = Get-QueueLockInfo $candidate ([System.IO.File]::ReadAllText($p))
            if (-not $i -or $i.Kind -notin 'batch-hold', 'batch-wait') { continue }
            $i.Written = (Get-Item -LiteralPath $p).LastWriteTimeUtc
            if ((Get-QueueLockState $i) -eq 'live') { return $name }
        }
        return ''
    } catch { return '' }
}

function Enter-BatchTurn {
    param([Parameter(Mandatory)][string]$LockDir, [Parameter(Mandatory)][string]$Task, [string]$Note = '',
        [int]$StallSec = $script:QueueStallSec, [int]$PollMs = 15000, [int]$SettleMs = 5000, [int]$OwnerPid = $PID)
    $turn = Enter-MachineTurn -LockDir $LockDir -Kind batch -Task $Task -Note $Note -StallSec $StallSec -PollMs $PollMs -SettleMs $SettleMs -OwnerPid $OwnerPid
    Write-Host ("queue: batch {0} taken after {1:N0} s; builds wait until it ends (at most {2} s)" -f [System.IO.Path]::GetFileName($turn.Hold), $turn.Waited, $script:QueueBatchSec)
    return $turn
}

function Exit-BatchTurn($Turn) {
    if (-not $Turn) { return }
    if ($Turn.Companion) { Remove-Item -LiteralPath $Turn.Companion -Force -ErrorAction SilentlyContinue }
    Exit-MachineTurn $Turn
}

function Test-BatchRoom($Turn, [int]$NeedSec) {
    (([datetime]::UtcNow - $Turn.Started).TotalSeconds + $NeedSec) -le $script:QueueBatchSec
}

function Step-BatchCeiling($Turn, [int]$RunSec, [scriptblock]$BeforeEnter = $null) {
    if (Test-BatchRoom $Turn $RunSec) { return $Turn }
    if (-not $Turn.PSObject.Properties['Closing'] -or -not $Turn.Closing) {
        $c = [System.IO.File]::ReadAllText($Turn.Hold)
        if ($c -notmatch '(?:^|\s)closing=1') { [System.IO.File]::WriteAllText($Turn.Hold, "$c closing=1") }
        $Turn | Add-Member -NotePropertyName Closing -NotePropertyValue $true -Force
        Write-Host ("queue: batch {0} near its 2 h ceiling (a run of {1} s would not fit): closing; no member starts" -f [System.IO.Path]::GetFileName($Turn.Hold), $RunSec)
    }
    $snap = Get-QueueSnapshot $Turn.LockDir
    $name = [System.IO.Path]::GetFileName($Turn.Hold)
    if (@($snap.Live | Where-Object { $_.Kind -eq 'run-hold' -and $_.Batch -eq $name }).Count) { return $Turn }
    Write-Host "queue: batch $name ends at its ceiling and queues again"
    $lockDir = $Turn.LockDir; $task = $Turn.Task; $note = $Turn.Note
    $stall = $Turn.StallSec; $poll = $Turn.PollMs; $settle = $Turn.SettleMs
    Exit-BatchTurn $Turn
    if ($BeforeEnter) { & $BeforeEnter }
    return (Enter-BatchTurn -LockDir $lockDir -Task $task -Note $note -StallSec $stall -PollMs $poll -SettleMs $settle)
}

function Enter-WarmTurn {
    param(
        [Parameter(Mandatory)][string]$LockDir,
        [string]$Task = 'warm',
        [int]$StallSec = $script:QueueStallSec,
        [int]$PollMs = 15000,
        [int]$SettleMs = 5000,
        [int]$OwnerPid = $PID
    )
    if (-not (Test-Path -LiteralPath $LockDir)) { New-Item -ItemType Directory -Force -Path $LockDir | Out-Null }
    $myStart = Get-ProcessStartTicks $OwnerPid
    if (-not $myStart) { $myStart = 0 }
    $holdName = "BUILDING-warm-$OwnerPid.lock"
    $hold = Join-Path $LockDir $holdName
    $total = [System.Diagnostics.Stopwatch]::StartNew()
    $still = [System.Diagnostics.Stopwatch]::StartNew()
    $sig = $null; $said = $false
    while ($true) {
        $snap = Get-QueueSnapshot $LockDir
        $busy = @($snap.Live)
        $now = (@($busy | ForEach-Object Name | Sort-Object) -join ',') + "|$($snap.GameRunning)"
        if ($now -ne $sig) { $sig = $now; $still.Restart() }
        if (-not $busy.Count -and -not $snap.GameRunning) {
            if (New-QueueLockFile $hold "pid=$OwnerPid start=$myStart kind=warm task=$Task at=$([datetime]::UtcNow.ToString('o'))") {
                Start-Sleep -Milliseconds $SettleMs
                $after = Get-QueueSnapshot $LockDir
                if (-not @($after.Live | Where-Object { $_.Name -ne $holdName }).Count -and -not $after.GameRunning) {
                    Add-QueueTurnLog $LockDir 'warm' $Task $OwnerPid $total.Elapsed.TotalSeconds
                    return [pscustomobject]@{ LockDir = $LockDir; Kind = 'warm'; Task = $Task; Pid = $OwnerPid; Hold = $hold; Waited = $total.Elapsed.TotalSeconds; Started = [datetime]::UtcNow }
                }
                Remove-Item -LiteralPath $hold -Force -ErrorAction SilentlyContinue
                Start-Sleep -Milliseconds (Get-Random -Minimum 0 -Maximum ([math]::Max(1, 2 * $SettleMs)))
                continue
            }
        }
        if (-not $said) { Write-Host 'queue: a warm job starts only when nothing waits or holds; waiting'; $said = $true }
        if ($still.Elapsed.TotalSeconds -ge $StallSec) {
            throw "the queue did not move for $StallSec s and the warm job could not start ($(($busy | ForEach-Object { Format-QueueLock $_ }) -join '; '))"
        }
        Start-Sleep -Milliseconds $PollMs
    }
}

function Get-InheritedTurn([string]$LockDir) {
    $h = $env:HARNESS_MACHINE_TURN
    if (-not $h -or -not (Test-Path -LiteralPath $h)) { return $null }
    try {
        if ((Resolve-Path -LiteralPath (Split-Path -Parent $h)).ProviderPath.TrimEnd('\') -ine (Resolve-Path -LiteralPath $LockDir).ProviderPath.TrimEnd('\')) { return $null }
        $i = Get-QueueLockInfo (Split-Path -Leaf $h) ([System.IO.File]::ReadAllText($h))
        if (-not $i -or $i.Kind -ne 'build-hold') { return $null }
        $i.Written = (Get-Item -LiteralPath $h).LastWriteTimeUtc
        if ((Get-QueueLockState $i) -ne 'live') { return $null }
        return (Resolve-Path -LiteralPath $h).ProviderPath
    } catch { return $null }
}

function Exit-MachineTurn($Turn) {
    if (-not $Turn -or -not $Turn.Hold) { return }
    if (-not (Test-Path -LiteralPath $Turn.Hold)) { return }
    if ($Turn.Kind -eq 'run') {
        $content = ''
        try { $content = [System.IO.File]::ReadAllText($Turn.Hold) } catch { }
        if ($content -notmatch "(?:^|\s)pid=$($Turn.Pid)(?:\s|$)") { return }
    }
    Remove-Item -LiteralPath $Turn.Hold -Force -ErrorAction SilentlyContinue
    $held = if ($Turn.PSObject.Properties['Started'] -and $Turn.Started) { ([datetime]::UtcNow - $Turn.Started).TotalSeconds } else { 0 }
    Add-QueueTurnLog $Turn.LockDir "$($Turn.Kind)-end" $Turn.Task $Turn.Pid $held
}

function Show-MachineQueue([string]$LockDir, [int]$Turns = 8, [object[]]$Processes = $null) {
    $snap = Get-QueueSnapshot $LockDir -Processes $Processes
    $now = [datetime]::UtcNow
    "queue in $LockDir (last turn: $(if ($snap.LastKind) { $snap.LastKind } else { 'none logged' }))"
    $holders = @($snap.Live | Where-Object { $_.Kind -in $script:QueueHoldKinds })
    if ($holders.Count) { foreach ($h in $holders) { "  holding: $(Format-QueueLock $h $now)" } } else { '  holding: nothing' }
    $next = Select-NextTurn @($snap.Live | Where-Object { $_.Kind -notin $script:QueueHoldKinds }) $snap.LastKind $snap.GameRunning
    $waits = Sort-QueueRequests @($snap.Live | Where-Object { $_.Kind -in $script:QueueWaitKinds })
    $n = 0
    foreach ($w in $waits) { $n++; "  waiting {0}: {1}{2}{3}" -f $n, (Format-QueueLock $w $now), $(if ($w.Batch) { " (a member of $($w.Batch))" } else { '' }), $(if ($next -and $next.Name -eq $w.Name) { '  <- next' } else { '' }) }
    if (-not $waits.Count) { '  waiting: nobody' }
    foreach ($b in @($snap.Live | Where-Object { $_.Kind -eq 'legacy-batch' })) { "  older batch lock (builds wait): $(Format-QueueLock $b $now)" }
    if ($snap.GameRunning) { "  game process running ($($snap.RunningGames -join ', '); builds wait)" }
    foreach ($w in $snap.Warnings) { "  warning: $w" }
    foreach ($d in $snap.Dead) { "  removed (its process is gone): $(Format-QueueLock $d $now)" }
    foreach ($x in $snap.Expired) { "  ignored, left for a person (no pid, over 2 h old): $(Format-QueueLock $x $now)" }
    $log = Join-Path $LockDir $script:QueueTurnLog
    if (Test-Path -LiteralPath $log) {
        '  last turns (UTC, kind, task, pid, seconds waited):'
        @(Read-QueueTurnLog $LockDir) | Select-Object -Last $Turns | ForEach-Object { "    $_" }
    }
}
