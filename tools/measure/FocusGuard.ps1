<#
  FocusGuard.ps1 - keeps the game window in the foreground while a run measures
  (Porto tasks M14 and M26; adapted from moesuito-dev/victory-native tools/measure/FocusGuard.ps1
  at commit de82dc152f928e74360a0283e1c709933b9efcba, GPL-3.0-or-later, Porto and victory-native
  contributors).

  Every check (called about every 2 s by auto-run.ps1): if the foreground window belongs to another
  process, or the game window is minimised, the game window is restored and brought to the front,
  logging:
    FOCUS LOST at t=<s since the guard began>s (foreground: <process name>), restored
  Counts focus-loss episodes and an upper bound on seconds lost.
#>

if (-not ('FocusGuardNative.U' -as [type])) {
    Add-Type -Namespace FocusGuardNative -Name U -MemberDefinition @'
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
[DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
'@ -ErrorAction SilentlyContinue
}

function Get-ForegroundInfo([IntPtr]$GameWindow) {
    $h = [FocusGuardNative.U]::GetForegroundWindow()
    [uint32]$fgPid = 0
    [void][FocusGuardNative.U]::GetWindowThreadProcessId($h, [ref]$fgPid)
    $name = ''
    if ($fgPid) { try { $name = (Get-Process -Id $fgPid -ErrorAction Stop).ProcessName } catch { $name = "pid $fgPid" } }
    @{ Handle = $h; Pid = [int]$fgPid; Name = $(if ($name) { $name } else { 'none' }); Iconic = [FocusGuardNative.U]::IsIconic($GameWindow) }
}

function Restore-GameWindow([IntPtr]$h) {
    [uint32]$p = 0
    $fgThread = [FocusGuardNative.U]::GetWindowThreadProcessId([FocusGuardNative.U]::GetForegroundWindow(), [ref]$p)
    $me = [FocusGuardNative.U]::GetCurrentThreadId()
    [void][FocusGuardNative.U]::AttachThreadInput($me, $fgThread, $true)
    # An ALT tap unlocks SetForegroundWindow from another process
    [FocusGuardNative.U]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [FocusGuardNative.U]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
    [void][FocusGuardNative.U]::ShowWindow($h, 9)   # SW_RESTORE
    $ok = [FocusGuardNative.U]::SetForegroundWindow($h)
    [void][FocusGuardNative.U]::AttachThreadInput($me, $fgThread, $false)
    $ok
}

function New-FocusGuard([IntPtr]$Window, [int]$GamePid, [scriptblock]$Foreground = $null, [scriptblock]$Restore = $null,
    [scriptblock]$OnRestored = $null, [scriptblock]$Clock = $null) {
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    [pscustomobject]@{
        Window = $Window; GamePid = $GamePid; Lost = 0; LostSec = 0.0; InLoss = $false; LastCheck = 0.0; FirstName = ''
        Foreground = $(if ($Foreground) { $Foreground } else { { param($w) Get-ForegroundInfo $w } })
        Restore = $(if ($Restore) { $Restore } else { { param($w) Restore-GameWindow $w } })
        OnRestored = $OnRestored
        Clock = $(if ($Clock) { $Clock } else { { $watch.Elapsed.TotalSeconds }.GetNewClosure() })
    }
}

function Step-FocusGuard($g) {
    $now = [double](& $g.Clock)
    $fg = & $g.Foreground $g.Window
    $inFront = -not $fg.Iconic -and ($fg.Handle -eq $g.Window -or ($g.GamePid -and $fg.Pid -eq $g.GamePid))
    if ($inFront) { $g.InLoss = $false; $g.LastCheck = $now; return $null }
    if (-not $g.InLoss) { $g.Lost++; $g.InLoss = $true; if (-not $g.FirstName) { $g.FirstName = $fg.Name } }
    $g.LostSec += [Math]::Max(0.0, $now - $g.LastCheck)
    $g.LastCheck = $now
    $what = if ($fg.Iconic) { "the game minimised; foreground: $($fg.Name)" } else { "foreground: $($fg.Name)" }
    $ok = $false
    try { $ok = [bool](& $g.Restore $g.Window) } catch { }
    if ($g.OnRestored) { try { & $g.OnRestored } catch { } }
    [string]::Format([cultureinfo]::InvariantCulture, 'FOCUS LOST at t={0:0.0}s ({1}), {2}', $now, $what, $(if ($ok) { 'restored' } else { 'restore asked (SetForegroundWindow refused)' }))
}

function Format-FocusGuard($g) {
    if (-not $g -or -not $g.Lost) { return '' }
    [string]::Format([cultureinfo]::InvariantCulture, 'FOCUS LOST: {0} time(s), ~{1:0} s (first foreground: {2}); the held key stopped during that time',
        $g.Lost, $g.LostSec, $g.FirstName)
}
