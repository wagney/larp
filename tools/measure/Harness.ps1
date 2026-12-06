<#
  Harness.ps1 - machine paths, interference detection, process helpers, and run-validity checks
  (Porto task M26; adapted from moesuito-dev/victory-native tools/measure/Harness.ps1 at commit
  de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native contributors).

  Dot-sourced by auto-run.ps1, machine-turn.ps1, ab-run.ps1, smoke-pr.ps1, and the tests
  (the fork asset policy allows .ps1, not .psm1 or .psd1).

  Machine-specific paths live in an untracked, git-ignored harness.psd1 in tools/measure/ or any
  parent directory (one file at a workspace root serves every worktree under it), or where
  $env:HARNESS_CONFIG points. Every key is optional, and script parameters win over it. Example:

    @{
        LogsDir       = 'X:\larp-bench\logs'                    # default: the launcher's LOGS_DIR line
        CacheDir      = 'X:\larp-bench\cache'                   # REQUIRED for control.cmd (LARP_CACHE_DIR; never under %LOCALAPPDATA%)
        DataDir       = 'X:\larp-bench\data\7952987A'           # REQUIRED for control.cmd (parent sets LARP_DATA_DIR)
        RestoreSave   = 'X:\larp-bench\saves\street'            # reference street save backup
        # LockDir     = 'X:\porto-bench\bin'                    # shared lock folder (same as victory-native)
        # SavesKeep   = 'X:\larp-bench\saves\before-harness'    # default: beside RestoreSave
        # ScenesDir   = 'X:\larp-bench\saves\scenes'            # one save folder per ADR 0040 scene
        # For control.cmd (auto-run.ps1 with no -Bat):
        Binary        = 'X:\larp-bench\bin\larp.exe'            # built from fork main; keep the name larp.exe
        Game          = 'X:\games\title\game_scarlett_master.exe'  # user's own copy of the title
        # WorkDir     = 'X:\larp-bench\runtime'                 # working folder with larp runtime/shaders; default: repo root
        # ShaderReplaceDir = 'X:\larp-bench\bin\shader-replace' # compiled .dxil/.views/.interface folder
        # FsrPath     = 'X:\larp-bench\bin\fsr'                 # required for LARP_UPSCALER=fsr (folder with amd_fidelityfx_loader_dx12.dll)
        # DlssPath    = 'X:\larp-bench\bin\dlss'                # optional (LARP_DLSS_PATH)
        # DefaultCondition = 'clean'                            # ONLY machine A sets stream-*; everyone else uses clean
    }
#>

