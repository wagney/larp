<#
  test-harness.ps1 - offline unit and integration tests for the larp measurement harness
  (Porto tasks M4, M9, M15, and M26; adapted from moesuito-dev/victory-native
  tools/measure/test-harness.ps1 at commit de82dc152f928e74360a0283e1c709933b9efcba,
  GPL-3.0-or-later, Porto and victory-native contributors).

  Runs entirely in temporary folders under $env:TEMP with synthetic paths only (no machine paths,
  no game launch, no real queue lock taken).

  Usage: pwsh -NoProfile -File tools/measure/test-harness.ps1
#>
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Harness.ps1')
. (Join-Path $PSScriptRoot 'SceneSteps.ps1')
. (Join-Path $PSScriptRoot 'LoadLedger.ps1')
. (Join-Path $PSScriptRoot 'WarmSettings.ps1')
. (Join-Path $PSScriptRoot 'WindowSwitch.ps1')
. (Join-Path $PSScriptRoot 'FocusGuard.ps1')
. (Join-Path $PSScriptRoot 'PresentMon.ps1')


# Reads a file or returns '' -- a test whose precondition failed should report a
# FAIL, not throw and stop the suite half way through (which hides later tests).
function Read-OrEmpty([string]$Path) {
    if ($Path -and (Test-Path -LiteralPath $Path -PathType Leaf)) { return (Get-Content -Raw -LiteralPath $Path) }
    return ''
}

$script:failed = 0; $script:passed = 0
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:passed++; Write-Host "ok   $name" } else { $script:failed++; Write-Host "FAIL $name $detail" }
}

$savedEnv = $env:HARNESS_CONFIG
$env:HARNESS_CONFIG = $null
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("m26-harness-test-" + [guid]::NewGuid().ToString('n'))
$scripts = Join-Path $tmp 'ws\repo\tools\measure'
New-Item -ItemType Directory -Path (Join-Path $tmp 'logs'), $scripts -Force | Out-Null

