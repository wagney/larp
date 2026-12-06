<#
  WindowSwitch.ps1 - the harness borderless switch with UTC millisecond timestamps
  (Porto tasks M17 and M26; adapted from moesuito-dev/victory-native tools/measure/WindowSwitch.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Dot-sourced by auto-run.ps1 and test-harness.ps1. Finds the larp process window, applies the
  borderless switch unless -Windowed is requested, and writes UTC millisecond events to stdout
  and <log>.switch.csv.
#>

if (-not ('PortoWindowSwitch.U' -as [type])) {
    Add-Type -Namespace PortoWindowSwitch -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
[DllImport("user32.dll", EntryPoint="GetWindowLongPtrW")] public static extern IntPtr GetWindowLongPtr(IntPtr h, int index);
[DllImport("user32.dll", EntryPoint="SetWindowLongPtrW")] public static extern IntPtr SetWindowLongPtr(IntPtr h, int index, IntPtr value);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint flags);
[DllImport("user32.dll")] public static extern IntPtr MonitorFromWindow(IntPtr h, uint flags);
[DllImport("user32.dll")] public static extern bool GetMonitorInfo(IntPtr mon, ref MONITORINFO info);
public struct MONITORINFO { public int Size; public RECT Monitor; public RECT Work; public uint Flags; }
public struct RECT { public int Left, Top, Right, Bottom; }
'@
}

function Format-WindowStamp([datetime]$At) {
    $At.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ss.fffZ', [cultureinfo]::InvariantCulture)
}

function New-WindowEvent([string]$Event, [string]$Detail = '', $At = $null) {
    [pscustomobject]@{ At = $(if ($At) { [datetime]$At } else { [DateTime]::UtcNow }); Event = $Event; Detail = $Detail }
}

function Get-SwitchEventPath([string]$LogPath) {
    [System.IO.Path]::ChangeExtension($LogPath, '.switch.csv')
}

function Write-WindowEvents([object[]]$Events, [string]$EventFile = '') {
    foreach ($e in $Events) {
        Write-Host ("WINDOW {0} {1}{2}" -f (Format-WindowStamp $e.At), $e.Event, $(if ($e.Detail) { " $($e.Detail)" } else { '' }))
    }
    if (-not $EventFile -or -not $Events.Count) { return }
    try {
        $lines = foreach ($e in $Events) { '{0},{1},"{2}"' -f (Format-WindowStamp $e.At), $e.Event, ($e.Detail -replace '"', "'") }
        if (-not (Test-Path -LiteralPath $EventFile)) { Set-Content -LiteralPath $EventFile -Value 'utc,event,detail' -Encoding utf8 }
        Add-Content -LiteralPath $EventFile -Value $lines -Encoding utf8
    } catch { Write-Host "WARNING: could not write window events to ${EventFile}: $_" }
}

function Format-WindowRect($r) {
    if ($null -eq $r) { '' } else { '{0},{1},{2},{3}' -f $r.Left, $r.Top, $r.Right, $r.Bottom }
}

function New-WindowApi {
    [pscustomobject]@{
        Sleep      = { param([int]$Ms) Start-Sleep -Milliseconds $Ms }
        Monitor    = { param([IntPtr]$h)
            $mi = New-Object PortoWindowSwitch.U+MONITORINFO
            $mi.Size = [System.Runtime.InteropServices.Marshal]::SizeOf([type][PortoWindowSwitch.U+MONITORINFO])
            $mon = [PortoWindowSwitch.U]::MonitorFromWindow($h, 2)
            if ([PortoWindowSwitch.U]::GetMonitorInfo($mon, [ref]$mi)) { $mi.Monitor } else { $null } }
        ShowWindow = { param([IntPtr]$h, [int]$cmd) [void][PortoWindowSwitch.U]::ShowWindow($h, $cmd) }
        GetStyle   = { param([IntPtr]$h) [PortoWindowSwitch.U]::GetWindowLongPtr($h, -16).ToInt64() }
        SetStyle   = { param([IntPtr]$h, [long]$style) [void][PortoWindowSwitch.U]::SetWindowLongPtr($h, -16, [IntPtr]$style) }
        SetPos     = { param([IntPtr]$h, [int]$x, [int]$y, [int]$w, [int]$hh, [uint32]$flags) [void][PortoWindowSwitch.U]::SetWindowPos($h, [IntPtr]::Zero, $x, $y, $w, $hh, $flags) }
        Client     = { param([IntPtr]$h)
            $r = New-Object PortoWindowSwitch.U+RECT
            if ([PortoWindowSwitch.U]::GetClientRect($h, [ref]$r)) { '{0}x{1}' -f ($r.Right - $r.Left), ($r.Bottom - $r.Top) } else { '?' } }
    }
}

