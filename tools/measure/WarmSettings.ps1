<#
  WarmSettings.ps1 - settings used by a warm job and the manifest recorded beside larp's cache
  (Porto tasks M15 and M26; adapted from moesuito-dev/victory-native tools/measure/WarmSettings.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Dot-sourced by machine-turn.ps1 and auto-run.ps1; nothing here starts a process or takes a lock.
#>

# File-location and warm-job variables kept from the shell (never part of the shader-cache variant).
$script:WarmFileSettings = @(
    'LARP_CONFIG', 'LARP_GAME_DIR', 'LARP_CACHE_DIR', 'LARP_DATA_DIR',
    'LARP_SHADER_REPLACE', 'LARP_BIN_DIR',
    'LARP_DLSS_PATH', 'LARP_FSR_PATH', 'LARP_DITTOSR_PATH', 'LARP_SDL_PATH', 'LARP_STREAMLINE_DIR',
    'LARP_PRELOAD', 'LARP_PRELOAD_FLUSH_S', 'LARP_PRELOAD_THREADS', 'LARP_PRELOAD_CPU'
)
$script:WarmManifestName = 'warm-settings.json'

# Pacing settings: they change when frames are made, never which pipelines the title asks for, so a
# warm made at one value serves a run at any other. They stay in the settings a warm job runs with
# and in the manifest, but are left out of the hash and the comparison. LARP_FRAME_RATE sets the
# frame interval and the game clock's least step (crates/larp-game/src/settings.rs, key frame_rate);
# LARP_REFLEX is the driver's sleep mode (crates/larp-gpu/src/reflex.rs). A run's -FrameRate or
# -Reflex override (auto-run.ps1, HARNESS_FRAME_RATE and HARNESS_REFLEX in control.cmd) is therefore
# not threaded into Get-RunSettings: whatever value it set, the warm verdict is the same.
$script:WarmPacingSettings = @('LARP_FRAME_RATE', 'LARP_REFLEX')

# Literal LARP_* settings defined in control.cmd (excluding paths and %...% expansions).
function Get-ControlSettings([string]$Path = (Join-Path $PSScriptRoot 'control.cmd')) {
    $s = [ordered]@{}
    foreach ($line in [System.IO.File]::ReadAllLines($Path)) {
        if ($line -match '^\s*set\s+"(LARP_[A-Z0-9_]+)=([^"%]*)"\s*$' -and $Matches[1] -notin $script:WarmFileSettings) {
            $s[$Matches[1]] = $Matches[2]
        }
    }
    if (-not $s.Count) { throw "no LARP_ settings found in $Path" }
    $s
}

# Parse "NAME=value;NAME=value" (auto-run.ps1 -Switches, control.cmd HARNESS_SWITCHES) into an ordered map.
function ConvertFrom-SwitchList([string]$List) {
    $s = [ordered]@{}
    foreach ($one in @($List -split ';' | Where-Object { $_.Trim() })) {
        if ($one -notmatch '^\s*(LARP_[A-Za-z0-9_]+)=(.*)$') { throw "a switch must be NAME=value with a LARP_ prefix, not '$one'" }
        $s[$Matches[1]] = $Matches[2]
    }
    $s
}

function Get-RunSettings([string]$Switches = '', [string]$ControlPath = (Join-Path $PSScriptRoot 'control.cmd')) {
    $s = Get-ControlSettings $ControlPath
    $sw = ConvertFrom-SwitchList $Switches
    foreach ($k in $sw.Keys) { $s[$k] = $sw[$k] }
    $s
}

function Get-EnvSettings($Environment) {
    $s = [ordered]@{}
    foreach ($k in @($Environment.Keys | Sort-Object)) {
        if ($k -match '^LARP_' -and $k -notin $script:WarmFileSettings -and $k -ne 'LARP_EXE') {
            $s[$k] = [string]$Environment[$k]
        }
    }
    $s
}

function Get-SettingsHash($Settings) {
    $text = (@($Settings.Keys | Where-Object { $_ -notin $script:WarmPacingSettings } | Sort-Object | ForEach-Object { "$_=$($Settings[$_])" }) -join "`n")
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { $h = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($text)) } finally { $sha.Dispose() }
    (-join ($h | ForEach-Object { $_.ToString('x2') })).Substring(0, 12)
}

function Compare-Settings($A, $B) {
    $names = @(@($A.Keys) + @($B.Keys) | Where-Object { $_ -notin $script:WarmPacingSettings } | Sort-Object -Unique)
    @($names | Where-Object { -not ($A.Contains($_) -and $B.Contains($_) -and "$($A[$_])" -ceq "$($B[$_])") })
}

function Set-ChildSettings($Environment, $Settings) {
    foreach ($k in @($Environment.Keys)) {
        if ($k -match '^LARP_' -and $k -notin $script:WarmFileSettings) { [void]$Environment.Remove($k) }
    }
    foreach ($k in $Settings.Keys) { $Environment[$k] = [string]$Settings[$k] }
}