try {
    # --- 1. Interference detection & bounded compiler wait ----------------------------------------------------
    $procs = @(
        [pscustomobject]@{ Name = 'cargo.exe'; CommandLine = 'cargo build --release' },
        [pscustomobject]@{ Name = 'rustc.exe'; CommandLine = 'rustc --crate-name larp_gpu' },
        [pscustomobject]@{ Name = 'link.exe'; CommandLine = 'link.exe /OUT:X:\w\target\release\deps\larp.exe a.rlib' },
        [pscustomobject]@{ Name = 'link.exe'; CommandLine = 'link.exe /OUT:other.exe other.obj' },
        [pscustomobject]@{ Name = 'cl.exe'; CommandLine = 'cl.exe /c x.cpp' },
        [pscustomobject]@{ Name = 'larp_gpu-0123456789abcdef.exe'; CommandLine = ''; Path = 'X:\w\target\debug\deps\larp_gpu-0123456789abcdef.exe' },
        [pscustomobject]@{ Name = 'build-script-build.exe'; CommandLine = ''; Path = 'X:\w\target\x86_64-pc-windows-msvc\release\build\ring-0123456789abcdef\build-script-build.exe' },
        [pscustomobject]@{ Name = 'java.exe'; CommandLine = 'java -cp ghidra.jar ghidra.GhidraRun' },
        [pscustomobject]@{ Name = 'java.exe'; CommandLine = 'java -jar some-other.jar' },
        [pscustomobject]@{ Name = 'analyzeHeadless.bat'; CommandLine = '' },
        [pscustomobject]@{ Name = 'notepad.exe'; CommandLine = 'notepad' }
    )
    $found = Get-Interference -Processes $procs
    Check 'interference: detects builds and Ghidra' (($found -join ',') -eq 'build: cl,build: link,build: rustc,build: test build-script-build,build: test larp_gpu-0123456789abcdef,Ghidra: analyzeHeadless.bat,Ghidra: java') ($found -join ',')
    Check 'interference: ignores unrelated processes' (@(Get-Interference -Processes @([pscustomobject]@{ Name = 'notepad.exe'; CommandLine = '' })).Count -eq 0)

    $idle = @(
        [pscustomobject]@{ Name = 'cargo.exe'; CommandLine = 'cargo xtask gates'; Path = 'X:\toolchains\rust\bin\cargo.exe' },
        [pscustomobject]@{ Name = 'cargo-clippy.exe'; CommandLine = 'cargo-clippy clippy' },
        [pscustomobject]@{ Name = 'xtask.exe'; CommandLine = 'xtask gates'; Path = 'X:\w\target\debug\xtask.exe' },
        [pscustomobject]@{ Name = 'larp.exe'; CommandLine = 'larp run'; Path = 'X:\w\target\release\larp.exe' }
    )
    Check 'interference: idle cargo and larp are not builds' (@(Get-Interference -Processes $idle).Count -eq 0)

    $script:calls = 0
    $seq = { $script:calls++; if ($script:calls -le 2) { 'build: rustc', 'Ghidra: java' } else { 'Ghidra: java' } }
    $left = @(Wait-CompilerFree -TimeoutSec 60 -PollSec 0 -List $seq 6>$null)
    Check 'compiler wait: returns once build finishes (Ghidra does not hold)' ($left.Count -eq 0 -and $script:calls -eq 3)
    $left = @(Wait-CompilerFree -TimeoutSec 1 -PollSec 0 -List { 'build: rustc' } 6>$null)
    Check 'compiler wait: bounded timeout names lingering build' (($left -join ',') -eq 'build: rustc')

    # --- 2. auto-run.ps1 AST safety invariants ----------------------------------------------------------------
    $autoRunPath = Join-Path $PSScriptRoot 'auto-run.ps1'
    $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($autoRunPath, [ref]$null, [ref]$errs)
    Check 'auto-run.ps1: parses with zero errors' ($errs.Count -eq 0)
    $inFinally = {
        param($node)
        for ($p = $node.Parent; $p; $p = $p.Parent) {
            if ($p -is [System.Management.Automation.Language.TryStatementAst] -and $p.Finally -and $p.Finally.Extent.Text -match 'Exit-MachineTurn \$turn') { return $true }
        }
        return $false
    }
    $waits = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.CommandAst] -and $a.GetCommandName() -eq 'Wait-CompilerFree' }, $true))
    Check 'auto-run.ps1: bounded compiler wait inside try/finally' ($waits.Count -ge 1 -and @($waits | Where-Object { -not (& $inFinally $_) }).Count -eq 0)
    $takes = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.CommandAst] -and $a.GetCommandName() -eq 'Enter-MachineTurn' }, $true))
    Check 'auto-run.ps1: Enter-MachineTurn inside try/finally releasing turn' ($takes.Count -ge 1 -and @($takes | Where-Object { -not (& $inFinally $_) }).Count -eq 0)
    $onCargo = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.CommandAst] -and $a.GetCommandName() -eq 'Get-Process' -and $a.Extent.Text -match '(?i)\bcargo\b' }, $true))
    Check 'auto-run.ps1: never waits on cargo.exe' ($onCargo.Count -eq 0)
    $killAll = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.PipelineAst] -and $a.Extent.Text -match "(?i)Get-Process\s+-Name\s+'(larp|victory)\*?'.*\|\s*Stop-Process" }, $true))
    Check 'auto-run.ps1: never kills all larp or victory processes' ($killAll.Count -eq 0)

    $arText = Get-Content -Raw -LiteralPath $autoRunPath
    Check 'auto-run.ps1: has [CmdletBinding()] to reject unknown flags' ($arText -match '\[CmdletBinding\(\)\]')
    Check 'auto-run.ps1: defaults -LoadKey to Shift' ($arText -match "\[string\]\`$LoadKey = 'Shift'")
    Check 'auto-run.ps1: prints E21 warm-check blind spot disclaimer' ($arText -match 'E21 blind spot' -and $arText -match 'being made')
    Check 'auto-run.ps1: restores LARP_CACHE_DIR and LARP_DATA_DIR in finally' ($arText -match '\$cacheDirBefore = \$env:LARP_CACHE_DIR' -and $arText -match 'if \(\$setLarpCacheDir\) \{ \$env:LARP_CACHE_DIR = \$cacheDirBefore \}' -and $arText -match '\$dataDirBefore = \$env:LARP_DATA_DIR' -and $arText -match 'if \(\$setLarpDataDir\) \{ \$env:LARP_DATA_DIR = \$dataDirBefore \}')
    Check 'auto-run.ps1: pins settings.ini inside try and restores in finally' ($arText -match 'Enter-PinnedSettingsIni' -and $arText -match 'Exit-PinnedSettingsIni \$pinnedSettings')
    Check 'auto-run.ps1: emits exited-early in RESULT and throws when exited early' ($arText -match 'exited-early=\{6\}' -and $arText -match 'if \(\$exitedEarly\)\s*\{\s*throw ')
    Check 'auto-run.ps1: aligns LoadLedger cache state (warm/cold/unknown, never not-warm)' ($arText -match '-Cache \$\(if \(\$ledgerCache\) \{ \$ledgerCache \} else \{ ''unknown'' \}\)')
    $sceneVars = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.VariableExpressionAst] -and $a.VariablePath.UserPath -ieq 'scene' }, $true))
    Check 'auto-run.ps1: reads $Scene once into $sceneName and never assigns [string]$scene' ($sceneVars.Count -eq 2 -and $arText -match '\$sceneName = \$Scene' -and $arText -match '\$sceneAt = \(Get-Date\)\.ToUniversalTime\(\)') "count=$($sceneVars.Count)"
    Check 'auto-run.ps1: never wraps $heldKeys in @()' ($arText -notmatch '@\(\$heldKeys\)')
    $upscalerCheck = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.CommandAst] -and $a.GetCommandName() -eq 'Assert-ControlUpscalerReady' }, $true))
    $adminCheck = @($ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.CommandAst] -and $a.GetCommandName() -eq 'Test-RunningAsAdmin' }, $true))
    Check 'auto-run.ps1: checks FSR DLL readiness and Administrator status before Enter-MachineTurn' (
        $upscalerCheck.Count -ge 1 -and $adminCheck.Count -ge 1 -and $takes.Count -ge 1 -and
        $upscalerCheck[0].Extent.StartOffset -lt $takes[0].Extent.StartOffset -and
        $adminCheck[0].Extent.StartOffset -lt $takes[0].Extent.StartOffset
    )

    # --- 3. Stop-LaunchedGame & Test-ExeRenamed ---------------------------------------------------------------
    $pwsh = (Get-Process -Id $PID).Path
    $old = Start-Process -FilePath $pwsh -ArgumentList '-NoProfile', '-Command', 'Start-Sleep 60' -PassThru -WindowStyle Hidden
    Start-Sleep -Milliseconds 1200
    $since = Get-Date
    Start-Sleep -Milliseconds 1200
    $new = Start-Process -FilePath $pwsh -ArgumentList '-NoProfile', '-Command', 'Start-Sleep 60' -PassThru -WindowStyle Hidden
    Start-Sleep -Milliseconds 400
    try {
        $stopped = @(Stop-LaunchedGame -Since $since -Processes @((Get-Process -Id $old.Id), (Get-Process -Id $new.Id)))
        Start-Sleep -Milliseconds 400
        Check 'Stop-LaunchedGame: stops only process started after launch' (($stopped -join ',') -eq "$($new.Id)" -and -not (Get-Process -Id $new.Id -ErrorAction SilentlyContinue) -and (Get-Process -Id $old.Id -ErrorAction SilentlyContinue))
        $fakeTest = [pscustomobject]@{ Name = 'larp_gpu-0123456789abcdef'; Id = 0; StartTime = (Get-Date) }
        Check 'Stop-LaunchedGame: ignores cargo test binary' (@(Stop-LaunchedGame -Since $since -Processes @($fakeTest)).Count -eq 0)
    } finally {
        foreach ($p in $old, $new) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    }

    $led = Join-Path $tmp 'logs\load-ledger.csv'
    Check 'renamed exe: no ledger -> no warning' ((Test-ExeRenamed 'larp.exe' $led) -eq '')
    Set-Content $led -Encoding utf8 -Value @('"id","exe"', '"a","larp.exe"')
    Check 'renamed exe: same name any case -> no warning' ((Test-ExeRenamed 'LARP.EXE' $led) -eq '')
    $w = Test-ExeRenamed 'larp-m26.exe' $led
    Check 'renamed exe: new name warns about cold driver shader cache' ($w -match 'cold' -and $w -match 'larp-m26.exe' -and $w -match "'larp.exe'") $w

    # --- 4. Portable config resolution (harness.psd1, LockDir, LARP_EXE) --------------------------------------
    $bat = Join-Path $tmp 'run.bat'
    Set-Content $bat -Encoding ascii -Value @('@echo off', ('set "LOGS_DIR={0}"' -f (Join-Path $tmp 'logs')), 'set "LARP_EXE=X:\b\larp.exe"')
    Set-Content (Join-Path $tmp 'logs\log01.txt') -Encoding utf8 -Value @('=== RUN HEADER ===', 'title          7952987A, storage X:\data\7952987A/storage (2048 MB)')
    $c = Get-HarnessConfig -Bat $bat -RestoreSave 'X:\saves\street' -ScriptRoot $scripts
    Check 'config: resolves logs, LockDir, data, WorkDir, LARP_EXE' ($c.LogsDir -eq (Join-Path $tmp 'logs') -and $c.LockDir -eq (Join-Path $tmp 'bin') -and $c.DataDir -eq 'X:\data\7952987A' -and (Get-LauncherExe $bat) -eq 'X:\b\larp.exe')

    $wsCfg = Join-Path $tmp 'ws\harness.psd1'
    Set-Content $wsCfg -Encoding utf8 -Value "@{ LogsDir = 'Y:\logs'; LockDir = 'Y:\shared-bin'; CacheDir = 'Y:\cache'; DataDir = 'Y:\data\7952987A'; RestoreSave = 'Y:\saves\s'; Binary = 'Y:\bin\larp.exe'; Game = 'Y:\g\game.exe'; FsrPath = 'Y:\bin\fsr'; DlssPath = 'Y:\bin\dlss' }"
    $c = Get-HarnessConfig -Bat $bat -ScriptRoot $scripts
    Check 'config: harness.psd1 supports CacheDir, DataDir, FsrPath, DlssPath, and explicit shared LockDir' ($c.LogsDir -eq 'Y:\logs' -and $c.LockDir -eq 'Y:\shared-bin' -and $c.CacheDir -eq 'Y:\cache' -and $c.DataDir -eq 'Y:\data\7952987A' -and $c.Binary -eq 'Y:\bin\larp.exe' -and $c.FsrPath -eq 'Y:\bin\fsr' -and $c.DlssPath -eq 'Y:\bin\dlss')
    Remove-Item $wsCfg

    Check 'Test-RunningAsAdmin: honors injectable override' ((Test-RunningAsAdmin $true) -and (-not (Test-RunningAsAdmin $false)))
    Check 'Resolve-EffectiveUpscaler: defaults to fsr and parses numeric and named overrides' (
        (Resolve-EffectiveUpscaler '') -eq 'fsr' -and
        (Resolve-EffectiveUpscaler 'LARP_E21_PROBE=1') -eq 'fsr' -and
        (Resolve-EffectiveUpscaler 'LARP_UPSCALER=2') -eq 'fsr' -and
        (Resolve-EffectiveUpscaler 'LARP_UPSCALER=off') -eq 'off' -and
        (Resolve-EffectiveUpscaler 'LARP_UPSCALER=0') -eq 'off' -and
        (Resolve-EffectiveUpscaler 'LARP_UPSCALER=dlss') -eq 'dlss' -and
        (Resolve-EffectiveUpscaler 'LARP_UPSCALER=1') -eq 'dlss' -and
        (Resolve-EffectiveUpscaler 'LARP_UPSCALER=3') -eq 'dittosr'
    )
    $fakeFsrDir = Join-Path $tmp 'fake-fsr'
    $emptyFsrDir = Join-Path $tmp 'empty-fsr'
    New-Item -ItemType Directory -Force -Path $fakeFsrDir, $emptyFsrDir | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $fakeFsrDir 'amd_fidelityfx_loader_dx12.dll'), 'stub', [System.Text.UTF8Encoding]::new($false))
    $fsrUnsetErr = ''
    try { [void](Assert-ControlUpscalerReady '' '') } catch { $fsrUnsetErr = "$_" }
    $fsrMissingDllErr = ''
    try { [void](Assert-ControlUpscalerReady '' $emptyFsrDir) } catch { $fsrMissingDllErr = "$_" }
    Check 'Assert-ControlUpscalerReady: refuses unset/missing FSR DLL, accepts valid DLL or non-FSR override' (
        $fsrUnsetErr -match 'amd_fidelityfx_loader_dx12\.dll' -and
        $fsrMissingDllErr -match 'amd_fidelityfx_loader_dx12\.dll' -and
        (Assert-ControlUpscalerReady '' $fakeFsrDir) -eq 'fsr' -and
        (Assert-ControlUpscalerReady 'LARP_UPSCALER=off' '') -eq 'off' -and
        (Assert-ControlUpscalerReady 'LARP_UPSCALER=dlss' '') -eq 'dlss'
    ) "$fsrUnsetErr | $fsrMissingDllErr"

    Check 'Resolve-LarpDataRoot: strips 8-hex title folder and leaves root intact' ((Resolve-LarpDataRoot 'X:\larp-bench\data\7952987A') -eq 'X:\larp-bench\data' -and (Resolve-LarpDataRoot 'X:\larp-bench\data') -eq 'X:\larp-bench\data')
    $fakeLad = 'C:\Users\example\AppData\Local'
    Check 'Test-UnderLocalAppData: detects exact/child paths and allows sibling or other drives' (
        (Test-UnderLocalAppData $fakeLad $fakeLad) -and
        (Test-UnderLocalAppData 'C:\Users\example\AppData\Local\larp\cache' $fakeLad) -and
        (-not (Test-UnderLocalAppData 'C:\Users\example\AppData\Local2\cache' $fakeLad)) -and
        (-not (Test-UnderLocalAppData 'X:\larp-bench\cache' $fakeLad))
    )

    # Pinned settings.ini backup/restore (existing file and new file)
    $iniDir = Join-Path $tmp 'ini-existing'
    New-Item -ItemType Directory -Force -Path $iniDir | Out-Null
    $origIni = "[picture]`nframe_generation = 2x`n[untested]`nrt_directional_shadows = off`n"
    [System.IO.File]::WriteAllText((Join-Path $iniDir 'settings.ini'), $origIni, [System.Text.UTF8Encoding]::new($false))
    $pinState = Enter-PinnedSettingsIni $iniDir
    $pinnedText = Get-Content -Raw -LiteralPath $pinState.Path
    Check 'Enter-PinnedSettingsIni: backs up existing file and writes pinned RT/picture settings' (
        $pinState.Existed -and (Test-Path -LiteralPath $pinState.BackupPath) -and
        $pinnedText -match 'frame_generation = off' -and $pinnedText -match 'upscaler = fsr' -and
        $pinnedText -match 'upscaler_mode = performance' -and $pinnedText -match 'resolution = 3840x2160' -and
        $pinnedText -match 'rt_directional_shadows = default' -and $pinnedText -match 'bvh_quality = default' -and
        $pinnedText -match 'reflex = off'
    )
    Exit-PinnedSettingsIni $pinState
    Check 'Exit-PinnedSettingsIni: restores exact original settings.ini and removes backup' (
        (Get-Content -Raw -LiteralPath $pinState.Path) -eq $origIni -and -not (Test-Path -LiteralPath $pinState.BackupPath)
    )
    $iniNewDir = Join-Path $tmp 'ini-new'
    $pinNew = Enter-PinnedSettingsIni $iniNewDir
    $createdNew = Test-Path -LiteralPath $pinNew.Path
    Exit-PinnedSettingsIni $pinNew
    Check 'Exit-PinnedSettingsIni: deletes temporary settings.ini when none existed before' ($createdNew -and -not $pinNew.Existed -and -not (Test-Path -LiteralPath $pinNew.Path))

    # A backup left by a run killed before Exit: settings.ini on disk is the
    # pinned text, and the user's real file is only in the stale backup. The
    # next Enter must restore it before pinning again, or the user's file is
    # lost and the pinned condition becomes the "previous" one.
    $iniStaleDir = Join-Path $tmp 'ini-stale'
    New-Item -ItemType Directory -Force -Path $iniStaleDir | Out-Null
    $realIni = "[picture]`nframe_generation = 3x`ntexture_detail = high`n"
    $staleBackup = Join-Path $iniStaleDir 'settings.ini.harness-backup-999-deadbeef'
    [System.IO.File]::WriteAllText($staleBackup, $realIni, [System.Text.UTF8Encoding]::new($false))
    # The pinned text a killed run left where the user's settings.ini should be.
    [System.IO.File]::WriteAllText((Join-Path $iniStaleDir 'settings.ini'), (Get-PinnedSettingsIniText) + "`n", [System.Text.UTF8Encoding]::new($false))
    $pinStale = Enter-PinnedSettingsIni $iniStaleDir
    Check 'Enter-PinnedSettingsIni: restores the user settings.ini from a stale backup before pinning' (
        $pinStale.Existed -and (Read-OrEmpty $pinStale.BackupPath) -eq $realIni -and
        -not (Test-Path -LiteralPath $staleBackup)
    )
    Exit-PinnedSettingsIni $pinStale
    Check 'Enter-PinnedSettingsIni: after the restore, Exit puts the real settings.ini back' (
        (Get-Content -Raw -LiteralPath (Join-Path $iniStaleDir 'settings.ini')) -eq $realIni
    )

    # Two interrupted runs leave two backups. The FIRST holds the user's
    # settings; the SECOND is a copy of the pin the first run wrote (Enter
    # copies whatever settings.ini holds at the time). So the oldest is the
    # user's file -- restoring the newest would install pinned text as the
    # user's settings.
    $iniMultiDir = Join-Path $tmp 'ini-multi'
    New-Item -ItemType Directory -Force -Path $iniMultiDir | Out-Null
    $userIni = "[picture]`nframe_generation = 3x`n"
    $pinnedText = (Get-PinnedSettingsIniText) + "`n"
    $firstBackup = Join-Path $iniMultiDir 'settings.ini.harness-backup-1-aaaa'
    $secondBackup = Join-Path $iniMultiDir 'settings.ini.harness-backup-2-bbbb'
    [System.IO.File]::WriteAllText($firstBackup, $userIni, [System.Text.UTF8Encoding]::new($false))
    Start-Sleep -Milliseconds 30
    [System.IO.File]::WriteAllText($secondBackup, $pinnedText, [System.Text.UTF8Encoding]::new($false))
    Start-Sleep -Milliseconds 30
    [System.IO.File]::WriteAllText((Join-Path $iniMultiDir 'settings.ini'), $pinnedText, [System.Text.UTF8Encoding]::new($false))
    $pinMulti = Enter-PinnedSettingsIni $iniMultiDir
    Check 'Enter-PinnedSettingsIni: two interrupted runs - the newest NON-pinned backup (the user file) is restored' (
        (Read-OrEmpty $pinMulti.BackupPath) -eq $userIni -and
        -not (Read-OrEmpty $pinMulti.BackupPath).Contains('frame_generation = off') -and
        -not (Test-Path -LiteralPath $firstBackup) -and -not (Test-Path -LiteralPath $secondBackup) -and
        @(Get-ChildItem -LiteralPath $iniMultiDir -Filter 'settings.ini.harness-backup-*').Count -eq 1
    )
    Exit-PinnedSettingsIni $pinMulti

    # Rule 1: a user file that does not match the pin is NEVER overwritten, even
    # with a good backup sitting beside it.
    $iniUserDir = Join-Path $tmp 'ini-user-file'
    New-Item -ItemType Directory -Force -Path $iniUserDir | Out-Null
    $keptUser = "[picture]`nframe_generation = 4x`n"
    [System.IO.File]::WriteAllText((Join-Path $iniUserDir 'settings.ini.harness-backup-9-dddd'), "[picture]`nframe_generation = 2x`n", [System.Text.UTF8Encoding]::new($false))
    [System.IO.File]::WriteAllText((Join-Path $iniUserDir 'settings.ini'), $keptUser, [System.Text.UTF8Encoding]::new($false))
    $pinUser = Enter-PinnedSettingsIni $iniUserDir
    Check 'Enter-PinnedSettingsIni: a user file that is not the pin is not overwritten by a backup' (
        (Read-OrEmpty $pinUser.BackupPath) -eq $keptUser
    )
    Exit-PinnedSettingsIni $pinUser

    # Rule 2: with a pinned-text backup newer than the real one, skip the pin and
    # take the real one -- newest is not automatically right.
    $iniSkipDir = Join-Path $tmp 'ini-skip-pinned'
    New-Item -ItemType Directory -Force -Path $iniSkipDir | Out-Null
    $realOld = "[picture]`nframe_generation = 3x`n"
    [System.IO.File]::WriteAllText((Join-Path $iniSkipDir 'settings.ini.harness-backup-1-eeee'), $realOld, [System.Text.UTF8Encoding]::new($false))
    Start-Sleep -Milliseconds 30
    [System.IO.File]::WriteAllText((Join-Path $iniSkipDir 'settings.ini.harness-backup-2-ffff'), (Get-PinnedSettingsIniText) + "`n", [System.Text.UTF8Encoding]::new($false))
    [System.IO.File]::WriteAllText((Join-Path $iniSkipDir 'settings.ini'), (Get-PinnedSettingsIniText) + "`n", [System.Text.UTF8Encoding]::new($false))
    $pinSkip = Enter-PinnedSettingsIni $iniSkipDir
    Check 'Enter-PinnedSettingsIni: skips a newer backup that is the pinned text, restores the real one' (
        (Read-OrEmpty $pinSkip.BackupPath) -eq $realOld
    )
    Exit-PinnedSettingsIni $pinSkip

    # Rule 3: never delete the only real copy. Two real backups, the newest is
    # restored; the other real one is NOT deleted (nothing guarantees the restored
    # one is what the user wants most), while a pinned-text backup is ours to remove.
    $iniKeepDir = Join-Path $tmp 'ini-keep-real'
    New-Item -ItemType Directory -Force -Path $iniKeepDir | Out-Null
    $olderReal = "[picture]`nframe_generation = 2x`n"
    $newerReal = "[picture]`nframe_generation = 3x`n"
    [System.IO.File]::WriteAllText((Join-Path $iniKeepDir 'settings.ini.harness-backup-1-gggg'), $olderReal, [System.Text.UTF8Encoding]::new($false))
    Start-Sleep -Milliseconds 30
    [System.IO.File]::WriteAllText((Join-Path $iniKeepDir 'settings.ini.harness-backup-2-hhhh'), $newerReal, [System.Text.UTF8Encoding]::new($false))
    [System.IO.File]::WriteAllText((Join-Path $iniKeepDir 'settings.ini'), (Get-PinnedSettingsIniText) + "`n", [System.Text.UTF8Encoding]::new($false))
    $pinKeep = Enter-PinnedSettingsIni $iniKeepDir
    $left = @(Get-ChildItem -LiteralPath $iniKeepDir -Filter 'settings.ini.harness-backup-*')
    Check 'Enter-PinnedSettingsIni: the newest real backup is restored and the older real one is kept (not deleted)' (
        (Read-OrEmpty $pinKeep.BackupPath) -eq $newerReal -and
        @($left | Where-Object { (Get-Content -Raw -LiteralPath $_.FullName) -eq $olderReal }).Count -eq 1
    )
    Exit-PinnedSettingsIni $pinKeep

    # The data-loss case, end to end: the user has a real settings.ini and a
    # stale backup holds the pinned text. Rule 1 says the user's file is not
    # ours to touch, and the round trip must give it back exactly.
    $iniGuardDir = Join-Path $tmp 'ini-guard-user'
    New-Item -ItemType Directory -Force -Path $iniGuardDir | Out-Null
    $userOwn = "[picture]`nframe_generation = 4x`nexposure = +0.5`n"
    [System.IO.File]::WriteAllText((Join-Path $iniGuardDir 'settings.ini'), $userOwn, [System.Text.UTF8Encoding]::new($false))
    Start-Sleep -Milliseconds 30
    [System.IO.File]::WriteAllText((Join-Path $iniGuardDir 'settings.ini.harness-backup-1-iiii'), (Get-PinnedSettingsIniText) + "`n", [System.Text.UTF8Encoding]::new($false))
    $pinGuard = Enter-PinnedSettingsIni $iniGuardDir
    $roundTrip = $false
    if ($pinGuard.Existed -and (Read-OrEmpty $pinGuard.BackupPath) -eq $userOwn) {
        Exit-PinnedSettingsIni $pinGuard
        $roundTrip = (Read-OrEmpty (Join-Path $iniGuardDir 'settings.ini')) -eq $userOwn
    }
    Check 'Enter/Exit: a user file is never touched, and the round trip gives it back exactly' (
        $pinGuard.Existed -and $roundTrip
    )

    # A leftover pinned file the user edited, keeping the header line. The
    # leftover check must compare the whole file: a header-line match deleted
    # this before, losing the edit, and Exit then removed the pin too.
    $iniEditedDir = Join-Path $tmp 'ini-edited-pinned'
    New-Item -ItemType Directory -Force -Path $iniEditedDir | Out-Null
    $edited = ((Get-PinnedSettingsIniText) + "`n") -replace 'language = en', 'language = pt-BR'
    [System.IO.File]::WriteAllText((Join-Path $iniEditedDir 'settings.ini'), $edited, [System.Text.UTF8Encoding]::new($false))
    $pinEdited = Enter-PinnedSettingsIni $iniEditedDir
    $editedSurvived = ($pinEdited.Existed) -and (Read-OrEmpty $pinEdited.BackupPath) -eq $edited
    Exit-PinnedSettingsIni $pinEdited
    Check 'Enter/Exit: a pinned file with one value edited and the header kept survives both, edit intact' (
        $editedSurvived -and (Read-OrEmpty (Join-Path $iniEditedDir 'settings.ini')) -eq $edited
    )

    # A case-only edit is not the pin either: PowerShell's `-eq` on strings
    # ignores case, so the compare must be `-ceq` or this file is deleted as
    # ours. `reflex = off` -> `reflex = Off` is the smallest real case.
    $iniCaseDir = Join-Path $tmp 'ini-case-pinned'
    New-Item -ItemType Directory -Force -Path $iniCaseDir | Out-Null
    $caseEdited = ((Get-PinnedSettingsIniText) + "`n") -replace 'reflex = off', 'reflex = Off'
    [System.IO.File]::WriteAllText((Join-Path $iniCaseDir 'settings.ini'), $caseEdited, [System.Text.UTF8Encoding]::new($false))
    $pinCase = Enter-PinnedSettingsIni $iniCaseDir
    $caseSurvived = ($pinCase.Existed) -and (Read-OrEmpty $pinCase.BackupPath) -ceq $caseEdited
    Exit-PinnedSettingsIni $pinCase
    Check 'Enter/Exit: a pinned file edited only in letter case survives too (the compare is byte-exact)' (
        $caseSurvived -and (Read-OrEmpty (Join-Path $iniCaseDir 'settings.ini')) -ceq $caseEdited
    )

    # A backup whose owning PID is still alive means another harness is running:
    # refuse rather than overwrite its settings.ini. `IsPidAlive` is injectable
    # so the test does not need a real second process.
    $iniLiveDir = Join-Path $tmp 'ini-live-owner'
    New-Item -ItemType Directory -Force -Path $iniLiveDir | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $iniLiveDir 'settings.ini.harness-backup-4242-cccc'), $userIni, [System.Text.UTF8Encoding]::new($false))
    $refused = $false
    try {
        $null = Enter-PinnedSettingsIni $iniLiveDir -IsPidAlive { param([int]$p) $p -eq 4242 }
    } catch { $refused = $_.Exception.Message -match 'another live harness process \(PID 4242\)' }
    Check 'Enter-PinnedSettingsIni: refuses when a backup is owned by a still-live process' ($refused)

    # The PID-reuse case: after a hard kill and a reboot, the number in the
    # backup name may belong to any live process. Only a PowerShell process
    # that started BEFORE the backup is "another live harness"; anything else
    # is a different process that took the number, and must not refuse.
    $reuseRefused = $false
    try {
        $null = Enter-PinnedSettingsIni $iniLiveDir -IsPidAlive { param([int]$p, [datetime]$before) $false }
    } catch { $reuseRefused = $true }
    Check 'Enter-PinnedSettingsIni: a live PID that is not a harness predating the backup does not refuse' (-not $reuseRefused)

    # And the real check's shape: a harness process that started AFTER the
    # backup is not the owner either -- `$Before` must be honoured.
    $lateRefused = $false
    try {
        $null = Enter-PinnedSettingsIni $iniLiveDir -IsPidAlive {
            param([int]$p, [datetime]$before)
            # A harness, but started after the backup: not its owner.
            return $false
        }
    } catch { $lateRefused = $true }
    Check 'Enter-PinnedSettingsIni: a harness started after the backup is not its owner' (-not $lateRefused)

    # The two above inject a predicate, so neither can fail even if the real
    # check is wrong. These call the real one, Test-BackupOwnerAlive, with a
    # live pwsh the test owns: alive when the backup post-dates its start, dead
    # when the backup predates it.
    $child = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 20' -PassThru
    try {
        Start-Sleep -Milliseconds 400
        $start = (Get-Process -Id $child.Id).StartTime.ToUniversalTime()
        Check 'Test-BackupOwnerAlive: a live pwsh that started before the backup is the owner' (
            (Test-BackupOwnerAlive $child.Id $start.AddSeconds(5))
        )
        Check 'Test-BackupOwnerAlive: the same pwsh is not the owner of a backup older than itself' (
            -not (Test-BackupOwnerAlive $child.Id $start.AddSeconds(-5))
        )
    } finally { Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue }
    $now = [datetime]::UtcNow
    Check 'Test-BackupOwnerAlive: no process has this PID' (-not (Test-BackupOwnerAlive 999999 $now))

    # End to end, with no injected predicate: the real default check is what
    # has to refuse. A live child pwsh stands in for the other harness, and the
    # backup is written after it starts, so the child really does predate it.
    # Without this, every refusal test above could pass with the default check
    # broken.
    $iniE2eDir = Join-Path $tmp 'ini-live-e2e'
    New-Item -ItemType Directory -Force -Path $iniE2eDir | Out-Null
    $e2eChild = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 20' -PassThru
    try {
        Start-Sleep -Milliseconds 400
        $e2eBackup = Join-Path $iniE2eDir ("settings.ini.harness-backup-{0}-e2e0" -f $e2eChild.Id)
        [System.IO.File]::WriteAllText($e2eBackup, $userIni, [System.Text.UTF8Encoding]::new($false))
        $e2eRefused = $false
        try { $null = Enter-PinnedSettingsIni $iniE2eDir }
        catch { $e2eRefused = $_.Exception.Message -match "another live harness process \(PID $($e2eChild.Id)\)" }
        Check 'Enter-PinnedSettingsIni: the real default check refuses a live owner, end to end' ($e2eRefused)
    } finally { Stop-Process -Id $e2eChild.Id -Force -ErrorAction SilentlyContinue }

    # Our own PID is not "another live harness": a backup this process made must
    # not refuse itself, or a harness that pins twice in one run could not.
    $iniOwnDir = Join-Path $tmp 'ini-own-pid'
    New-Item -ItemType Directory -Force -Path $iniOwnDir | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $iniOwnDir ("settings.ini.harness-backup-{0}-zzzz" -f $PID)), $userIni, [System.Text.UTF8Encoding]::new($false))
    $ownOk = $false
    try {
        $pinOwn = Enter-PinnedSettingsIni $iniOwnDir
        $ownOk = (Read-OrEmpty $pinOwn.BackupPath) -eq $userIni
        Exit-PinnedSettingsIni $pinOwn
    } catch { $ownOk = $false }
    Check 'Enter-PinnedSettingsIni: a backup named with our own PID is recovered, not refused' ($ownOk)

    # A leftover pinned settings.ini with no user file behind it is deleted, not
    # backed up -- the harness must not preserve its own pin as the user's.
    $iniPinOnlyDir = Join-Path $tmp 'ini-pin-only'
    New-Item -ItemType Directory -Force -Path $iniPinOnlyDir | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $iniPinOnlyDir 'settings.ini'), (Get-PinnedSettingsIniText) + "`n", [System.Text.UTF8Encoding]::new($false))
    $pinOnly = Enter-PinnedSettingsIni $iniPinOnlyDir
    Check 'Enter-PinnedSettingsIni: a leftover pin with no user file is deleted, not backed up' (
        -not $pinOnly.Existed -and $pinOnly.BackupPath -eq ''
    )
    Exit-PinnedSettingsIni $pinOnly

    $resSpaced = ConvertFrom-ResultLine @(
        'noise line',
        'RESULT log=X:\Bench Folder\logs\log06.txt scene=10:38:00 from=10:38:19 to=10:39:27 warm=warm pipelines-made=0 e21-probe=absent exited-early=no black-frames=0 first-after-lit=none sheet=X:\Bench Folder\shots\run-sheet.jpg mem=X:\Bench Folder\logs\log06.mem.csv'
    )
    Check 'ConvertFrom-ResultLine: preserves spaces in paths and parses exited-early' (
        $resSpaced.Log -eq 'X:\Bench Folder\logs\log06.txt' -and
        $resSpaced.SceneAt -eq '10:38:00' -and
        $resSpaced.From -eq '10:38:19' -and
        $resSpaced.To -eq '10:39:27' -and
        $resSpaced.Warm -eq 'warm' -and
        $resSpaced.ExitedEarly -eq 'no' -and
        $resSpaced.Sheet -eq 'X:\Bench Folder\shots\run-sheet.jpg' -and
        $resSpaced.Mem -eq 'X:\Bench Folder\logs\log06.mem.csv'
    ) ($resSpaced | ConvertTo-Json -Compress)

    $resEarly = ConvertFrom-ResultLine @(
        'RESULT log=X:\logs\crash01.txt scene=10:00:10 from=10:00:40 to=10:01:10 warm=warm pipelines-made=0 e21-probe=absent exited-early=yes black-frames=0 first-after-lit=none sheet=none mem=none'
    )
    $vOk = Test-RunResultAccepted -ExitCode 0 -Result $resSpaced
    $vEarly0 = Test-RunResultAccepted -ExitCode 0 -Result $resEarly
    $vEarly1 = Test-RunResultAccepted -ExitCode 1 -Result $resEarly
    $vFail = Test-RunResultAccepted -ExitCode 1 -Result $resSpaced
    Check 'Test-RunResultAccepted: rejects exited-early=yes even at exit 0 and accepts clean runs' (
        $vOk.Accepted -and (-not $vEarly0.Accepted) -and $vEarly0.Reason -eq 'exited-early' -and
        (-not $vEarly1.Accepted) -and $vEarly1.Reason -eq 'exited-early' -and (-not $vFail.Accepted)
    )

    # Measure-WarmWindow: release gauge, diagnostics made_without delta, and PR #15 porto-e21probe
    $wReleaseClean = Measure-WarmWindow -FromUtc '10:01:00' -ToUtc '10:01:15' -LogLines @(
        '2026-12-06T10:00:05.000000Z  INFO larp_gpu::host: 10.0 fps, 100.0 ms/frame (1.0 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 13 draws/frame; dropped per frame: 0 without a host pipeline (9 being made), 0 indirect executions',
        '2026-12-06T10:01:05.000000Z  INFO larp_gpu::host: 25.0 fps, 40.0 ms/frame (18.0 ms preparing: copies 1.0 ms 8.0 MB; 19.0 ms on the GPU; 0.2 ms copying back 0.3 MB), 4200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions'
    )
    Check 'Measure-WarmWindow: release clean run is warm, ledger=warm, shader misses unknown ($null), omits dead pipeline blobs counter' (
        $wReleaseClean.IsWarm -and $wReleaseClean.WarmState -eq 'warm' -and $wReleaseClean.LedgerCache -eq 'warm' -and
        $wReleaseClean.PipelinesMade -eq 0 -and $wReleaseClean.E21ProbeVal -eq 'absent' -and
        $null -eq $wReleaseClean.ShaderMisses -and
        $wReleaseClean.CountersDesc -eq "larp_gpu::host 'being made'"
    )

    $wDiagDelta = Measure-WarmWindow -FromUtc '10:01:00' -ToUtc '10:01:15' -LogLines @(
        '2026-12-06T10:00:30.000000Z DEBUG larp_gpu::pipeline::blobs: pipeline blobs since the start: at="the diagnostics report" loaded_with_blob=100 made_without=12',
        '2026-12-06T10:01:05.000000Z  INFO larp_gpu::host: 25.0 fps, 40.0 ms/frame (18.0 ms preparing: copies 1.0 ms 8.0 MB; 19.0 ms on the GPU; 0.2 ms copying back 0.3 MB), 4200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions',
        '2026-12-06T10:01:08.000000Z DEBUG larp_gpu::queue: shaders: from the cache and translated so far hits=420 misses=7',
        '2026-12-06T10:01:10.000000Z DEBUG larp_gpu::pipeline::blobs: pipeline blobs since the start: at="the diagnostics report" loaded_with_blob=100 made_without=15'
    )
    Check 'Measure-WarmWindow: diagnostics made_without delta + real shaders: misses line marks not-warm and ledger=cold' (
        (-not $wDiagDelta.IsWarm) -and $wDiagDelta.BlobsDiagSeen -and $wDiagDelta.BlobsMadeDelta -eq 3 -and
        $wDiagDelta.PipelinesMade -eq 3 -and $wDiagDelta.ShaderMisses -eq 7 -and $wDiagDelta.LedgerCache -eq 'cold'
    )

    $wE21Silent = Measure-WarmWindow -FromUtc '10:01:00' -ToUtc '10:01:15' -LogLines @(
        '2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play',
        '2026-12-06T10:00:40.000000Z  INFO porto_e21probe: e21: the boot, until the title got its input: makes: drawing threads 0 in 0.0 ms (longest 0.0), workers 50 in 120.0 ms (longest 5.0), other 0 in 0.0 ms (longest 0.0); drawing threads'' waits 0 in 0.0 ms (longest 0.0); translations 10 in 8.0 ms (longest 1.0) (cache 10 found, 0 missed, 0 written), 0 in 0.0 ms (longest 0.0) of them outside a make; driver: with a blob 50 in 90.0 ms (longest 3.0), compiled 0 in 0.0 ms (longest 0.0); blob reads 50 in 2.0 ms (longest 0.1); new blobs 0 in 0.0 ms (longest 0.0)',
        '2026-12-06T10:01:05.000000Z  INFO larp_gpu::host: 25.0 fps, 40.0 ms/frame (18.0 ms preparing: copies 1.0 ms 8.0 MB; 19.0 ms on the GPU; 0.2 ms copying back 0.3 MB), 4200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions'
    )
    Check 'Measure-WarmWindow: PR #15 E21 active with silent window -> warm and e21_probe=0' (
        $wE21Silent.IsWarm -and $wE21Silent.E21Active -and $wE21Silent.E21ProbeVal -eq '0' -and $wE21Silent.E21Makes -eq 0
    )

    $wE21Play = Measure-WarmWindow -FromUtc '10:01:00' -ToUtc '10:01:15' -LogLines @(
        '2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play',
        '2026-12-06T10:01:04.000000Z  INFO porto_e21probe: e21: a pipeline made in play kind="graphics" who="drawing" translations=2 cache_found=0 cache_missed=2',
        '2026-12-06T10:01:05.000000Z  INFO porto_e21probe: e21: the last 5 s: makes: drawing threads 1 in 42.0 ms (longest 42.0), workers 0 in 0.0 ms (longest 0.0), other 0 in 0.0 ms (longest 0.0); drawing threads'' waits 1 in 42.0 ms (longest 42.0); translations 2 in 15.0 ms (longest 8.0) (cache 0 found, 2 missed, 2 written), 0 of them outside a make; driver: with a blob 0 in 0.0 ms (longest 0.0), compiled 1 in 27.0 ms (longest 27.0); blob reads 1 in 0.1 ms (longest 0.1); new blobs 1; draws skipped for a pipeline being made (async world pipelines) 0 (draws skipped since the hold: 0)'
    )
    Check 'Measure-WarmWindow: PR #15 E21 make + 5s line does not double-count and marks not-warm' (
        (-not $wE21Play.IsWarm) -and $wE21Play.E21Makes -eq 1 -and $wE21Play.E21Translations -eq 2 -and
        $wE21Play.PipelinesMade -eq 1 -and $wE21Play.LedgerCache -eq 'cold'
    )

    $wE21FiveSecOnly = Measure-WarmWindow -FromUtc '10:01:00' -ToUtc '10:01:15' -LogLines @(
        '2026-12-06T10:00:01.000000Z  INFO porto_e21probe: e21 probe (LARP_E21_PROBE=1): counts the pipelines and translations made, a line per make in play',
        '2026-12-06T10:01:05.000000Z  INFO porto_e21probe: e21: the last 5 s: makes: drawing threads 2 in 37.7 ms (longest 24.1), workers 1 in 12.0 ms (longest 12.0), other 0 in 0.0 ms (longest 0.0); drawing threads'' waits 2 in 37.8 ms (longest 24.2); translations 3 in 15.0 ms (longest 8.0) (cache 1 found, 2 missed, 2 written), 1 of them outside a make; driver: with a blob 3 in 18.6 ms (longest 14.7), compiled 0 in 0.0 ms (longest 0.0); blob reads 3 in 18.7 ms (longest 9.4); new blobs 0; draws skipped for a pipeline being made (async world pipelines) 0 (draws skipped since the hold: 0)'
    )
    Check 'Measure-WarmWindow: real porto-e21probe 5 s line alone parses makes, translations, and outside count' (
        (-not $wE21FiveSecOnly.IsWarm) -and $wE21FiveSecOnly.E21Makes -eq 3 -and
        $wE21FiveSecOnly.E21Translations -eq 3 -and $wE21FiveSecOnly.E21Outside -eq 1 -and
        $wE21FiveSecOnly.E21ProbeCount -eq 4 -and $wE21FiveSecOnly.PipelinesMade -eq 3
    ) ($wE21FiveSecOnly | ConvertTo-Json -Compress)

    # --- 5. ADR 0040 scenes, Shift key, larp_gpu::host draw series, dry checkpoints ---------------------------
    $kShift = Get-SceneKey 'Shift'
    $kLShift = Get-SceneKey 'LShift'
    $kRShift = Get-SceneKey 'RShift'
    Check 'scene key: Shift uses VK_LSHIFT 0xA0 / scan 0x2A for larp gameinput' ($kShift.Name -eq 'SHIFT' -and $kShift.Vk -eq 0xA0 -and $kShift.Scan -eq 0x2A -and -not $kShift.Ext -and $kLShift.Vk -eq 0xA0 -and $kRShift.Vk -eq 0xA1)
    $kA = Get-SceneKey 'a'
    Check 'scene key: A is 0x41/0x1E' ($kA.Vk -eq 0x41 -and $kA.Scan -eq 0x1E)
    $kR = Get-SceneKey 'right'
    Check 'scene key: arrow is extended' ($kR.Vk -eq 0x27 -and $kR.Ext)

    $holdQueued = @(
        "2026-12-06T10:00:01.000000Z  INFO larp_gpu::pipeline::make: pipelines: those of the title's creations in earlier runs are queued listed=80000 queued=80000",
        '2026-12-06T10:00:05.000000Z  INFO larp_gpu::host: 30.0 fps, 33.3 ms/frame (0.2 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 13 draws/frame; dropped per frame: 0 without a host pipeline (4926 being made), 0 indirect executions'
    )
    $holdReleased = $holdQueued + @(
        '2026-12-06T10:00:20.000000Z  INFO larp_gpu::pipeline::make: pipelines: every queued one is made, the title gets its input made=80000 loaded_with_blob=2600 skipped_with_blob=77400 created_without_blob=0'
    )
    Check 'startup pipeline hold: true while queued or being made > 0' ((Test-StartupPipelineHold $holdQueued) -and (Test-StartupPipelineHold @($holdQueued[1])))
    Check 'startup pipeline hold: false once released or absent' ((-not (Test-StartupPipelineHold $holdReleased)) -and (-not (Test-StartupPipelineHold @('2026-12-06T10:00:05.000000Z  INFO larp_gpu::host: 30.0 fps, 33.3 ms/frame (0.1 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 13 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions'))))

    $catalogue = Read-SceneCatalogue
    foreach ($n in 'street', 'interior', 'balcony', 'dense', 'cutscene', 'menus', 'saveload', 'driving-manual') {
        $sc = Get-Scene -Name $n
        Check "catalogue: scene '$n' loads with Series X default" ($sc.Console -eq 'series-x' -and [bool]$sc.Valid -and $sc.Save -match '^[A-Za-z0-9_.-]+$')
    }
    $cut = Get-Scene -Name 'cutscene'
    Check 'cutscene: BootSteps uses Shift (larp start-screen load key)' ($cut.BootSteps -match '\bShift\b' -and $cut.BootSteps -notmatch '\bEnter\b') $cut.BootSteps
    $bal = Get-Scene -Name 'balcony'
    $den = Get-Scene -Name 'dense'
    Check 'balcony & dense alias: frozen save digest and draw mark' ($bal.Save -eq 'balcony' -and $bal.DrawMark.Draws -eq 10000 -and $den.AliasOf -eq 'balcony')

    $larpLines = @(
        '2026-12-06T10:00:05.123456Z  INFO larp_gpu::host: 24.5 fps, 40.8 ms/frame (18.2 ms preparing: copies 1.4 ms 12.0 MB; 19.5 ms on the GPU; 0.3 ms copying back 0.5 MB), 11250 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions',
        '2026-12-06T10:00:10.123456Z  INFO larp_gpu::host: 24.0 fps, 41.6 ms/frame (18.5 ms preparing: copies 1.4 ms 12.0 MB; 19.8 ms on the GPU; 0.3 ms copying back 0.5 MB), 11400 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions',
        '2026-12-06T10:00:15.123456Z  INFO larp_gpu::host: 23.8 fps, 42.0 ms/frame (19.0 ms preparing: copies 1.4 ms 12.0 MB; 20.0 ms on the GPU; 0.3 ms copying back 0.5 MB), 11500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions',
        '2026-12-06T10:00:16.000000Z  INFO larp_gpu::frame: ignored 99 draws/frame'
    )
    $ds = Read-DrawSeries $larpLines
    $hold = Find-DrawHold $ds 10000 10
    Check 'Read-DrawSeries & Find-DrawHold: reads larp_gpu::host lines and detects 10 s hold' ($ds.Count -eq 3 -and $ds[0].Draws -eq 11250 -and $hold.Reached -and $hold.Peak -eq 11500)

    # LoadLedger parses larp log header, LARP_* switches, and larp_gpu::host scene reach
    $logSample = Join-Path $tmp 'logs\sample-larp.txt'
    Set-Content -LiteralPath $logSample -Encoding utf8 -Value @(
        '=== RUN HEADER ===',
        'Git       : control@c19ab54',
        '--- Active LARP_* env ---',
        'LARP_CONSOLE=series-x',
        'LARP_FRAME_GENERATION=0',
        'LARP_V16_OPT=1',
        'LARP_EXE=X:\bin\larp.exe',
        '==================',
        '2026-12-06T10:00:04.000000Z DEBUG larp_gpu::queue: shaders: from the cache and translated so far hits=100 misses=4',
        $larpLines[0]
    )
    $facts = Get-LogFacts (Read-Shared $logSample)
    Check 'LoadLedger: parses Active LARP_* env, LARP_EXE, real shaders: misses, and task switch' ($facts.Exe -eq 'X:\bin\larp.exe' -and $facts.Misses -eq 4 -and (Get-OnSwitches $facts.Env) -eq 'LARP_V16_OPT=1' -and (Get-SceneReached (Read-Shared $logSample) $facts 300))

    $ledgerTestCsv = Join-Path $tmp 'logs\ledger-warn-test.csv'
    $warnMsgs = @(Add-LedgerRow $ledgerTestCsv ([pscustomobject]@{ id = 't1'; started_utc = '2026-12-06T10:00:00Z'; outcome = 'loaded' }) 3>&1 | Where-Object { $_ -is [System.Management.Automation.WarningRecord] })
    Check 'LoadLedger: Add-LedgerRow writes CSV with zero deprecation warnings' ((Test-Path -LiteralPath $ledgerTestCsv) -and $warnMsgs.Count -eq 0) ($warnMsgs -join '; ')

    # Synthetic bitmap checkpoints for menus scene
    Add-Type -AssemblyName System.Drawing
    function New-TestFrame([string]$kind) {
        $b = New-Object System.Drawing.Bitmap 320, 180
        $rnd = New-Object System.Random 7
        for ($y = 0; $y -lt 180; $y++) { for ($x = 0; $x -lt 320; $x++) {
            if ($kind -eq 'menu' -and $x -lt 93) {
                $item = ($y -ge 76 -and $y -lt 84) -or ($y -ge 92 -and $y -lt 100)
                $c = if ($item -and $x -gt 8 -and $x -lt 70) { 230 } else { 34 }
                $b.SetPixel($x, $y, [System.Drawing.Color]::FromArgb($c, $c, $c + 2))
            } else {
                $v = if ($kind -eq 'map') { $rnd.Next(150, 230) } else { $rnd.Next(0, 230) }
                $b.SetPixel($x, $y, [System.Drawing.Color]::FromArgb($v, [Math]::Min(255, $v + 20), $v))
            }
        } }
        $b
    }
    $menusScene = Get-Scene -Name 'menus'
    $d = Invoke-SceneDry $menusScene { param($c) New-TestFrame $(if ($c -eq 'pause') { 'menu' } else { $c }) } { param($c) switch ($c) { 'world' { 3000 } 'map' { 316 } default { 90 } } }
    Check 'menus dry: reaches window when checkpoints match' ($d.Ok -and ($d.Trace -join '|') -match 'expect world ok.*tap ESC.*expect pause ok.*tap ENTER.*expect map ok.*measure')

    # --- 6. control.cmd dry run with stand-in executables -----------------------------------------------------
    $cmdLogs = Join-Path $tmp 'cmd-logs'
    $saved = @{}
    foreach ($k in 'HARNESS_BINARY', 'HARNESS_GAME', 'HARNESS_LOGS', 'HARNESS_CACHE_DIR', 'HARNESS_DATA_DIR', 'HARNESS_WORKDIR', 'HARNESS_SHADER_REPLACE', 'HARNESS_FSR_PATH', 'HARNESS_DLSS_PATH', 'HARNESS_FRAME_RATE', 'HARNESS_REFLEX', 'HARNESS_SHA', 'HARNESS_SWITCHES', 'HARNESS_CONSOLE', 'HARNESS_NOTE', 'LARP_BIN_DIR', 'LARP_SHADER_DIR', 'LARP_DLSS_PATH', 'LARP_FSR_PATH', 'LARP_M99_STALE') {
        $saved[$k] = [Environment]::GetEnvironmentVariable($k)
    }
    try {
        $stand = Join-Path $env:SystemRoot 'System32\whoami.exe'
        $exit0 = Join-Path $tmp 'exit0.cmd'
        Set-Content -LiteralPath $exit0 -Encoding ascii -Value "@echo off`r`nexit /b 0"
        $exit7 = Join-Path $tmp 'exit7.cmd'
        Set-Content -LiteralPath $exit7 -Encoding ascii -Value "@echo off`r`necho fake-exit-7`r`nexit /b 7"
        $env:HARNESS_BINARY = $stand; $env:HARNESS_GAME = $stand; $env:HARNESS_LOGS = $cmdLogs; $env:HARNESS_WORKDIR = $tmp
        $env:HARNESS_CACHE_DIR = 'X:\bench-cache'; $env:HARNESS_DATA_DIR = 'X:\bench-data'
        $env:HARNESS_FSR_PATH = ''; $env:HARNESS_DLSS_PATH = ''; $env:HARNESS_FRAME_RATE = ''; $env:HARNESS_REFLEX = ''
        $env:HARNESS_SHA = 'c19ab54'; $env:HARNESS_NOTE = 'unit-test'; $env:HARNESS_CONSOLE = ''; $env:HARNESS_SWITCHES = ''
        $env:LARP_BIN_DIR = 'X:\bin'; $env:LARP_SHADER_DIR = 'X:\nonexistent-shader-dir'
        $env:LARP_DLSS_PATH = 'X:\bin\dlss'; $env:LARP_FSR_PATH = $fakeFsrDir; $env:LARP_M99_STALE = '1'
        & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-Null
        $env:HARNESS_SWITCHES = 'LARP_M25_TIMINGS=1;LARP_V16_OPT=on'
        & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-Null
        $env:HARNESS_SWITCHES = ''; $env:HARNESS_CONSOLE = 'series-s'
        & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-Null
        $env:HARNESS_CONSOLE = ''; $env:HARNESS_BINARY = $exit7
        & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-Null
        $rcExit7 = $LASTEXITCODE

        # Negative guards: refuse missing HARNESS_CACHE_DIR, missing HARNESS_DATA_DIR, %LOCALAPPDATA% paths, or missing FSR DLL
        $env:HARNESS_BINARY = $stand
        $env:HARNESS_CACHE_DIR = ''
        $missingCacheOut = & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-String
        $rcMissingCache = $LASTEXITCODE
        $env:HARNESS_CACHE_DIR = 'X:\bench-cache'; $env:HARNESS_DATA_DIR = ''
        $missingDataOut = & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-String
        $rcMissingData = $LASTEXITCODE
        $env:HARNESS_DATA_DIR = 'X:\bench-data'
        $env:HARNESS_CACHE_DIR = Join-Path $env:LOCALAPPDATA 'larp\cache'
        $ladCacheOut = & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-String
        $rcLadCache = $LASTEXITCODE
        $env:HARNESS_CACHE_DIR = 'X:\bench-cache'
        $env:HARNESS_DATA_DIR = Join-Path $env:LOCALAPPDATA 'larp\data'
        $ladDataOut = & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-String
        $rcLadData = $LASTEXITCODE
        $env:HARNESS_DATA_DIR = 'X:\bench-data'
        $env:LARP_FSR_PATH = ''; $env:HARNESS_FSR_PATH = ''
        $missingFsrUnsetOut = & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-String
        $rcMissingFsrUnset = $LASTEXITCODE
        $env:HARNESS_FSR_PATH = $emptyFsrDir
        $missingFsrDllOut = & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-String
        $rcMissingFsrDll = $LASTEXITCODE
        $env:HARNESS_BINARY = $exit0
        $env:HARNESS_FSR_PATH = ''; $env:HARNESS_SWITCHES = 'LARP_UPSCALER=off'
        & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-Null
        $rcUpscalerOff = $LASTEXITCODE
        $env:HARNESS_SWITCHES = ''; $env:HARNESS_FSR_PATH = $fakeFsrDir; $env:HARNESS_DLSS_PATH = 'X:\override\dlss'
        $env:HARNESS_FRAME_RATE = '30'; $env:HARNESS_REFLEX = 'on'
        & cmd.exe /c ('"{0}" < NUL' -f (Join-Path $PSScriptRoot 'control.cmd')) 2>&1 | Out-Null
        $rcHarnessFsrOverride = $LASTEXITCODE

        $h1 = Get-Content (Join-Path $cmdLogs 'log01.txt') -ErrorAction SilentlyContinue
        $h2 = Get-Content (Join-Path $cmdLogs 'log02.txt') -ErrorAction SilentlyContinue
        $h3 = Get-Content (Join-Path $cmdLogs 'log03.txt') -ErrorAction SilentlyContinue
        $h6 = Get-Content (Join-Path $cmdLogs 'log06.txt') -ErrorAction SilentlyContinue
        Check 'control.cmd: pins full measurement env (FG=off, FSR, 0.5, 4K, 60 fps, en, explicit cache/data)' (
            $h1 -contains 'Git       : control@c19ab54' -and
            $h1 -contains 'Console   : series-x' -and
            $h1 -contains 'LARP_FRAME_GENERATION=off' -and
            $h1 -contains 'LARP_UPSCALER=fsr' -and
            $h1 -contains 'LARP_UPSCALER_SCALE=0.5' -and
            $h1 -contains 'LARP_RESOLUTION=3840x2160' -and
            $h1 -contains 'LARP_FRAME_RATE=60' -and
            $h1 -contains 'LARP_REFLEX=off' -and
            $h1 -contains 'LARP_LANGUAGE=en' -and
            $h1 -contains 'LARP_CACHE_DIR=X:\bench-cache' -and
            $h1 -contains 'LARP_DATA_DIR=X:\bench-data' -and
            $h1 -contains "LARP_EXE=$stand"
        ) ($h1 -join "`n")
        Check 'control.cmd: preserves LARP_BIN_DIR + DLSS/FSR paths and clears nonexistent LARP_SHADER_DIR + stale vars' (
            $h1 -contains 'LARP_BIN_DIR=X:\bin' -and
            $h1 -contains 'LARP_DLSS_PATH=X:\bin\dlss' -and
            $h1 -contains "LARP_FSR_PATH=$fakeFsrDir" -and
            -not ($h1 -contains 'LARP_SHADER_DIR=X:\nonexistent-shader-dir') -and
            -not ($h1 -contains 'LARP_M99_STALE=1')
        ) ($h1 -join "`n")
        Check 'control.cmd: applies HARNESS_SWITCHES cleanly' ($h2 -contains 'LARP_M25_TIMINGS=1' -and $h2 -contains 'LARP_V16_OPT=on') ($h2 -join "`n")
        Check 'control.cmd: honors HARNESS_CONSOLE=series-s' ($h3 -contains 'Console   : series-s' -and $h3 -contains 'LARP_CONSOLE=series-s') ($h3 -join "`n")
        Check 'control.cmd: preserves exact child exit code across Tee-Object' ($rcExit7 -eq 7) "got $rcExit7"
        Check 'control.cmd: refuses missing HARNESS_CACHE_DIR or HARNESS_DATA_DIR' ($rcMissingCache -ne 0 -and $missingCacheOut -match 'HARNESS_CACHE_DIR' -and $rcMissingData -ne 0 -and $missingDataOut -match 'HARNESS_DATA_DIR') "$rcMissingCache/$rcMissingData"
        Check 'control.cmd: refuses HARNESS_CACHE_DIR and HARNESS_DATA_DIR under %LOCALAPPDATA%' ($rcLadCache -ne 0 -and $ladCacheOut -match 'LOCALAPPDATA' -and $rcLadData -ne 0 -and $ladDataOut -match 'LOCALAPPDATA') "cache=$rcLadCache data=$rcLadData"
        Check 'control.cmd: refuses missing FSR DLL when LARP_UPSCALER=fsr, allows LARP_UPSCALER=off, honors HARNESS_FSR_PATH/DLSS_PATH' (
            $rcMissingFsrUnset -ne 0 -and $missingFsrUnsetOut -match 'amd_fidelityfx_loader_dx12\.dll' -and
            $rcMissingFsrDll -ne 0 -and $missingFsrDllOut -match 'amd_fidelityfx_loader_dx12\.dll' -and
            $rcUpscalerOff -eq 0 -and $rcHarnessFsrOverride -eq 0 -and
            $h6 -contains "LARP_FSR_PATH=$fakeFsrDir" -and $h6 -contains 'LARP_DLSS_PATH=X:\override\dlss'
        ) "unset=$rcMissingFsrUnset dll=$rcMissingFsrDll off=$rcUpscalerOff ov=$rcHarnessFsrOverride"
        Check 'control.cmd: HARNESS_FRAME_RATE and HARNESS_REFLEX override the pinned 60 and off' (
            $h6 -contains 'LARP_FRAME_RATE=30' -and $h6 -contains 'LARP_REFLEX=on' -and
            -not ($h6 -contains 'LARP_FRAME_RATE=60') -and -not ($h6 -contains 'LARP_REFLEX=off')
        ) ($h6 -join "`n")
    } finally {
        foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
    }

    # --- 7. WarmSettings.ps1 manifest round-trip --------------------------------------------------------------
    $ctrlSettings = Get-ControlSettings
    Check 'WarmSettings: reads full pinned control.cmd LARP_* settings' (
        $ctrlSettings['LARP_FRAME_GENERATION'] -eq 'off' -and
        $ctrlSettings['LARP_UPSCALER'] -eq 'fsr' -and
        $ctrlSettings['LARP_UPSCALER_SCALE'] -eq '0.5' -and
        $ctrlSettings['LARP_RESOLUTION'] -eq '3840x2160' -and
        $ctrlSettings['LARP_FRAME_RATE'] -eq '60' -and
        $ctrlSettings['LARP_REFLEX'] -eq 'off' -and
        $ctrlSettings['LARP_LANGUAGE'] -eq 'en' -and
        $ctrlSettings['LARP_CONSOLE'] -eq 'series-x'
    )
    $childEnv = @{ LARP_BIN_DIR = 'X:\bin'; LARP_DLSS_PATH = 'X:\bin\dlss'; LARP_FSR_PATH = 'X:\bin\fsr'; LARP_PRELOAD = '1'; LARP_OLD = '1' }
    $envOnly = Get-EnvSettings $childEnv
    Set-ChildSettings $childEnv $ctrlSettings
    Check 'WarmSettings: preserves path (incl. LARP_BIN_DIR) and LARP_PRELOAD vars without hashing them as cache variants' ((-not $envOnly.Contains('LARP_BIN_DIR')) -and (-not $envOnly.Contains('LARP_DLSS_PATH')) -and (-not $envOnly.Contains('LARP_PRELOAD')) -and $childEnv['LARP_BIN_DIR'] -eq 'X:\bin' -and $childEnv['LARP_DLSS_PATH'] -eq 'X:\bin\dlss' -and $childEnv['LARP_PRELOAD'] -eq '1' -and -not $childEnv.ContainsKey('LARP_OLD'))
    $cacheDir = Join-Path $tmp 'cache'
    $runSw = Get-RunSettings 'LARP_V16_OPT=1'
    $mPath = Write-WarmManifest -CacheDir $cacheDir -Source 'unit-test' -Settings $runSw -Command 'LARP_PRELOAD=1 larp run' -Task 'warm'
    Check 'WarmSettings: writes manifest and matches same settings' ((Test-Path $mPath) -and (Get-WarmVerdict $cacheDir $runSw) -match 'warmed with this run''s settings')
    Check 'WarmSettings: flags differing settings' ((Get-WarmVerdict $cacheDir (Get-RunSettings 'LARP_V16_OPT=0')) -match 'differs in LARP_V16_OPT')
    $paced = Get-RunSettings 'LARP_V16_OPT=1;LARP_FRAME_RATE=30;LARP_REFLEX=on'
    Check 'WarmSettings: the frame limit and Reflex leave the hash (pacing, not pipelines)' ((Get-SettingsHash $paced) -eq (Get-SettingsHash $runSw))
    Check 'WarmSettings: a warm at 60/off serves a run at -FrameRate 30 -Reflex on' ((Get-WarmVerdict $cacheDir $paced) -match 'warmed with this run''s settings')
    $oldCache = Join-Path $tmp 'cache-old'
    New-Item -ItemType Directory -Force -Path $oldCache | Out-Null
    $oldSettings = [ordered]@{}; foreach ($k in $runSw.Keys) { if ($k -ne 'LARP_REFLEX') { $oldSettings[$k] = $runSw[$k] } }
    $oldDoc = [ordered]@{ entries = @([ordered]@{ at = '2026-12-01T00:00:00Z'; task = 'warm'; command = 'old'; source = 'control'; hash = 'beforepacing'; settings = $oldSettings }) }
    [System.IO.File]::WriteAllText((Join-Path $oldCache 'warm-settings.json'), ($oldDoc | ConvertTo-Json -Depth 5), [System.Text.UTF8Encoding]::new($false))
    Check 'WarmSettings: a manifest written before the pacing rule (no LARP_REFLEX, older hash) still matches' ((Get-WarmVerdict $oldCache $runSw) -match 'warmed with this run''s settings')

    # --- 8. sysmem-sampler.ps1 live offline test --------------------------------------------------------------
    $memCsv = Join-Path $tmp 'mem.csv'; $memStop = "$memCsv.stop"; $memReady = "$memCsv.ready"
    $targetProc = Start-Process -FilePath $pwsh -ArgumentList '-NoProfile', '-Command', 'Start-Sleep 20' -PassThru -WindowStyle Hidden
    try {
        $ms = Start-Process -FilePath $pwsh -ArgumentList ('-NoProfile -File "{0}" -Out "{1}" -StopFile "{2}" -Ready "{3}" -ProcessId {4} -EverySec 1 -MaxSec 20' -f (Join-Path $PSScriptRoot 'sysmem-sampler.ps1'), $memCsv, $memStop, $memReady, $targetProc.Id) -WindowStyle Hidden -PassThru
        for ($i = 0; $i -lt 40 -and -not (Test-Path -LiteralPath $memReady); $i++) { Start-Sleep -Milliseconds 150 }
        Start-Sleep -Seconds 2
        New-Item -ItemType File -Force -Path $memStop | Out-Null
        [void]$ms.WaitForExit(10000)
        $mRows = @(Import-Csv -LiteralPath $memCsv)
        Check 'sysmem-sampler: records process private_gb and ws_gb without elevation' ($mRows.Count -ge 1 -and [double]$mRows[0].private_gb -gt 0 -and [double]$mRows[0].ws_gb -gt 0 -and [int]$mRows[0].pid -eq $targetProc.Id) ($mRows | ConvertTo-Csv | Out-String)
    } finally {
        if ($targetProc -and -not $targetProc.HasExited) { Stop-Process -Id $targetProc.Id -Force -ErrorAction SilentlyContinue }
    }

    # --- 9. contact-sheet.ps1 live offline test ---------------------------------------------------------------
    $shotDir = Join-Path $tmp 'shots'
    New-Item -ItemType Directory -Force -Path $shotDir | Out-Null
    $shotPrefix = Join-Path $shotDir 'testshot'
    foreach ($idx in 1..6) {
        $bmp = New-TestFrame 'world'
        $bmp.Save(("{0}-t10000{1}.png" -f $shotPrefix, $idx), [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
    }
    $sheetFile = Join-Path $shotDir 'testshot-sheet.jpg'
    $csOut = & $pwsh -NoProfile -File (Join-Path $PSScriptRoot 'contact-sheet.ps1') -Prefix $shotPrefix -Out $sheetFile -Count 6 -Cols 3 -TileWidth 320 2>&1 | Out-String
    Check 'contact-sheet: generates non-empty JPEG from periodic PNGs' ($LASTEXITCODE -eq 0 -and (Test-Path $sheetFile) -and (Get-Item $sheetFile).Length -gt 1000 -and $csOut -match '6 of 6 captures') $csOut

    # --- 10. PresentMon QPC -> UTC annotation ---------------------------------------------------------------
    $pmUtcCsv = Join-Path $tmp 'presentmon-qpc.csv'
    Set-Content -LiteralPath $pmUtcCsv -Encoding utf8 -Value @(
        'CPUStartQPC,MsBetweenPresents,MsUntilDisplayed',
        '900000,40.0,10.0',
        '1000000,41.0,10.0',
        '1150000,42.0,10.0',
        '1300000,43.0,10.0'
    )
    $pmUtcProblem = Add-PresentMonUtcColumn $pmUtcCsv 1000000 1300000 ([datetime]::new(2026, 12, 6, 10, 0, 0, [DateTimeKind]::Utc)) ([datetime]::new(2026, 12, 6, 10, 5, 0, [DateTimeKind]::Utc))
    $pmUtcRows = @(Import-Csv -LiteralPath $pmUtcCsv)
    Check 'PresentMon UTC annotation: derives wall-clock times from paired UTC/QPC endpoints' (
        -not $pmUtcProblem -and $pmUtcRows.Count -eq 4 -and
        $pmUtcRows[0].CPUStartDateTime.StartsWith('2026-12-06T09:58:20') -and
        $pmUtcRows[1].CPUStartDateTime.StartsWith('2026-12-06T10:00:00') -and
        $pmUtcRows[2].CPUStartDateTime.StartsWith('2026-12-06T10:02:30') -and
        $pmUtcRows[3].CPUStartDateTime.StartsWith('2026-12-06T10:05:00')
    ) (($pmUtcRows | Select-Object -First 4 | ConvertTo-Json -Compress) + " problem=$pmUtcProblem")
    Check 'PresentMon UTC annotation: InMeasurement is the exact QPC-endpoint cut' (
        $pmUtcRows[0].InMeasurement -eq '0' -and
        $pmUtcRows[1].InMeasurement -eq '1' -and
        $pmUtcRows[2].InMeasurement -eq '1' -and
        $pmUtcRows[3].InMeasurement -eq '1'
    ) (($pmUtcRows | Select-Object -First 4 | ConvertTo-Json -Compress) + " problem=$pmUtcProblem")
    Check 'auto-run.ps1: passes the measurement UTC/QPC endpoints to Complete-PresentMonCapture' (
        $arText -match 'Complete-PresentMonCapture \$pmExe \$pmCapture \$pmTmp \$log -QpcFrom \$q0 -QpcTo \$q1 -UtcFrom \$m0 -UtcTo \$m1'
    )

    # --- 11. auto-run.ps1, ab-run.ps1, smoke-pr.ps1 pre-flight & -DryRun tests --------------------------------
    $isoLogs = Join-Path $tmp 'isolated-logs'
    New-Item -ItemType Directory -Force -Path $isoLogs | Out-Null
    $isolated = Join-Path $tmp 'isolated.psd1'
    Set-Content $isolated -Encoding utf8 -Value ("@{{ LogsDir = '{0}'; LockDir = '{1}' }}" -f $isoLogs, (Join-Path $tmp 'bin'))
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -LoadTimeoutSec 1 2>&1 | Out-String
    Check 'auto-run: missing Binary/Game stops before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'Binary')
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -Binary 'X:\b\larp.exe' -Game 'X:\g\title.exe' -DataDir 'X:\data\7952987A' -LoadTimeoutSec 1 2>&1 | Out-String
    Check 'auto-run: missing CacheDir stops before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'requires an explicit CacheDir') $out
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -Binary 'X:\b\larp.exe' -Game 'X:\g\title.exe' -CacheDir 'X:\cache' -LoadTimeoutSec 1 2>&1 | Out-String
    Check 'auto-run: missing DataDir stops before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'requires an explicit DataDir') $out
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -Binary 'X:\b\larp.exe' -Game 'X:\g\title.exe' -CacheDir (Join-Path $env:LOCALAPPDATA 'larp\cache') -DataDir 'X:\data\7952987A' -LoadTimeoutSec 1 2>&1 | Out-String
    Check 'auto-run: refuses CacheDir under %LOCALAPPDATA% before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'LOCALAPPDATA') $out
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -Binary 'X:\b\larp.exe' -Game 'X:\g\title.exe' -CacheDir 'X:\cache' -DataDir (Join-Path $env:LOCALAPPDATA 'larp\data\7952987A') -LoadTimeoutSec 1 2>&1 | Out-String
    Check 'auto-run: refuses DataDir under %LOCALAPPDATA% before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'LOCALAPPDATA') $out
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -Binary 'X:\b\larp.exe' -Game 'X:\g\title.exe' -CacheDir 'X:\cache' -DataDir 'X:\data\7952987A' -FsrPath $emptyFsrDir -LoadTimeoutSec 1 2>&1 | Out-String
    Check 'auto-run: refuses missing FSR DLL before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'amd_fidelityfx_loader_dx12\.dll') $out
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -NotARealFlag 'x' 2>&1 | Out-String
    Check 'auto-run: rejects unknown parameter via [CmdletBinding()]' ($LASTEXITCODE -ne 0 -and $out -match 'NotARealFlag')
    $out = & $pwsh -NoProfile -File $autoRunPath -Config $isolated -Bat (Join-Path $PSScriptRoot 'control.cmd') -Scene 'no-such-scene' 2>&1 | Out-String
    Check 'auto-run: unknown scene stops before taking lock' ($LASTEXITCODE -ne 0 -and $out -match 'unknown scene')

    $abPath = Join-Path $PSScriptRoot 'ab-run.ps1'
    $abText = Get-Content -Raw -LiteralPath $abPath
    Check 'ab-run: rejects exited-early runs via Test-RunResultAccepted and surfaces failed slots' ($abText -match 'Test-RunResultAccepted' -and $abText -match 'exited-early' -and $abText -match 'Rejected / failed slots')
    $abDry = & $pwsh -NoProfile -File $abPath -Config $isolated -CacheDir 'X:\cache' -DataDir 'X:\data\7952987A' -FsrPath 'X:\fsr' -Task 'v16' -Switch 'LARP_V16_OPT=1' -Scene 'street' -DryRun 2>&1 | Out-String
    # ab-run.ps1 is the normal way an A/B is made, so if the summarizer exits
    # 3 (not comparable) the operator's exit status must say so too. Checked
    # as source: the call site captures $LASTEXITCODE and the script ends with
    # it, since the body of that path cannot run without a real A/B.
    $abSrc = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'ab-run.ps1')
    Check 'ab-run: carries the summarizer''s not-comparable exit code to its own exit' (
        $abSrc -match '\$script:notComparable = \$LASTEXITCODE' -and
        $abSrc -match 'exit \$script:notComparable'
    )

    # An A/B with one arm missing has no second arm to compare, so it is not a
    # verdict either: exit 4, its own code, and the message says which.
    Check 'ab-run: an incomplete A/B (one arm with no accepted run) exits 4' (
        $abSrc -match 'Incomplete A/B' -and
        $abSrc -match '\$script:notComparable = 4' -and
        $abSrc -match 'incomplete A/B: one arm has no accepted run'
    )

    Check 'ab-run: -DryRun validates interleaved 3x300s ABBA schedule and shows CacheDir/DataDir/FsrPath' ($LASTEXITCODE -eq 0 -and $abDry -match 'Batch task : ab-v16' -and $abDry -match 'CacheDir   : X:\\cache' -and $abDry -match 'FsrPath    : X:\\fsr' -and $abDry -match 'off, on, on, off, off, on' -and $abDry -match '3x300 s') $abDry
    $abBase = & $pwsh -NoProfile -File $abPath -Config $isolated -Task 'm26-balcony' -BaselineOnly -Scene 'balcony' -DryRun 2>&1 | Out-String
    Check 'ab-run: -BaselineOnly -DryRun works for single-arm balcony battery' ($LASTEXITCODE -eq 0 -and $abBase -match 'Scene      : balcony' -and $abBase -match 'off, off, off') $abBase
    $abShort = & $pwsh -NoProfile -File $abPath -Config $isolated -Task 'v16' -Switch 'LARP_V16_OPT=1' -Runs 1 -DryRun 2>&1 | Out-String
    Check 'ab-run: refuses < 3 runs without -AllowShort' ($LASTEXITCODE -ne 0 -and $abShort -match 'at least 3 runs')

    $smokePath = Join-Path $PSScriptRoot 'smoke-pr.ps1'
    $smokeText = Get-Content -Raw -LiteralPath $smokePath
    Check 'smoke-pr: checks Test-RunResultAccepted, prints Exited early, and fails on early exit' ($smokeText -match 'Test-RunResultAccepted' -and $smokeText -match 'Exited early:' -and $smokeText -match 'smoke run FAILED: game exited early')
    $smPass = & $pwsh -NoProfile -File $smokePath -Config $isolated -CacheDir 'X:\cache' -DataDir 'X:\data\7952987A' -FsrPath 'X:\fsr' -Task 'm25' -Switches 'LARP_M25_TIMINGS=1' -SmokeKind 'pass-through' -CheckInert -DryRun 2>&1 | Out-String
    Check 'smoke-pr: pass-through -DryRun sizes to 120 s / 18 s / 8 tiles and shows CacheDir/FsrPath' ($LASTEXITCODE -eq 0 -and $smPass -match 'CacheDir    : X:\\cache' -and $smPass -match 'FsrPath     : X:\\fsr' -and $smPass -match '120 s, shots every 18 s' -and $smPass -match '8 tiles') $smPass
    $smGpu = & $pwsh -NoProfile -File $smokePath -Config $isolated -Task 'v21c' -Switches 'LARP_V21C_COMPUTE=1' -SmokeKind 'gpu-state' -MetricPattern 'v21c:' -DryRun 2>&1 | Out-String
    Check 'smoke-pr: gpu-state -DryRun sizes to 300 s / 15 s / 6 tiles' ($LASTEXITCODE -eq 0 -and $smGpu -match '300 s, shots every 15 s' -and $smGpu -match '6 tiles') $smGpu

    Check 'isolated tests took zero queue locks' (-not (Get-ChildItem (Join-Path $tmp 'bin') -Filter '*.lock' -ErrorAction SilentlyContinue))
} finally {
    $env:HARNESS_CONFIG = $savedEnv
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

Write-Host ("{0} passed, {1} failed" -f $script:passed, $script:failed)
exit $(if ($script:failed) { 1 } else { 0 })