function Initialize-WindowSwitch {
    [void][PortoWindowSwitch.U]::SetProcessDPIAware()
}

# Wait for the first larp process (or -ProcessName) with a non-zero MainWindowHandle, polling once per second.
function Wait-GameWindow([int]$Tries = 120, [string]$ProcessName = 'larp') {
    for ($i = 0; $i -lt $Tries; $i++) {
        $p = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
        if ($p) { return [pscustomobject]@{ Process = $p; At = [DateTime]::UtcNow } }
        Start-Sleep -Seconds 1
    }
    return $null
}

function Invoke-WindowSwitch {
    param(
        [Parameter(Mandatory)][IntPtr]$Window,
        [switch]$Windowed,
        [switch]$KeepWait,
        [int]$WaitMs = 2000,
        [string]$StartEvent = 'detected',
        [string]$StartDetail = '',
        $DetectedAt = $null,
        [string]$EventFile = '',
        $Api = $null
    )
    if (-not $Api) { $Api = New-WindowApi }
    $events = New-Object System.Collections.Generic.List[object]
    if ($DetectedAt) {
        $detail = if ($StartDetail) { $StartDetail } elseif ($Windowed -and $KeepWait) { "windowed, the $([int]($WaitMs / 1000)) s wait kept" }
            elseif ($Windowed) { 'windowed' } else { 'borderless switch in 2 s' }
        $events.Add((New-WindowEvent $StartEvent $detail $DetectedAt))
    }
    $result = [pscustomobject]@{ Mode = 'windowed'; Monitor = ''; Events = $events }
    if ($Windowed -and $KeepWait) {
        $result.Mode = 'windowed-wait'
        try { & $Api.Sleep $WaitMs; $result.Monitor = Format-WindowRect (& $Api.Monitor $Window) } catch { }
        $events.Add((New-WindowEvent 'wait-end' 'no window call'))
        Write-WindowEvents $events.ToArray() $EventFile
        return $result
    }
    if ($Windowed) {
        try { $result.Monitor = Format-WindowRect (& $Api.Monitor $Window) } catch { }
        Write-WindowEvents $events.ToArray() $EventFile
        return $result
    }
    $result.Mode = 'borderless-failed'
    try {
        & $Api.Sleep $WaitMs
        $m = & $Api.Monitor $Window
        if ($m) {
            $result.Monitor = Format-WindowRect $m
            & $Api.ShowWindow $Window 9
            $style = [long](& $Api.GetStyle $Window)
            # Clear WS_CAPTION (0xC00000), WS_THICKFRAME (0x40000), WS_MINIMIZEBOX, WS_MAXIMIZEBOX, WS_SYSMENU; set WS_POPUP
            $style = ($style -band (-bnot 0x00CF0000L)) -bor 0x80000000L
            $mw = $m.Right - $m.Left; $mh = $m.Bottom - $m.Top
            $events.Add((New-WindowEvent 'style-before' ("client {0}; style 0x{1:X}" -f (& $Api.Client $Window), $style)))
            & $Api.SetStyle $Window $style
            $events.Add((New-WindowEvent 'style-after'))
            $events.Add((New-WindowEvent 'pos-before' ("{0}x{1} at {2},{3}" -f $mw, $mh, $m.Left, $m.Top)))
            # SWP_FRAMECHANGED (0x20) | SWP_SHOWWINDOW (0x40) | SWP_NOZORDER (0x4)
            & $Api.SetPos $Window $m.Left $m.Top $mw $mh 0x64
            $events.Add((New-WindowEvent 'pos-after'))
            Write-Host "borderless fullscreen window: ${mw}x${mh}"
            $result.Mode = 'borderless'
            $events[$events.Count - 1].Detail = "client $(& $Api.Client $Window)"
        }
    } catch { Write-Host "WARNING: could not switch window to borderless: $_" }
    Write-WindowEvents $events.ToArray() $EventFile
    return $result
}

function Get-RequestedWindowMode([switch]$Windowed, [switch]$KeepWait, [int]$LateSec = 0) {
    if ($Windowed) { 'windowed' } elseif ($KeepWait) { 'windowed-wait' } elseif ($LateSec -gt 0) { 'windowed-late' } else { '' }
}