# Cache folder resolved by larp: LARP_CACHE_DIR, else cache_dir in LARP_CONFIG/larp.toml, else %LOCALAPPDATA%\larp\cache.
function Resolve-LarpCacheDir($Environment, [string]$WorkDir) {
    $get = { param($k) if ($Environment.ContainsKey($k) -and $Environment[$k]) { [string]$Environment[$k] } else { '' } }
    $dir = & $get 'LARP_CACHE_DIR'
    if ($dir) { return $dir }
    $toml = & $get 'LARP_CONFIG'
    if (-not $toml) { $toml = Join-Path $WorkDir 'larp.toml' }
    if (Test-Path -LiteralPath $toml -PathType Leaf) {
        $m = Select-String -LiteralPath $toml -Pattern '^\s*cache_dir\s*=\s*(?:''([^'']*)''|"([^"]*)")' | Select-Object -First 1
        if ($m) {
            $v = if ($m.Matches[0].Groups[1].Success) { $m.Matches[0].Groups[1].Value } else { $m.Matches[0].Groups[2].Value -replace '\\\\', '\' }
            if ($v) { return $v }
        }
    }
    $base = & $get 'LOCALAPPDATA'
    if (-not $base) { $base = $env:LOCALAPPDATA }
    if ($base) { return [System.IO.Path]::Combine($base, 'larp', 'cache') }
    ''
}

function Resolve-ControlWorkDir([string]$ScriptRoot = $PSScriptRoot) {
    if ($env:HARNESS_WORKDIR) { return $env:HARNESS_WORKDIR }
    if (Get-Command Find-HarnessConfig -ErrorAction SilentlyContinue) {
        $path = Find-HarnessConfig '' $ScriptRoot
        if ($path) {
            $file = Import-PowerShellDataFile -LiteralPath $path
            if ($file.ContainsKey('WorkDir') -and $file.WorkDir) { return [string]$file.WorkDir }
        }
    }
    Split-Path -Parent (Split-Path -Parent $ScriptRoot)
}

function Write-WarmManifest([string]$CacheDir, [string]$Source, $Settings, [string]$Command, [string]$Task) {
    if (-not $CacheDir) { return '' }
    if (-not (Test-Path -LiteralPath $CacheDir)) { New-Item -ItemType Directory -Force -Path $CacheDir | Out-Null }
    $path = Join-Path $CacheDir $script:WarmManifestName
    $hash = Get-SettingsHash $Settings
    $entries = [System.Collections.Generic.List[object]]::new()
    foreach ($e in @(Read-WarmManifest $CacheDir)) {
        if (@(Compare-Settings $e.Settings $Settings).Count) {
            $entries.Add([ordered]@{ at = $e.At; task = $e.Task; command = $e.Command; source = $e.Source; hash = $e.Hash; settings = $e.Settings })
        }
    }
    $entries.Add([ordered]@{
        at       = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
        task     = $Task
        command  = $Command
        source   = $Source
        hash     = $hash
        settings = $Settings
    })
    $doc = [ordered]@{ entries = $entries.ToArray() }
    [System.IO.File]::WriteAllText($path, ($doc | ConvertTo-Json -Depth 5), [System.Text.UTF8Encoding]::new($false))
    $path
}

function Read-WarmManifest([string]$CacheDir) {
    if (-not $CacheDir) { return @() }
    $path = Join-Path $CacheDir $script:WarmManifestName
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return @() }
    $j = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
    $list = if ($j.PSObject.Properties['entries']) { @($j.entries) } else { @($j) }
    foreach ($e in $list) {
        $s = [ordered]@{}
        foreach ($p in $e.settings.PSObject.Properties) { $s[$p.Name] = [string]$p.Value }
        $at = if ($e.at -is [datetime]) { $e.at.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ') } else { [string]$e.at }
        [pscustomobject]@{ At = $at; Task = [string]$e.task; Command = [string]$e.command; Source = [string]$e.source; Hash = [string]$e.hash; Settings = $s; Path = $path }
    }
}

function Get-WarmVerdict([string]$CacheDir, $RunSettings) {
    $all = @(Read-WarmManifest $CacheDir)
    if (-not $all.Count) { return "no warm manifest ($script:WarmManifestName) in ${CacheDir}: settings used to warm the cache are unknown" }
    $runHash = Get-SettingsHash $RunSettings
    # By settings, not by the stored hash: an entry written while the pacing settings were still hashed
    # matches a run that differs from it only in them.
    $same = $all | Where-Object { -not @(Compare-Settings $_.Settings $RunSettings).Count } | Select-Object -Last 1
    if ($same) { return "warmed with this run's settings ($runHash, $($same.Source), $($same.At))" }
    $near = $null; $diff = @()
    foreach ($e in $all) {
        $d = @(Compare-Settings $e.Settings $RunSettings)
        if (-not $near -or $d.Count -lt $diff.Count) { $near = $e; $diff = $d }
    }
    $shown = ($diff | Select-Object -First 8) -join ', '
    if ($diff.Count -gt 8) { $shown += ", +$($diff.Count - 8)" }
    "no warm matching this run's settings ($runHash) in ${CacheDir} ($($all.Count) in manifest); nearest ($($near.Hash), $($near.Source), $($near.At)) differs in $shown"
}