# Parent directory as text without requiring the drive to exist (for unit tests with synthetic paths).
function Get-ParentDir([string]$path) { [System.IO.Path]::GetDirectoryName($path.TrimEnd('\', '/')) }

# Parse an -ArmOptions string ("arm=opt;arm=opt") into argument arrays safe to splat into auto-run.ps1.
function ConvertFrom-ArmOptions([string]$ArmOptions, [string[]]$ArmNames, [int]$SettleSec, [switch]$Windowed) {
    if ($Windowed) { throw '-ArmOptions cannot be used with -Windowed' }
    $byArm = @{}
    if (-not $ArmOptions.Trim()) { return $byArm }

    foreach ($entry in ($ArmOptions -split ';')) {
        $name, $option = $entry.Trim() -split '=', 2
        $name = $name.Trim()
        if (-not $name -or $null -eq $option) { throw "-ArmOptions entry '$entry' must be arm=option" }
        if ($name -notin $ArmNames) { throw "-ArmOptions names an arm that -Arms does not have: $name" }
        if ($byArm.ContainsKey($name)) { throw "-ArmOptions repeats arm $name" }

        switch -Regex ($option.Trim()) {
            '^$' { $byArm[$name] = @() }
            '^-Windowed$' { $byArm[$name] = @('-Windowed') }
            '^-WindowedKeepWait$' { $byArm[$name] = @('-WindowedKeepWait') }
            '^-SwitchAfterSceneSec\s+(-?[0-9]+)$' {
                $seconds = 0
                if (-not [int]::TryParse($Matches[1], [ref]$seconds) -or $seconds -lt 0) {
                    throw "-ArmOptions for $name requires a non-negative integer for -SwitchAfterSceneSec"
                }
                if ($seconds -gt $SettleSec) {
                    throw "-ArmOptions for $name has -SwitchAfterSceneSec $seconds above -SettleSec $SettleSec"
                }
                $byArm[$name] = @('-SwitchAfterSceneSec', [string]$seconds)
            }
            default {
                throw "-ArmOptions for $name must be empty or contain exactly one of -Windowed, -WindowedKeepWait or -SwitchAfterSceneSec <n>: '$option'"
            }
        }
    }
    return $byArm
}

$script:Keys = @('LogsDir', 'LockDir', 'CacheDir', 'DataDir', 'RestoreSave', 'SavesKeep', 'ScenesDir', 'Binary', 'Game', 'WorkDir', 'ShaderReplaceDir', 'FsrPath', 'DlssPath')

<#
  Locate the machine's harness.psd1: -Config, else $env:HARNESS_CONFIG, else the first harness.psd1
  in -ScriptRoot or any parent directory. Returns '' when none exists.
#>
function Find-HarnessConfig([string]$Config = '', [string]$ScriptRoot = $PSScriptRoot) {
    if ($Config) {
        if (-not (Test-Path -LiteralPath $Config)) { throw "harness config not found: $Config" }
        return (Resolve-Path -LiteralPath $Config).Path
    }
    if ($env:HARNESS_CONFIG) {
        if (-not (Test-Path -LiteralPath $env:HARNESS_CONFIG)) { throw "harness config not found: $env:HARNESS_CONFIG (HARNESS_CONFIG)" }
        return $env:HARNESS_CONFIG
    }
    $d = $ScriptRoot
    while ($d) {
        $p = Join-Path $d 'harness.psd1'
        if (Test-Path -LiteralPath $p) { return $p }
        $up = Split-Path -Parent $d
        if (-not $up -or $up -eq $d) { break }
        $d = $up
    }
    return ''
}

<#
  Resolve the harness folders and files in precedence order: explicit parameter, machine's
  harness.psd1, launcher LOGS_DIR, and newest log's title storage line. No machine-specific path
  is hard-coded in the repository.
#>
function Get-HarnessConfig {
    param(
        [string]$Config = '', [string]$Bat = '', [string]$LogsDir = '', [string]$LockDir = '',
        [string]$CacheDir = '', [string]$DataDir = '', [string]$RestoreSave = '', [string]$SavesKeep = '', [string]$ScenesDir = '',
        [string]$Binary = '', [string]$Game = '', [string]$WorkDir = '', [string]$ShaderReplaceDir = '',
        [string]$FsrPath = '', [string]$DlssPath = '',
        [string]$ScriptRoot = $PSScriptRoot
    )
    $path = Find-HarnessConfig $Config $ScriptRoot
    $file = @{}
    if ($path) { $file = Import-PowerShellDataFile -LiteralPath $path }
    $c = [ordered]@{}
    $src = @{}
    foreach ($k in $script:Keys) {
        $given = (Get-Variable -Name $k -Scope Local).Value
        if ($given) { $c[$k] = $given; $src[$k] = 'parameter' }
        elseif ($file.ContainsKey($k) -and $file[$k]) { $c[$k] = [string]$file[$k]; $src[$k] = $path }
        else { $c[$k] = '' }
    }
    if (-not $c.LogsDir -and $Bat -and (Test-Path -LiteralPath $Bat)) {
        $m = Select-String -LiteralPath $Bat -Pattern '^\s*set\s+"LOGS_DIR=([^"]+)"' | Select-Object -Last 1
        if ($m) { $c.LogsDir = $m.Matches[0].Groups[1].Value.Trim(); $src.LogsDir = "the launcher's LOGS_DIR" }
    }
    if (-not $c.LogsDir) {
        throw "where are the logs? Pass -LogsDir, set LogsDir in harness.psd1 (see Harness.ps1 header), or set LOGS_DIR in the launcher"
    }
    if (-not $c.LockDir) { $c.LockDir = [System.IO.Path]::Combine((Get-ParentDir $c.LogsDir), 'bin'); $src.LockDir = 'beside the logs' }
    if (-not $c.DataDir) {
        $newest = Get-ChildItem -LiteralPath $c.LogsDir -Filter 'log*.txt' -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 20
        foreach ($l in $newest) {
            $m = Select-String -LiteralPath $l.FullName -Pattern '^title\s+[0-9A-Fa-f]+, storage (.+)[\\/]storage \(' -List | Select-Object -First 1
            if ($m) { $c.DataDir = $m.Matches[0].Groups[1].Value.Trim(); $src.DataDir = "the log $($l.Name)"; break }
        }
    }
    if (-not $c.SavesKeep -and $c.RestoreSave) { $c.SavesKeep = [System.IO.Path]::Combine((Get-ParentDir $c.RestoreSave), 'before-harness'); $src.SavesKeep = 'beside RestoreSave' }
    if (-not $c.WorkDir) { $c.WorkDir = Split-Path -Parent (Split-Path -Parent $ScriptRoot); $src.WorkDir = 'the repository root' }
    $c.Config = $path
    $c.Source = $src
    [pscustomobject]$c
}

# Executable a launcher starts: LARP_EXE first, falling back to VICTORY_EXE.
function Get-LauncherExe([string]$bat) {
    if (-not $bat -or -not (Test-Path -LiteralPath $bat)) { return '' }
    $m = Select-String -LiteralPath $bat -Pattern '^\s*set\s+"(?:LARP_EXE|VICTORY_EXE)=([^"]+)"' | Select-Object -Last 1
    if ($m) { return $m.Matches[0].Groups[1].Value.Trim() }
    return ''
}

<#
  Warn when an executable name has not appeared in this machine's ledger yet: GPU drivers key
  shader caches by executable name, so a renamed binary starts with a cold driver cache.
#>
function Test-ExeRenamed([string]$exeName, [string]$ledger) {
    if (-not $exeName -or -not $ledger -or -not (Test-Path -LiteralPath $ledger)) { return '' }
    $rows = @(Import-Csv -LiteralPath $ledger | Where-Object { $_.exe })
    if (-not $rows.Count) { return '' }
    if ($rows | Where-Object { $_.exe -ieq $exeName }) { return '' }
    $last = $rows[-1].exe
    return "the executable '$exeName' never ran here before (the last load ran '$last'): the driver's shader cache for that name is cold, and a load under a new name is not comparable. Keep the executable name the same in every arm."
}

<#
  Processes that interfere with a measurement run: active compilers/linkers/test binaries and
  Ghidra. An idle cargo.exe (such as `cargo xtask gates` yielding in the queue) is NOT a build
  (ADR 0039 section 2). -Processes injects synthetic process objects for unit tests.
#>
function Get-Interference {
    param([object[]]$Processes = $null)
    if ($null -eq $Processes) {
        $Processes = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | ForEach-Object {
                [pscustomobject]@{ Name = $_.Name; CommandLine = "$($_.CommandLine)"; Path = "$($_.ExecutablePath)" } })
    }
    $found = foreach ($p in $Processes) {
        $n = ([string]$p.Name) -replace '(?i)\.exe$', ''
        $path = "$($p.Path)"
        if ($n -in @('rustc', 'clippy-driver')) { "build: $n"; continue }
        if ($n -eq 'link' -and "$($p.CommandLine)" -match '(?i)\.rlib|rustc|[\\/]target[\\/]') { 'build: link'; continue }
        if ($n -eq 'cl') { 'build: cl'; continue }
        if ($path -match '(?i)[\\/]target[\\/](.+[\\/])?(deps|build)[\\/].+\.exe$' -or $n -match '^[A-Za-z0-9_]+-[0-9a-f]{16}$') { "build: test $n"; continue }
        if ($n -match '(?i)^(java|javaw)$' -and "$($p.CommandLine)" -match '(?i)ghidra') { "Ghidra: $n"; continue }
        if ($n -match '(?i)ghidra|analyzeheadless') { "Ghidra: $n"; continue }
    }
    @($found | Sort-Object -Unique)
}

<#
  Return running game processes matching larp or victory (excluding Cargo test binaries named
  <crate>-<16 hex>). Shared so a fork run and a victory-native run never overlap on one machine.
#>
function Get-RunningGameProcesses {
    param(
        [string[]]$Names = @('larp', 'victory'),
        [object[]]$Processes = $null
    )
    if ($null -eq $Processes) {
        $patterns = @($Names | ForEach-Object { if ($_ -like '*`*') { $_ } else { "$($_)*" } })
        $Processes = @(Get-Process -Name $patterns -ErrorAction SilentlyContinue)
    }
    $exact = @($Names | ForEach-Object { $_.TrimEnd('*').ToLowerInvariant() })
    @(foreach ($p in $Processes) {
        $n = ([string]$p.Name) -replace '(?i)\.exe$', ''
        if ($n -match '-[0-9a-f]{16}$') { continue }
        $nl = $n.ToLowerInvariant()
        if ($exact | Where-Object { $nl -eq $_ -or $nl.StartsWith("$_-") }) { $p }
    })
}

<#
  Stop only the game process launched by this run (started at or after -Since), never an
  unrelated instance that was already open. Test binaries (<crate>-<16 hex>) are ignored.
#>
function Stop-LaunchedGame {
    param(
        [datetime]$Since,
        [string[]]$Names = @('larp'),
        [object[]]$Processes = $null
    )
    if ($null -eq $Processes) {
        $Processes = @(Get-RunningGameProcesses -Names $Names)
    }
    $from = $Since.AddSeconds(-1)
    foreach ($p in $Processes) {
        if ("$($p.Name)" -match '-[0-9a-f]{16}$') { continue }
        $started = $null
        try { $started = $p.StartTime } catch { continue }
        if ($started -and $started -ge $from) {
            try { Stop-Process -Id $p.Id -Force -ErrorAction Stop } catch { }
            $p.Id
        }
    }
}

<#
  Bounded compiler wait inside MEASURING.lock (ADR 0039 section 6): waits at most -TimeoutSec
  (default 15 min) for an unlocked build to finish, then returns any remaining builds so the
  caller releases MEASURING.lock and fails cleanly.
#>
function Wait-CompilerFree {
    param([int]$TimeoutSec = 900, [int]$PollSec = 10, [scriptblock]$List = { Get-Interference })
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $said = $false
    while ($true) {
        $builds = @(& $List | Where-Object { "$_" -like 'build:*' })
        if (-not $builds.Count) { return }
        if ($clock.Elapsed.TotalSeconds -ge $TimeoutSec) { return $builds }
        if (-not $said) { Write-Host "a build is running without a lock ($($builds -join ', ')); waiting at most $TimeoutSec s"; $said = $true }
        Start-Sleep -Seconds $PollSec
    }
}

<#
  Restore the reference save folder before a boot: backs up current saves into -Keep (one rolling
  copy), then mirrors -Source\saves into -DataDir\saves.
#>
function Restore-ReferenceSave([string]$Source, [string]$DataDir, [string]$Keep, [scriptblock]$Mirror = $null) {
    if (-not $Mirror) { $Mirror = { param($from, $to) & robocopy $from $to /MIR /NFL /NDL /NJH /NJS /NP | Out-Null; $LASTEXITCODE } }
    $src = Join-Path $Source 'saves'
    if (-not (Test-Path -LiteralPath $src)) { throw "the save backup was not found: $src" }
    if (-not $DataDir) { throw "where is the title's data folder? Pass -DataDir, or set DataDir in harness.psd1" }
    $dst = Join-Path $DataDir 'saves'
    if ($Keep) { [void](& $Mirror $dst (Join-Path $Keep 'saves')) }
    $code = [int](& $Mirror $src $dst)
    if ($code -ge 8) { throw "robocopy failed to restore the save ($code)" }
    "save restored from $Source"
}

<#
  Close the game gently via WM_SYSCOMMAND / SC_CLOSE (the title ignores WM_CLOSE and
  CloseMainWindow; larp-hle handles SC_CLOSE cleanly), falling back to force-kill after
  -TimeoutSec.
#>
function Stop-GameGently($Process, [int]$TimeoutSec = 20, [scriptblock]$Post = $null, [scriptblock]$Kill = $null) {
    if (-not $Post) {
        if (-not ('HarnessNative.Window' -as [type])) {
            Add-Type -Namespace HarnessNative -Name Window -MemberDefinition '[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);'
        }
        # WM_SYSCOMMAND 0x0112, SC_CLOSE 0xF060
        $Post = { param($h) [HarnessNative.Window]::PostMessage($h, 0x0112, [IntPtr]0xF060, [IntPtr]::Zero) }
    }
    if (-not $Kill) { $Kill = { param($p) Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } }
    if ($Process.HasExited) { return 'exited-before' }
    $Process.Refresh()
    $h = $Process.MainWindowHandle
    $posted = $false
    if ($h -and $h -ne [IntPtr]::Zero) { $posted = [bool](& $Post $h) }
    if ($posted -and $Process.WaitForExit($TimeoutSec * 1000)) { return 'sc-close' }
    & $Kill $Process
    if ($posted) { 'killed-after-sc-close' } else { 'killed-no-window' }
}

# Resolve LARP_DATA_DIR (root folder) from DataDir (which is usually <data_root>\<8-hex-title-id>).
function Resolve-LarpDataRoot([string]$DataDir) {
    if (-not $DataDir) { return '' }
    $trimmed = $DataDir.TrimEnd('\', '/')
    if ((Split-Path -Leaf $trimmed) -match '^[0-9A-Fa-f]{8}$') {
        $parent = Get-ParentDir $trimmed
        if ($parent) { return $parent }
    }
    $trimmed
}

# True when $Path is equal to or inside $LocalAppData (case-insensitive full-path prefix check).
# Used to prevent harness runs from falling back to larp's %LOCALAPPDATA%\larp\{cache,data} default on C:.
function Test-UnderLocalAppData([string]$Path, [string]$LocalAppData = $env:LOCALAPPDATA) {
    if (-not $Path -or -not $LocalAppData) { return $false }
    $normPath = [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    $normBase = [System.IO.Path]::GetFullPath($LocalAppData).TrimEnd('\', '/')
    if ($normPath.Equals($normBase, [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
    $normPath.StartsWith("$normBase\", [System.StringComparison]::OrdinalIgnoreCase)
}

# True when HH:MM:SS clock $t lies inside [$a, $b] (handling UTC midnight wrap when $a > $b).
function Test-UtcClockInWindow([string]$t, [string]$a, [string]$b) {
    if ($a -gt $b) { return ($t -ge $a -or $t -le $b) }
    return ($t -ge $a -and $t -le $b)
}

<#
  Warm-cache check over a log's measured UTC window [FromUtc, ToUtc] (M26 item 3):
    1. larp_gpu::host: "without a host pipeline (N being made)" (instantaneous gauge -> peak + non-zero lines)
    2. larp_gpu::pipeline::blobs: cumulative "made_without=N" delta across the window (diagnostics builds only;
       crates/larp-gpu/src/pipeline/blobs.rs:712-742)
    3. Porto E21 mid-game probe (LARP_E21_PROBE=1, PR #15 crates/porto-e21probe/src/lib.rs):
       presence detected across the full log because quiet 5 s windows emit no lines.
#>
function Measure-WarmWindow {
    param(
        [string[]]$LogLines,
        [string]$FromUtc,
        [string]$ToUtc
    )
    $miss = $null
    $beingMadePeak = 0
    $beingMadeLines = 0
    $blobsBefore = $null
    $blobsInWin = [System.Collections.Generic.List[int]]::new()
    $seenBlobInWin = $false
    $e21Active = $false
    $e21MakesEv = 0
    $e21OutsideEv = 0
    $e21TransEv = 0
    $e21Makes5s = 0
    $e21Outside5s = 0
    $e21Trans5s = 0

    foreach ($l in @($LogLines)) {
        if (-not $l) { continue }
        if ($l -match 'shaders:?\s+from the cache and translated so far hits=\d+ misses=(\d+)') {
            $miss = [int]$Matches[1]
        }
        if ($l -match 'T(\d\d:\d\d:\d\d)\.\d+Z.*(?:larp|victory)_gpu::host:.*without a host pipeline \((\d+) being made\)') {
            if ((Test-UtcClockInWindow $Matches[1] $FromUtc $ToUtc) -and [int]$Matches[2] -gt 0) {
                $beingMadePeak = [Math]::Max($beingMadePeak, [int]$Matches[2])
                $beingMadeLines++
            }
        }
        if ($l -match 'T(\d\d:\d\d:\d\d)\.\d+Z.*larp_gpu::pipeline::blobs:.*\bmade_without=(\d+)') {
            $val = [int]$Matches[2]
            if (Test-UtcClockInWindow $Matches[1] $FromUtc $ToUtc) {
                $blobsInWin.Add($val)
                $seenBlobInWin = $true
            } elseif (-not $seenBlobInWin) {
                $blobsBefore = $val
            }
        }
        if ($l -match 'e21 probe \(LARP_E21_PROBE=1\):|e21: the boot, until the title got its input:') {
            $e21Active = $true
        }
        if ($l -match 'T(\d\d:\d\d:\d\d)\.\d+Z.*e21: a pipeline made in play') {
            $e21Active = $true
            if (Test-UtcClockInWindow $Matches[1] $FromUtc $ToUtc) {
                $e21MakesEv++
                if ($l -match '\btranslations=(\d+)') { $e21TransEv += [int]$Matches[1] }
            }
        }
        if ($l -match 'T(\d\d:\d\d:\d\d)\.\d+Z.*e21: a translation outside a pipeline make') {
            $e21Active = $true
            if (Test-UtcClockInWindow $Matches[1] $FromUtc $ToUtc) {
                $e21OutsideEv++
                $e21TransEv++
            }
        }
        if ($l -match 'T(\d\d:\d\d:\d\d)\.\d+Z.*e21: the last 5 s: makes: drawing threads (\d+) in [^,]+, workers (\d+) in [^,]+, other (\d+) in [^;]+;.*?translations (\d+) in [^;]+\(cache \d+ found, \d+ missed, \d+ written\),\s*(\d+)(?:\s+in\s+[^;]+?)?\s+of them outside a make') {
            $e21Active = $true
            if (Test-UtcClockInWindow $Matches[1] $FromUtc $ToUtc) {
                $e21Makes5s += [int]$Matches[2] + [int]$Matches[3] + [int]$Matches[4]
                $e21Trans5s += [int]$Matches[5]
                $e21Outside5s += [int]$Matches[6]
            }
        }
    }

    $blobsDiagSeen = $blobsInWin.Count -gt 0
    $blobsMadeDelta = 0
    if ($blobsDiagSeen) {
        $base = if ($null -ne $blobsBefore) { [int]$blobsBefore } else { [int]$blobsInWin[0] }
        $blobsMadeDelta = [Math]::Max(0, ([int]$blobsInWin[$blobsInWin.Count - 1]) - $base)
    }

    $e21Makes = [Math]::Max($e21MakesEv, $e21Makes5s)
    $e21Outside = [Math]::Max($e21OutsideEv, $e21Outside5s)
    $e21Translations = [Math]::Max($e21TransEv, $e21Trans5s)
    $e21Count = if ($e21Active) { [Math]::Max($e21Makes + $e21Outside, $e21Translations) } else { $null }

    $pipelinesMade = [Math]::Max($beingMadePeak, [Math]::Max($blobsMadeDelta, $e21Makes))
    $isWarm = ($pipelinesMade -eq 0) -and (-not $e21Active -or ($e21Makes -eq 0 -and $e21Translations -eq 0))

    $counterParts = [System.Collections.Generic.List[string]]::new()
    $counterParts.Add("larp_gpu::host 'being made'")
    if ($blobsDiagSeen) { $counterParts.Add("blobs.rs 'made_without' delta") }
    if ($e21Active) { $counterParts.Add("E21 probe (LARP_E21_PROBE=1)") }

    [pscustomobject]@{
        IsWarm          = $isWarm
        WarmState       = if ($isWarm) { 'warm' } else { 'not-warm' }
        LedgerCache     = if ($isWarm) { 'warm' } else { 'cold' }
        BeingMadePeak   = $beingMadePeak
        BeingMadeLines  = $beingMadeLines
        BlobsDiagSeen   = $blobsDiagSeen
        BlobsMadeDelta  = $blobsMadeDelta
        E21Active       = $e21Active
        E21Makes        = $e21Makes
        E21Outside      = $e21Outside
        E21Translations = $e21Translations
        E21ProbeCount   = $e21Count
        E21ProbeVal     = if ($e21Active) { [string]$e21Count } else { 'absent' }
        PipelinesMade   = $pipelinesMade
        ShaderMisses    = $miss
        CountersDesc    = ($counterParts -join ' + ')
    }
}

# True when the current process token holds the local Administrators role (AGENTS.md rule 5).
# -Override injects a deterministic boolean in unit tests.
function Test-RunningAsAdmin([nullable[bool]]$Override = $null) {
    if ($null -ne $Override) { return [bool]$Override }
    try {
        $id = [Security.Principal.WindowsIdentity]::GetCurrent()
        $pr = New-Object Security.Principal.WindowsPrincipal($id)
        return $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch {
        return $false
    }
}

# Effective LARP_UPSCALER value for a control.cmd run (default 'fsr'), applying any LARP_UPSCALER=...
# override inside $Switches. Matches crates/larp-hle/src/settings.rs:219-226 and
# crates/larp-game/src/settings.rs:281 ('0'/'off', '1'/'dlss', '2'/'fsr', '3'/'dittosr').
function Resolve-EffectiveUpscaler([string]$Switches = '') {
    $val = 'fsr'
    foreach ($entry in @($Switches -split ';')) {
        if ($entry -match '^\s*(?i)LARP_UPSCALER=(.*)$') {
            $val = $Matches[1].Trim().ToLowerInvariant()
        }
    }
    switch ($val) {
        '0' { 'off' }
        '1' { 'dlss' }
        '2' { 'fsr' }
        '3' { 'dittosr' }
        default { $val }
    }
}

# Pre-flight check that the FSR FidelityFX loader DLL exists before launching control.cmd with
# LARP_UPSCALER=fsr (crates/larp-gpu/src/ffx.rs:372-376). Without it larp silently falls back to
# the title's own TAA2 upscaler (crates/larp-gpu/src/dlss.rs:128-137).
function Assert-ControlUpscalerReady([string]$Switches = '', [string]$FsrPath = '') {
    $upscaler = Resolve-EffectiveUpscaler $Switches
    if ($upscaler -ne 'fsr') { return $upscaler }

    $effectiveFsr = $FsrPath.Trim()
    foreach ($entry in @($Switches -split ';')) {
        if ($entry -match '^\s*(?i)LARP_FSR_PATH=(.*)$') {
            $effectiveFsr = $Matches[1].Trim()
        }
    }
    if (-not $effectiveFsr) {
        throw "control launcher pins LARP_UPSCALER=fsr, which requires LARP_FSR_PATH (the folder containing amd_fidelityfx_loader_dx12.dll, see crates/larp-gpu/src/ffx.rs:374): set FsrPath in harness.psd1, pass -FsrPath, or set LARP_FSR_PATH in the environment"
    }
    $dll = Join-Path $effectiveFsr 'amd_fidelityfx_loader_dx12.dll'
    if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
        throw "control launcher pins LARP_UPSCALER=fsr, but amd_fidelityfx_loader_dx12.dll was not found at '$dll' (without it larp silently falls back to the title's own TAA2 upscaler; see crates/larp-gpu/src/ffx.rs:374)"
    }
    return $upscaler
}

# Pinned settings.ini matching M26 Measurement Rules (Series X, 4K, FSR performance 0.5, 60 fps cap,
# FG off, Reflex off, hardware RT at Series X title default). control.cmd's LARP_* variables win over
# these keys, so a run's -FrameRate and -Reflex take effect through LARP_FRAME_RATE and LARP_REFLEX.
# Verified against crates/larp-game/src/settings.rs and crates/larp-hle/src/settings/file.rs.
function Get-PinnedSettingsIniText {
    @(
        '; Pinned by tools/measure/auto-run.ps1 for reproducible larp measurements (M26).'
        '; Omitted keys remain at default (the title''s own Series X values, including hardware RT on).'
        '[picture]'
        'language = en'
        'resolution = 3840x2160'
        'frame_rate = 60'
        'upscaler = fsr'
        'upscaler_mode = performance'
        'frame_generation = off'
        'reflex = off'
        ''
        '[untested]'
        'bvh_quality = default'
        'rt_directional_shadows = default'
        'rt_local_shadows = default'
        'rt_lod_light_shadows = default'
        'rt_dynamic_shadows = default'
    ) -join "`n"
}

# The first line of the pinned text: it identifies a settings.ini this harness
# wrote, so a leftover from a killed run is recognised instead of backed up as
# if it were the user's own file.
$script:PinnedSettingsHeader = '; Pinned by tools/measure/auto-run.ps1 for reproducible larp measurements (M26).'

function Enter-PinnedSettingsIni([string]$DataDir, [scriptblock]$IsPidAlive = $null) {
    if (-not $DataDir) { throw 'Enter-PinnedSettingsIni requires a non-empty DataDir' }
    if (-not (Test-Path -LiteralPath $DataDir)) { New-Item -ItemType Directory -Force -Path $DataDir | Out-Null }
    if (-not $IsPidAlive) {
        # Alive means "a harness that predates the backup", not "some process has
        # this PID". Windows reuses PIDs within seconds of a reboot, so after a
        # hard kill (device removed, power cut) the leftover `...-backup-7312-...`
        # may name a svchost or a browser, and a bare Get-Process check would
        # throw "another live harness" on every run from then on -- the user's
        # settings stuck in the backup for ever, the exact failure this restore
        # exists to prevent.
        $IsPidAlive = {
            param([int]$TargetPid, [datetime]$Before)
            $proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
            if (-not $proc) { return $false }
            # A harness is a PowerShell process; anything else with the PID is a
            # different process that took the number after ours died.
            if ($proc.ProcessName -notin @('pwsh', 'powershell')) { return $false }
            # And it has to have started before the backup it is said to own.
            try { return ($proc.StartTime.ToUniversalTime() -lt $Before) } catch { return $false }
        }
    }
    $path = Join-Path $DataDir 'settings.ini'

    # A backup left by a run killed before Exit (a crash, a Stop-Process, the
    # harness's own timeout). The rule, in three parts:
    #
    #  1. RESTORE ONLY WHEN settings.ini IS MISSING OR IS EXACTLY THE PINNED TEXT.
    #     A whole-file compare, not the header: the user may legitimately have a
    #     file that starts with our header (they kept one), and a user file is
    #     never ours to overwrite.
    #  2. RESTORE FROM THE NEWEST BACKUP THAT IS NOT THE PINNED TEXT. Newest,
    #     because each interrupted run adds one and the latest is the closest to
    #     what the user had; skipping pinned-text backups, because a later run
    #     backs up the pin an earlier one left.
    #  3. NEVER DELETE THE ONLY REAL COPY. Backups are removed only after a real
    #     (non-pinned) file sits at settings.ini, and a backup holding the pinned
    #     text is ours, so it may go; a backup with real content is kept unless a
    #     real file is already restored from it.
    #
    # A live owner PID still refuses first: the name carries the PID that made
    # it, so a live one means another harness is running.
    $pinnedText = (Get-PinnedSettingsIniText) + "`n"
    $read = {
        param($f)
        try { [System.IO.File]::ReadAllText($f) } catch { '' }
    }
    $isPinned = { param($f) ((& $read $f) -eq $pinnedText) }

    $stale = @(Get-ChildItem -LiteralPath $DataDir -Filter 'settings.ini.harness-backup-*' -File -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTimeUtc, Name -Descending)
    if ($stale.Count -gt 0) {
        foreach ($b in $stale) {
            if ($b.Name -match '^settings\.ini\.harness-backup-(\d+)-') {
                $ownerPid = [int]$Matches[1]
                if ($ownerPid -ne $PID -and (& $IsPidAlive $ownerPid $b.CreationTimeUtc)) {
                    throw "another live harness process (PID $ownerPid) holds settings.ini backup '$($b.FullName)': refusing to overwrite settings.ini"
                }
            }
        }
        # Rule 1: only when missing, or exactly the pinned text.
        $currentIsOurs = (-not (Test-Path -LiteralPath $path -PathType Leaf)) -or (& $isPinned $path)
        if ($currentIsOurs) {
            # Rule 2: the newest backup that is NOT the pinned text.
            $candidate = $stale | Where-Object { -not (& $isPinned $_.FullName) } | Select-Object -First 1
            if ($candidate) {
                Copy-Item -LiteralPath $candidate.FullName -Destination $path -Force
                # Rule 3: backups are ours to remove only once a real file is in
                # place; a backup holding real content is kept if the restore did
                # not use it (it is the only copy of something).
                foreach ($b in $stale) {
                    if ((& $isPinned $b.FullName) -or $b.FullName -eq $candidate.FullName) {
                        Remove-Item -LiteralPath $b.FullName -Force -ErrorAction SilentlyContinue
                    }
                }
                Write-Host ("settings.ini recovered from an interrupted run's backup ({0})" -f $candidate.Name)
            } else {
                Write-Host "settings.ini: stale backups exist but all hold the pinned text; nothing real to restore"
            }
        } else {
            Write-Host "settings.ini: left as it is (a file we did not pin); stale backups kept"
        }
    }

    # A leftover pinned settings.ini with no user file behind it: deleted, not
    # backed up, so the harness does not preserve its own pin as the user's.
    #
    # This path assumes the queue: two harnesses never run at once
    # (`machine-turn.ps1`), so a pinned file with no backup beside it is a dead
    # run's. If that ever stops holding, a live run could lose its pin to this
    # delete -- defence in depth would be to name the owner inside the pinned
    # text, which cannot be done here without breaking the whole-file compares
    # that the restore rule depends on.
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        $first = ''
        $sr = [System.IO.StreamReader]::new($path)
        try { $first = ($sr.ReadLine() ?? '').Trim() } finally { $sr.Dispose() }
        if ($first -eq $script:PinnedSettingsHeader) {
            Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
            Write-Host "settings.ini: removed a leftover pinned file from an interrupted run (no user file behind it)"
        }
    }

    $existed = Test-Path -LiteralPath $path -PathType Leaf
    $backupPath = ''
    if ($existed) {
        $backupPath = Join-Path $DataDir ("settings.ini.harness-backup-{0}-{1}" -f $PID, [guid]::NewGuid().ToString('n').Substring(0, 8))
        Copy-Item -LiteralPath $path -Destination $backupPath -Force
    }
    [System.IO.File]::WriteAllText($path, (Get-PinnedSettingsIniText) + "`n", (New-Object System.Text.UTF8Encoding($false)))
    [pscustomobject]@{ Path = $path; BackupPath = $backupPath; Existed = $existed }
}

function Exit-PinnedSettingsIni($State) {
    if (-not $State -or -not $State.Path) { return }
    try {
        if ($State.Existed -and $State.BackupPath -and (Test-Path -LiteralPath $State.BackupPath -PathType Leaf)) {
            Copy-Item -LiteralPath $State.BackupPath -Destination $State.Path -Force
            Remove-Item -LiteralPath $State.BackupPath -Force -ErrorAction SilentlyContinue
        } elseif (-not $State.Existed) {
            Remove-Item -LiteralPath $State.Path -Force -ErrorAction SilentlyContinue
        }
    } catch {
        Write-Host "WARNING: failed to restore settings.ini at $($State.Path): $_"
    }
}

# Parse auto-run.ps1's "RESULT log=... scene=... from=... to=... exited-early=... sheet=... mem=..." line,
# preserving spaces inside file paths (e.g. "X:\My Bench\logs\log01.txt").
function ConvertFrom-ResultLine([string[]]$OutputLines) {
    $line = $OutputLines | Where-Object { $_ -match '^RESULT ' } | Select-Object -Last 1
    if (-not $line) { return $null }
    $keys = 'log|scene|from|to|warm|pipelines-made|e21-probe|exited-early|black-frames|first-after-lit|sheet|mem'
    $pat = "(?:^|\s)($keys)=(.*?)(?=\s+(?:$keys)=|$)"
    $map = @{}
    foreach ($m in [regex]::Matches($line, $pat)) {
        $map[$m.Groups[1].Value] = $m.Groups[2].Value.Trim()
    }
    [pscustomobject]@{
        Log           = $map['log']
        SceneAt       = $map['scene']
        From          = $map['from']
        To            = $map['to']
        Warm          = $map['warm']
        PipelinesMade = $map['pipelines-made']
        E21Probe      = $map['e21-probe']
        ExitedEarly   = $map['exited-early']
        BlackFrames   = $map['black-frames']
        FirstAfterLit = $map['first-after-lit']
        Sheet         = $map['sheet']
        Mem           = $map['mem']
        Raw           = $line
    }
}

# Validate whether an auto-run.ps1 invocation produced a usable measurement run (never accepting
# non-zero exit codes or exited-early=yes runs into an A/B arm or a passing smoke verdict).
function Test-RunResultAccepted([int]$ExitCode, $Result) {
    if ($Result -and $Result.ExitedEarly -eq 'yes') {
        return [pscustomobject]@{ Accepted = $false; Reason = 'exited-early' }
    }
    if ($ExitCode -ne 0 -or -not $Result -or -not $Result.Log) {
        return [pscustomobject]@{ Accepted = $false; Reason = "failed (exit=$ExitCode)" }
    }
    return [pscustomobject]@{ Accepted = $true; Reason = 'ok' }
}
