<#
  PresentMon.ps1 - optional PresentMon capture for auto-run.ps1
  (Porto tasks M22 and M26; adapted from moesuito-dev/victory-native tools/measure/PresentMon.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Off by default. PresentMon is not stored in the repository: pass -PresentMonExe, set
  LARP_PRESENTMON (or VICTORY_PRESENTMON), or put PresentMon*.exe on PATH. The game never runs
  elevated and this script never requests elevation.
#>

$script:PresentMonSession = "larp-harness-presentmon-$PID"

function Find-PresentMon([string]$Exe = '') {
    if ($Exe) { if (Test-Path -LiteralPath $Exe -PathType Leaf) { return (Resolve-Path -LiteralPath $Exe).Path } else { return $null } }
    if ($env:LARP_PRESENTMON -and (Test-Path -LiteralPath $env:LARP_PRESENTMON -PathType Leaf)) { return $env:LARP_PRESENTMON }
    if ($env:VICTORY_PRESENTMON -and (Test-Path -LiteralPath $env:VICTORY_PRESENTMON -PathType Leaf)) { return $env:VICTORY_PRESENTMON }
    $found = Get-Command -Name 'PresentMon*.exe' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found) { return $found.Source }
    $null
}

function Get-PresentMonArgs([int]$ProcessId, [string]$Out) {
    @('--process_id', $ProcessId, '--output_file', ('"{0}"' -f $Out), '--no_console_stats', '--qpc_time',
        '--session_name', $script:PresentMonSession, '--stop_existing_session', '--terminate_on_proc_exit')
}

function Start-PresentMonCapture([string]$Exe, [int]$ProcessId, [string]$Out, [System.Collections.Generic.List[string]]$Warnings) {
    Remove-Item -LiteralPath $Out -Force -ErrorAction SilentlyContinue
    try {
        Start-Process -FilePath $Exe -ArgumentList (Get-PresentMonArgs $ProcessId $Out) -WindowStyle Hidden -PassThru
    } catch {
        $Warnings.Add("PresentMon did not start: $_"); $null
    }
}

function Stop-PresentMonCapture([string]$Exe, $Capture) {
    if (-not $Capture) { return }
    try {
        $stop = Start-Process -FilePath $Exe -ArgumentList @('--terminate_existing_session', '--session_name', $script:PresentMonSession) `
            -WindowStyle Hidden -PassThru
        [void]$stop.WaitForExit(10000)
    } catch { }
    if (-not $Capture.WaitForExit(10000)) { Stop-Process -Id $Capture.Id -Force -ErrorAction SilentlyContinue }
}

function Get-PresentMonCaptureProblem([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return 'wrote nothing' }
    if (-not @(Import-Csv -LiteralPath $Path).Count) { return 'wrote no present' }
    $null
}

function Complete-PresentMonCapture([string]$Exe, $Capture, [string]$Tmp, [string]$Log) {
    if (-not $Capture) { return $null }
    Stop-PresentMonCapture $Exe $Capture
    $problem = Get-PresentMonCaptureProblem $Tmp
    if ($Log -and (Test-Path -LiteralPath $Tmp)) { Move-Item -LiteralPath $Tmp -Destination (Get-PresentMonPath $Log) -Force }
    if ($problem) { "PresentMon $problem" } else { $null }
}
