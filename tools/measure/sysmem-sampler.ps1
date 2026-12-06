<#
  sysmem-sampler.ps1 - unelevated memory and VRAM sampler for larp measurement runs
  (Porto task M26; adapted from moesuito-dev/victory-native tools/measure/sysmem-sampler.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Samples the target game process (by -ProcessId or -Game name) every -EverySec seconds without
  elevation and writes a UTF-8 CSV with:
    utc              ISO-8601 UTC timestamp
    t_s              seconds since sampling started
    pid              game process ID (empty until found)
    private_gb       process private commit (PrivateMemorySize64) in GiB
    ws_gb            process working set (WorkingSet64) in GiB
    local_vram_mb    process local GPU memory usage (GPU Process Memory -> Local Usage) in MiB
    nonlocal_vram_mb process non-local GPU memory usage (Non Local Usage) in MiB
    sys_commit_gb    system-wide committed memory in GiB (empty if counter unavailable)
    sys_avail_mb     system-wide available physical memory in MiB (empty if counter unavailable)

  Stops when -StopFile appears, when the watched process exits after being found, or after -MaxSec
  (or -Minutes * 60 when -Minutes > 0). Writes -Ready once initialised.
#>
param(
    [Parameter(Mandatory)][string]$Out,
    [string]$StopFile = '',
    [string]$Ready = '',
    [int]$ProcessId = 0,
    [string]$Game = 'larp',
    [int]$EverySec = 2,
    [int]$MaxSec = 7200,
    [double]$Minutes = 0
)
$ErrorActionPreference = 'Stop'
$inv = [cultureinfo]::InvariantCulture
if ($Minutes -gt 0) { $MaxSec = [int][Math]::Ceiling($Minutes * 60.0) }
if ($EverySec -lt 1) { $EverySec = 1 }

$outDir = Split-Path -Parent $Out
if ($outDir -and -not (Test-Path -LiteralPath $outDir)) {
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}

$header = 'utc,t_s,pid,private_gb,ws_gb,local_vram_mb,nonlocal_vram_mb,sys_commit_gb,sys_avail_mb'
Set-Content -LiteralPath $Out -Value $header -Encoding utf8

$gpuMemCat = $null
try { $gpuMemCat = New-Object System.Diagnostics.PerformanceCounterCategory('GPU Process Memory') } catch { $gpuMemCat = $null }
$commitCounter = $null; $availCounter = $null
try {
    $commitCounter = New-Object System.Diagnostics.PerformanceCounter('Memory', 'Committed Bytes')
    $availCounter = New-Object System.Diagnostics.PerformanceCounter('Memory', 'Available MBytes')
    [void]$commitCounter.NextValue()
    [void]$availCounter.NextValue()
} catch {
    $commitCounter = $null; $availCounter = $null
}

function Read-ProcessVramMb([int]$TargetPid) {
    $res = [pscustomobject]@{ Local = $null; NonLocal = $null }
    if (-not $gpuMemCat -or $TargetPid -le 0) { return $res }
    try {
        $data = $gpuMemCat.ReadCategory()
        $prefix = "pid_${TargetPid}_"
        if ($data.Contains('Local Usage')) {
            $sum = [int64]0; $found = $false
            foreach ($name in $data['Local Usage'].Keys) {
                if ("$name".StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $sum += [int64]$data['Local Usage'][$name].RawValue
                    $found = $true
                }
            }
            if ($found) { $res.Local = [double]$sum / 1MB }
        }
        if ($data.Contains('Non Local Usage')) {
            $sum = [int64]0; $found = $false
            foreach ($name in $data['Non Local Usage'].Keys) {
                if ("$name".StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $sum += [int64]$data['Non Local Usage'][$name].RawValue
                    $found = $true
                }
            }
            if ($found) { $res.NonLocal = [double]$sum / 1MB }
        }
    } catch { }
    $res
}

function Find-TargetProcess {
    if ($ProcessId -gt 0) {
        return (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)
    }
    Get-Process -Name $Game -ErrorAction SilentlyContinue | Sort-Object StartTime | Select-Object -First 1
}

function Fmt([object]$v, [string]$spec) {
    if ($null -eq $v) { '' } else { ([double]$v).ToString($spec, $inv) }
}

if ($Ready) { Set-Content -LiteralPath $Ready -Value 'ready' -Encoding utf8 }

$life = [System.Diagnostics.Stopwatch]::StartNew()
$proc = $null
$everFound = $false

try {
    while ($life.Elapsed.TotalSeconds -lt $MaxSec) {
        if ($StopFile -and (Test-Path -LiteralPath $StopFile)) { break }
        if (-not $proc) {
            $proc = Find-TargetProcess
            if ($proc) { $everFound = $true }
        }
        if ($proc) {
            $exited = $true
            try {
                $proc.Refresh()
                $exited = $proc.HasExited
            } catch { $exited = $true }
            if ($exited) {
                if ($everFound) { break }
                $proc = $null
            }
        }

        $pidStr = ''; $privGb = $null; $wsGb = $null; $localMb = $null; $nonLocalMb = $null
        if ($proc) {
            try {
                $pidStr = [string]$proc.Id
                $privGb = [double]$proc.PrivateMemorySize64 / 1GB
                $wsGb = [double]$proc.WorkingSet64 / 1GB
                $vram = Read-ProcessVramMb $proc.Id
                $localMb = $vram.Local
                $nonLocalMb = $vram.NonLocal
            } catch { }
        }

        $sysCommitGb = $null; $sysAvailMb = $null
        try {
            if ($commitCounter) { $sysCommitGb = [double]$commitCounter.NextValue() / 1GB }
            if ($availCounter) { $sysAvailMb = [double]$availCounter.NextValue() }
        } catch { }

        $row = @(
            [datetime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $inv),
            $life.Elapsed.TotalSeconds.ToString('0.0', $inv),
            $pidStr,
            (Fmt $privGb '0.000'),
            (Fmt $wsGb '0.000'),
            (Fmt $localMb '0.0'),
            (Fmt $nonLocalMb '0.0'),
            (Fmt $sysCommitGb '0.00'),
            (Fmt $sysAvailMb '0')
        ) -join ','
        Add-Content -LiteralPath $Out -Value $row -Encoding utf8

        $remaining = $MaxSec - $life.Elapsed.TotalSeconds
        if ($remaining -le 0) { break }
        $sleepMs = [int][Math]::Min($EverySec * 1000, [Math]::Max(100, $remaining * 1000))
        $slept = 0
        while ($slept -lt $sleepMs) {
            if ($StopFile -and (Test-Path -LiteralPath $StopFile)) { break }
            $chunk = [Math]::Min(250, $sleepMs - $slept)
            Start-Sleep -Milliseconds $chunk
            $slept += $chunk
        }
    }
} finally {
    if ($commitCounter) { $commitCounter.Dispose() }
    if ($availCounter) { $availCounter.Dispose() }
}
