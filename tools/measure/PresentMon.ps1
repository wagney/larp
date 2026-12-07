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

# Adds a UTC wall-clock column beside CPUStartQPC. The harness takes the QPC and UTC
# endpoints of the measurement together, so the conversion needs no clock-rate guess and
# does not change PresentMon's raw QPC column (the load ledger consumes that one).
function Add-PresentMonUtcColumn([string]$Path, [long]$QpcFrom, [long]$QpcTo, [datetime]$UtcFrom, [datetime]$UtcTo) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    $rows = @(Import-Csv -LiteralPath $Path)
    if (-not $rows.Count -or -not $rows[0].PSObject.Properties['CPUStartQPC']) { return $null }
    $UtcFrom = $UtcFrom.ToUniversalTime(); $UtcTo = $UtcTo.ToUniversalTime()
    $qSpan = $QpcTo - $QpcFrom
    $utcSpan = ($UtcTo - $UtcFrom).Ticks
    if ($qSpan -le 0 -or $utcSpan -lt 0) { return 'the measurement endpoints are not ordered' }
    foreach ($row in $rows) {
        $q = 0L
        $stamp = ''
        $inMeasurement = '0'
        if ([long]::TryParse($row.CPUStartQPC, [ref]$q)) {
            $ticks = $UtcFrom.Ticks + [long][Math]::Round($utcSpan * (($q - $QpcFrom) / [double]$qSpan))
            $stamp = [datetime]::new($ticks, [DateTimeKind]::Utc).ToString('yyyy-MM-ddTHH:mm:ss.fffffffZ', [cultureinfo]::InvariantCulture)
            if ($q -ge $QpcFrom -and $q -le $QpcTo) { $inMeasurement = '1' }
        }
        $row | Add-Member -NotePropertyName CPUStartDateTime -NotePropertyValue $stamp -Force
        # The exact cut, by the same endpoints the load ledger filters on: the clock
        # column truncates to whole seconds downstream, so a summarizer comparing
        # stamps alone keeps up to ~2 s of frames the measurement never ran.
        $row | Add-Member -NotePropertyName InMeasurement -NotePropertyValue $inMeasurement -Force
    }
    $out = "$Path.utc.tmp"
    $rows | Export-Csv -LiteralPath $out -Encoding utf8
    Move-Item -LiteralPath $out -Destination $Path -Force
    $null
}

function Complete-PresentMonCapture([string]$Exe, $Capture, [string]$Tmp, [string]$Log, [long]$QpcFrom = 0, [long]$QpcTo = 0, $UtcFrom = $null, $UtcTo = $null) {
    if (-not $Capture) { return $null }
    Stop-PresentMonCapture $Exe $Capture
    $problem = Get-PresentMonCaptureProblem $Tmp
    if ($QpcFrom -and $QpcTo -and $UtcFrom -and $UtcTo) {
        $timeProblem = Add-PresentMonUtcColumn $Tmp $QpcFrom $QpcTo ([datetime]$UtcFrom) ([datetime]$UtcTo)
        if ($timeProblem) { $problem = (@($problem, $timeProblem) | Where-Object { $_ }) -join '; ' }
    }
    if ($Log -and (Test-Path -LiteralPath $Tmp)) { Move-Item -LiteralPath $Tmp -Destination (Get-PresentMonPath $Log) -Force }
    if ($problem) { "PresentMon $problem" } else { $null }
}
