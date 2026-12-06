<#
  boot-sampler.ps1 - lightweight stream-condition sampler for boot and measurement windows
  (Porto tasks M14 and M26; adapted from moesuito-dev/victory-native tools/measure/boot-sampler.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Samples named processes via kept handles and one "GPU Engine" counter read per second, warming up
  before writing -Ready so start-up overhead never falls inside the boot or measured window.

  Usage (started by auto-run.ps1):
    pwsh -NoProfile -File boot-sampler.ps1 -Out <csv> -StopFile <path> -Ready <path> [-Game larp]
#>
param(
    [Parameter(Mandatory)][string]$Out,
    [string]$StopFile = '',
    [string]$Ready = '',
    [string]$Game = 'larp',
    [string]$Ndi = 'Application.Network.ScanConverterHX.x64',
    [int]$MaxSec = 600,
    [int]$IntervalMs = 1000
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'LoadLedger.ps1')
$inv = [cultureinfo]::InvariantCulture
$me = [System.Diagnostics.Process]::GetCurrentProcess()
$life = [System.Diagnostics.Stopwatch]::StartNew()
$category = New-Object System.Diagnostics.PerformanceCounterCategory('GPU Engine')

function Read-Gpu {
    try { $category.ReadCategory()['Utilization Percentage'] } catch { $null }
}
function Find-One([string]$name) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | Sort-Object StartTime | Select-Object -First 1
}
function Get-Cpu($state) {
    if (-not $state.P) { return $null }
    try { $now = $state.P.TotalProcessorTime } catch { $state.P = $null; return $null }
    $at = $life.Elapsed
    $pct = if ($null -ne $state.LastCpu) { 100.0 * ($now - $state.LastCpu).TotalMilliseconds / [Math]::Max(1.0, ($at - $state.LastAt).TotalMilliseconds) } else { $null }
    $state.LastCpu = $now; $state.LastAt = $at
    $pct
}
function Fmt($v) { if ($null -eq $v) { '' } else { ([double]$v).ToString('0.0', $inv) } }

$header = 't_s,game_cpu,ndi_cpu,video,other_compute,other_pid,sampler_ms,wall_ms,game_gpu,other_3d,dwm_3d,obs_cpu,obs_video,obs_3d,parsec_video,sunshine_video,ndi_video,display,utc'
$gameState = [pscustomobject]@{ P = $null; LastCpu = $null; LastAt = $null }
$ndiState = [pscustomobject]@{ P = $null; LastCpu = $null; LastAt = $null }
$obsState = [pscustomobject]@{ P = $null; LastCpu = $null; LastAt = $null }
$script:pids = Get-StreamerPids
function Fmt-If([string]$who, $v) { if (@($script:pids[$who]).Count) { Fmt $v } else { '' } }
$script:prev = $null
$script:dwmPid = 0
$d = Find-One 'dwm'
if ($d) { $script:dwmPid = $d.Id }

function Add-Sample([TimeSpan]$found) {
    $cur = Read-Gpu
    $ndiPid = if ($ndiState.P) { $ndiState.P.Id } else { 0 }
    $pct = ConvertTo-GpuPercent $script:prev $cur
    $use = Get-GpuUse $pct $gameState.P.Id $me.Id $ndiPid $script:dwmPid @($script:pids.obs)
    $st = ConvertTo-StreamerUse $pct $script:pids
    $script:prev = $cur
    $row = @(
        ($life.Elapsed - $found).TotalSeconds.ToString('0.0', $inv), (Fmt (Get-Cpu $gameState)), (Fmt (Get-Cpu $ndiState)),
        (Fmt $use.Video), (Fmt $use.OtherCompute), $(if ($use.OtherPid) { $use.OtherPid } else { '' }),
        [int]$me.TotalProcessorTime.TotalMilliseconds, [int]$life.ElapsedMilliseconds,
        (Fmt $use.Game), (Fmt $use.Other3d), (Fmt $use.Dwm3d),
        (Fmt (Get-Cpu $obsState)), (Fmt-If 'obs' $st.ObsVideo), (Fmt-If 'obs' $st.Obs3d), (Fmt-If 'parsec' $st.ParsecVideo),
        (Fmt-If 'sunshine' $st.SunshineVideo), (Fmt-If 'ndi' $st.NdiVideo), (Get-DisplayMode),
        [datetime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', $inv)
    ) -join ','
    Add-Content -LiteralPath $Out -Value $row -Encoding utf8
}

# Warm up counter reads and PowerShell JIT before signalling -Ready
Set-Content -LiteralPath $Out -Value $header -Encoding utf8
$script:prev = Read-Gpu
$gameState.P = $me; $ndiState.P = $me; $obsState.P = $me
for ($i = 0; $i -lt 10; $i++) { Start-Sleep -Milliseconds 150; Add-Sample $life.Elapsed }
$gameState.P = $null; $gameState.LastCpu = $null; $ndiState.LastCpu = $null; $obsState.LastCpu = $null
$obsState.P = Find-One 'obs64'
[void](Get-Cpu $obsState)
Set-Content -LiteralPath $Out -Value $header -Encoding utf8
$ndiState.P = Find-One $Ndi
[void](Get-Cpu $ndiState)
if ($Ready) { Set-Content -LiteralPath $Ready -Value 'ready' -Encoding utf8 }

$ndiLook = $life.Elapsed
$found = $null
while ($life.Elapsed.TotalSeconds -lt $MaxSec) {
    if ($StopFile -and (Test-Path -LiteralPath $StopFile)) { break }
    if (-not $gameState.P) {
        $gameState.P = Find-One $Game
        if ($gameState.P) { [void](Get-Cpu $gameState); $found = $life.Elapsed; $script:prev = Read-Gpu }
        Start-Sleep -Milliseconds 500
        continue
    }
    Start-Sleep -Milliseconds $IntervalMs
    $exited = $true; try { $exited = $gameState.P.HasExited } catch {}
    if ($exited) { break }
    if (($life.Elapsed - $ndiLook).TotalSeconds -ge 10) {
        $ndiLook = $life.Elapsed
        $script:pids = Get-StreamerPids
        if (-not $ndiState.P) { $ndiState.P = Find-One $Ndi; [void](Get-Cpu $ndiState) }
        if (-not $obsState.P) { $obsState.P = Find-One 'obs64'; [void](Get-Cpu $obsState) }
    }
    Add-Sample $found
}
