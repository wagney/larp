<#
  LoadLedger.ps1 - the load ledger, boot/window/PresentMon sample readers, and crash classifier
  (Porto tasks M4 and M26, ADR 0032 sections 2 and 8; adapted from moesuito-dev/victory-native
  tools/measure/LoadLedger.ps1 at commit de82dc152f928e74360a0283e1c709933b9efcba,
  GPL-3.0-or-later, Porto and victory-native contributors).

  Supports both larp logs (larp_gpu::host, --- Active LARP_* env ---, LARP_EXE, LARP_<ID>_*) and
  legacy victory-native logs so shared tooling and unit tests work across both.
#>
. (Join-Path $PSScriptRoot 'StreamCondition.ps1')
# Watchdog instruction in build 1.0.2.1 (E5: writes to address 0 after 30 s without a frame).
$script:WatchdogRva = 0x2215c35
$script:DefaultPocSymbols = @('larp_loader::hook_engine', 'victory_loader::hook_engine')
$script:TrampolineAreaLen = 64KB
$script:V2StubsMaxLen = 0x9000
$script:WaitTop = '^(ntdll|win32u)!(Nt|Zw)(WaitFor\w*|DelayExecution|RemoveIoCompletion\w*|ReplyWaitReceivePort\w*|SignalAndWaitForSingleObject|AlpcSendWaitReceivePort|UserMsgWaitForMultipleObjectsEx|UserGetMessage|UserWaitMessage|UserMessageCall)\+0x[0-9a-f]+$'

function Read-Shared([string]$path) {
    $fs = [System.IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
    try { (New-Object System.IO.StreamReader($fs)).ReadToEnd() } finally { $fs.Close() }
}

function ConvertFrom-Hex([string]$s) { [Convert]::ToUInt64(($s -replace '^0x', '' -replace '`', ''), 16) }

function Get-LogTime([string]$line) {
    if ($line -match '^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z') {
        return [datetime]::ParseExact($Matches[1].Substring(0, 23), 'yyyy-MM-ddTHH:mm:ss.fff', [cultureinfo]::InvariantCulture, 'AdjustToUniversal,AssumeUniversal')
    }
    return $null
}

function Get-LogFacts([string]$text) {
    $lines = $text -split "`r?`n"
    $f = [ordered]@{
        Exception = $null; MainImage = ''; ImageBase = [uint64]0; Hooks = @(); Areas = @(); V2Stubs = $null; Stall = $null
        DumpRef = ''; Drives = @{}; Exe = ''; Env = [ordered]@{}; GitLine = ''; CrashTime = $null; Misses = -1
        BootHold = $false; HeldStalls = @(); D3d12Runtime = ''
    }
    $inEnv = $false; $excAt = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $l = $lines[$i]
        if ($l -eq '--- Active LARP_* env ---' -or $l -eq '--- Active VICTORY_* env ---') { $inEnv = $true; continue }
        if ($inEnv) {
            if ($l -match '^((?:LARP|VICTORY)_\w+)=(.*)$') { $f.Env[$Matches[1]] = $Matches[2].Trim(); continue }
            $inEnv = $false
        }
        if ($l -match '^Git\s*:\s*(.+)$') { $f.GitLine = $Matches[1].Trim() }
        if (-not $f.D3d12Runtime -and $l -match '^d3d12 runtime\s+agility-sdk\s+\(([^)]+)\)') {
            $meta = $Matches[1]
            $sdk = if ($meta -match 'sdk_version=(\d+)') { $Matches[1] } else { '' }
            $dll = if ($meta -match 'dll_sdk=(\d+)') { $Matches[1] } elseif ($meta -match 'dll=(missing|unreadable)') { $Matches[1] } elseif ($meta -match 'status=(too_old)') { $Matches[1] } else { '' }
            $f.D3d12Runtime = if ($sdk -and $dll -and $dll -ne $sdk) { "agility-$sdk ($dll)" } elseif ($sdk) { "agility-$sdk" } else { 'agility-sdk' }
        }
        if (-not $f.MainImage -and $l -match 'image mapped base=(0x[0-9a-f]+) preferred=0x140000000 path=.*[\\/]((?:larp|victory)-image-[0-9a-f]+\.dll)') {
            $f.ImageBase = ConvertFrom-Hex $Matches[1]; $f.MainImage = $Matches[2]
        }
        if ($l -match 'virtual drive drive=(\w) root=(.+?) hides_host_drive=') { $f.Drives[$Matches[1].ToUpper()] = $Matches[2].Trim() }
        if ($l -match 'v1 hooks: installed .*hook="([^"]+)" rva=(0x[0-9a-f]+) trampoline=(0x[0-9a-f]+) stolen=(\d+)') {
            $f.Hooks += [pscustomobject]@{ Name = $Matches[1]; Rva = ConvertFrom-Hex $Matches[2]; Trampoline = ConvertFrom-Hex $Matches[3]; Stolen = [int]$Matches[4] }
        }
        if ($l -match 'v2 hooks: installed hook="([^"]+)" rva=(0x[0-9a-f]+) .*trampoline=(0x[0-9a-f]+) .*stolen=(\d+)') {
            $f.Hooks += [pscustomobject]@{ Name = $Matches[1]; Rva = ConvertFrom-Hex $Matches[2]; Trampoline = ConvertFrom-Hex $Matches[3]; Stolen = [int]$Matches[4] }
        }
        if ($l -match 'trampoline area at (0x[0-9a-f]+)') {
            $s = ConvertFrom-Hex $Matches[1]; $area = [pscustomobject]@{ Start = $s; End = $s + [uint64]$script:TrampolineAreaLen }
            if (-not ($f.Areas | Where-Object { $_.Start -eq $s })) { $f.Areas += $area }
        }
        if ($l -match 'v2 hooks: \d+ of \d+ hooks installed .*stubs at (0x[0-9a-f]+)(?: \((0x[0-9a-f]+) bytes\))?') {
            $s = ConvertFrom-Hex $Matches[1]
            $len = if ($Matches[2]) { ConvertFrom-Hex $Matches[2] } else { [uint64]$script:V2StubsMaxLen }
            $f.V2Stubs = [pscustomobject]@{ Start = $s; End = $s + $len }
        }
        if ($l -match 'shaders:?\s+from the cache and translated so far hits=\d+ misses=(\d+)') { $f.Misses = [int]$Matches[1] }
        if ($l -match 'm14 boot hold: on \(') { $f.BootHold = $true }
        if ($l -match 'boot hold: stall held ([0-9.]+) s') { $f.HeldStalls += [double]::Parse($Matches[1], [cultureinfo]::InvariantCulture) }
        if ($l -match "upload_file_minidump' \(([^)]+\.dmp)\)") { $f.DumpRef = $Matches[1] }
        if ($excAt -lt 0 -and $l -match '^(?:larp|VIctory): unhandled exception (0x[0-9a-f]+) at (\S+?)\+(0x[0-9a-f]+)(?: \((.*)\))?') {
            $excAt = $i
            $f.Exception = [pscustomobject]@{ Code = $Matches[1]; Module = $Matches[2]; Rva = ConvertFrom-Hex $Matches[3]; Detail = "$($Matches[4])"; Line = $i }
        }
        if ($excAt -lt 0 -and $l -match 'ERROR (?:larp|victory)_gpu::host::stall: (\w+): a flight has not run on the card for this long') {
            $s = [ordered]@{ Context = $Matches[1]; At = (Get-LogTime $l); Phase = ''; Lists = -1; Ms = -1.0; Target = -1; Completed = -1
                Pipeline = ''; LineEntries = -1; LineRunning = ''; LineSeen = $false; Others = '' }
            if ($l -match 'the submitting thread was (.+?), of (\d+) lists, for ([0-9.]+) ms; (pipeline library: [^;]+)') {
                $s.Phase = $Matches[1]; $s.Lists = [int]$Matches[2]; $s.Ms = [double]$Matches[3]; $s.Pipeline = $Matches[4]
            }
            for ($j = $i; $j -lt [Math]::Min($lines.Count, $i + 400); $j++) {
                if ($lines[$j] -match 'target=(\d+) completed=(\d+) ms=\d+\s*$') { $s.Target = [int64]$Matches[1]; $s.Completed = [int64]$Matches[2]; break }
            }
            for ($j = $i + 1; $j -lt [Math]::Min($lines.Count, $i + 400); $j++) {
                if ($lines[$j] -match 'host::stall: \w+: at that stall, (.*)$') {
                    $rest = $Matches[1]
                    if ($rest -match "the line of the title's submissions \((?:LARP|VICTORY)_ASYNC_SUBMIT\): (\d+) entries, .*a queue's entry being done: (\S+?),") {
                        $s.LineSeen = $true; $s.LineEntries = [int]$Matches[1]; $s.LineRunning = $Matches[2]
                    }
                    if ($rest -match 'modules of others in the process that may work on our queue: (.+)$') { $s.Others = $Matches[1].Trim() }
                    break
                }
                if ($lines[$j] -match 'host::stall: \w+: a flight has not run') { break }
            }
            $f.Stall = [pscustomobject]$s
        }
    }
    if ($excAt -ge 0) {
        for ($j = $excAt + 1; $j -lt $lines.Count; $j++) { $t = Get-LogTime $lines[$j]; if ($t) { $f.CrashTime = $t; break } }
        if (-not $f.CrashTime) { for ($j = $excAt - 1; $j -ge 0; $j--) { $t = Get-LogTime $lines[$j]; if ($t) { $f.CrashTime = $t; break } } }
    }
    if ($f.Env.Contains('LARP_EXE')) { $f.Exe = $f.Env['LARP_EXE'] }
    elseif ($f.Env.Contains('VICTORY_EXE')) { $f.Exe = $f.Env['VICTORY_EXE'] }
    [pscustomobject]$f
}

function Resolve-DumpPath($facts) {
    if (-not $facts.DumpRef) { return '' }
    if ($facts.DumpRef -match '^([A-Za-z]):[\\/](.+)$' -and $facts.Drives.ContainsKey($Matches[1].ToUpper())) {
        return [System.IO.Path]::Combine($facts.Drives[$Matches[1].ToUpper()], $Matches[2])
    }
    return $facts.DumpRef
}

function Find-Cdb([string]$given) {
    if ($given) { return $given }
    $c = Get-Command cdb.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($c) { return $c.Source }
    foreach ($root in @(${env:ProgramFiles(x86)}, $env:ProgramFiles)) {
        if (-not $root) { continue }
        $p = Join-Path $root 'Windows Kits\10\Debuggers\x64\cdb.exe'
        if (Test-Path -LiteralPath $p) { return $p }
    }
    return ''
}

function Invoke-Cdb([string]$cdb, [string]$dump, [string]$symbols, [int]$timeoutSec = 180) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $cdb
    $sym = if ($symbols) { $symbols } else { '.' }
    foreach ($a in @('-z', $dump, '-y', $sym, '-c', '.symopt+0x80000;.exr -1;~*kn 200;q')) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($timeoutSec * 1000)) { try { $p.Kill() } catch {}; return '' }
    return $out.Result + $err.Result
}

function Get-DumpThreads([string]$text) {
    $threads = New-Object System.Collections.Generic.List[object]
    $cur = $null
    foreach ($l in ($text -split "`r?`n")) {
        if ($l -match '^[ #.]\s*(\d+)\s+Id: ([0-9a-f]+)\.([0-9a-f]+) Suspend: \d+ Teb: \S+ \w+(?: "(.*)")?\s*$') {
            $cur = [pscustomobject]@{ Index = [int]$Matches[1]; Tid = $Matches[3]; Name = "$($Matches[4])"; Frames = New-Object System.Collections.Generic.List[object] }
            $threads.Add($cur); continue
        }
        if (-not $cur) { continue }
        if ($l -match '^([0-9a-f]{2,}) (?:[0-9a-f`]{17} ([0-9a-f`]{17})|\(Inline Function\) -+`-+)\s+(.+?)\s*$') {
            $cur.Frames.Add([pscustomobject]@{ Site = $Matches[3]; Ret = "$($Matches[2])" })
        }
    }
    $exc = ''
    if ($text -match 'ExceptionAddress: [0-9a-f`]+ \(([^)]+)\)') { $exc = $Matches[1] }
    [pscustomobject]@{ Threads = $threads; ExceptionAt = $exc }
}

function Get-ImageOffset([string]$site, [string]$imageModule) {
    if ($site -match ('^' + [regex]::Escape($imageModule) + '\+0x([0-9a-f]+)$')) { return [int64](ConvertFrom-Hex $Matches[1]) }
    return -1
}

function Test-IdleKeyPollStack($frames) {
    $frames.Count -ge 3 -and
        $frames[0].Site -match '^win32u!NtUserGetAsyncKeyState(?:\+0x[0-9a-f]+)?$' -and
        $frames[1].Site -match '^user32!GetAsyncKeyState(?:\+0x[0-9a-f]+)?$' -and
        $frames[2].Site -match '^(?:larp|victory)!(?:larp|victory)_hle::modules::gameinput::host::impl\$1::keys::closure\$1(?:\+0x[0-9a-f]+)?$'
}

function Test-KnownCrash($facts, $dumpThreads, [string[]]$pocSymbols, [string]$dumpNote = '') {
    $c1 = $c2 = $c3 = $false; $why1 = $why2 = $why3 = ''
    if (-not $facts.Exception) {
        return [pscustomobject]@{ Class = 'none'; Known = $false; C1 = $false; C2 = $false; C3 = $false; Reason = 'no unhandled exception in the log'; Stall = '' }
    }
    $e = $facts.Exception
    $imageModule = ($facts.MainImage -replace '\.dll$', '' -replace '-', '_')

    if (-not $facts.MainImage) { $why1 = 'the title image is not named in the log' }
    elseif ($e.Module -ne $facts.MainImage) { $why1 = "at $($e.Module)+0x{0:x}, not in the title image" -f $e.Rva }
    elseif ($e.Rva -ne $script:WatchdogRva) { $why1 = "at title+0x{0:x}, not the watchdog's +0x{1:x}" -f $e.Rva, $script:WatchdogRva }
    elseif ($e.Code -ne '0xc0000005') { $why1 = "exception $($e.Code), not an access violation" }
    elseif ($dumpThreads -and $dumpThreads.ExceptionAt -and (Get-ImageOffset ($dumpThreads.ExceptionAt -replace '\+0x0+', '+0x') $imageModule) -ne $script:WatchdogRva) {
        $why1 = "the minidump's exception is at $($dumpThreads.ExceptionAt)"
    } else { $c1 = $true; $why1 = 'watchdog +0x{0:x}' -f $script:WatchdogRva }

    $ours = New-Object System.Collections.Generic.List[string]
    $parked = 0; $keyPolls = 0; $busy = New-Object System.Collections.Generic.List[string]; $ourThreads = 0; $inFlight = 0
    if (-not $dumpThreads -or $dumpThreads.Threads.Count -eq 0) {
        $why2 = if ($dumpNote) { $dumpNote } else { 'no minidump read' }
    } else {
        $noSyms = $false
        $patterns = @($script:DefaultPocSymbols + $pocSymbols | Where-Object { $_ })
        $inArea = { param([uint64]$a) [bool]($facts.Areas | Where-Object { $a -ge $_.Start -and $a -lt $_.End }) }
        foreach ($t in $dumpThreads.Threads) {
            $hasOurs = $false; $hasTitle = $false
            for ($k = 0; $k -lt $t.Frames.Count; $k++) {
                $fr = $t.Frames[$k]
                $site = $fr.Site
                $addrs = @()
                if ($site -match '^0x([0-9a-f`]+)$') { $addrs += ConvertFrom-Hex $Matches[1] }
                if ($fr.Ret) { $addrs += ConvertFrom-Hex $fr.Ret }
                foreach ($a in $addrs) {
                    if (& $inArea $a) { $ours.Add("thread $($t.Index): 0x{0:x} in a trampoline area" -f $a) }
                }
                if ($site -match '^0x[0-9a-f`]+$' -and -not (& $inArea (ConvertFrom-Hex $site))) {
                    $a = ConvertFrom-Hex $site
                    if ($facts.V2Stubs -and $a -ge $facts.V2Stubs.Start -and $a -lt $facts.V2Stubs.End) {
                        $callee = if ($k -gt 0) { $t.Frames[$k - 1].Site } else { '' }
                        if ($callee -and (Get-ImageOffset $callee $imageModule) -ge 0) { $inFlight++ }
                        else { $ours.Add("thread $($t.Index): $site, a V2 stub not waiting on the title") }
                    } else {
                        $ours.Add("thread $($t.Index): $site, an address no module owns")
                    }
                }
                $off = Get-ImageOffset $site $imageModule
                if ($off -ge 0) {
                    $hasTitle = $true
                    foreach ($h in $facts.Hooks) { if ($off -ge $h.Rva -and $off -lt $h.Rva + $h.Stolen) { $ours.Add(("thread $($t.Index): title+0x{0:x}, the site of hook '{1}'" -f $off, $h.Name)) } }
                }
                if ($site -match '^(?:larp|victory)!') {
                    $hasOurs = $true
                    foreach ($p in $patterns) { if ($site -match $p) { $ours.Add("thread $($t.Index): $site (a PoC's code)") ; break } }
                } elseif ($site -match '^(?:larp|victory)\+0x') { $hasOurs = $true; $noSyms = $true }
            }
            if ($hasOurs -and -not $hasTitle) {
                $ourThreads++
                $top = if ($t.Frames.Count) { $t.Frames[0].Site } else { '' }
                if ($top -match $script:WaitTop) { $parked++ }
                elseif (Test-IdleKeyPollStack $t.Frames) { $keyPolls++ }
                else { $busy.Add("thread $($t.Index) $($t.Name): $top") }
            }
        }
        if ($noSyms) { $why2 = 'no symbols for larp.exe/victory.exe: a PoC''s code cannot be told apart' }
        elseif ($ours.Count) { $why2 = 'frames of ours: ' + (($ours | Select-Object -First 5) -join '; ') }
        else {
            $c2 = $true; $why2 = "$($dumpThreads.Threads.Count) threads, no frame of ours"
            if ($inFlight) { $why2 += "; but $inFlight V2 stub frames in flight (a stub waiting on the title's original): known-with-hook, a crash of the hooked arm" }
        }
    }

    $s = $facts.Stall; $stallText = ''
    if (-not $s) { $why3 = 'no stall report before the crash' }
    else {
        $stallText = [string]::Format([cultureinfo]::InvariantCulture, '{0}/{1}/{2}/{3}', $s.Target, $s.Completed, $s.Lists, $s.Ms)
        $bad = New-Object System.Collections.Generic.List[string]
        if ($s.Context -ne 'relay') { $bad.Add("the stall is the $($s.Context)'s, not the relay's") }
        if ($s.Target -lt 0 -or $s.Target -ne $s.Completed + 1) { $bad.Add("waiting on fence $($s.Target) with the card at $($s.Completed)") }
        if ($s.Lists -ne 0) { $bad.Add("a flight of $($s.Lists) lists") }
        if ($s.Phase -notmatch '^between submissions') { $bad.Add("the submitting thread was $($s.Phase)") }
        if ($s.Pipeline -notmatch 'no call running') { $bad.Add($s.Pipeline) }
        if ($s.LineSeen -and ($s.LineEntries -ne 0 -or $s.LineRunning -ne 'none')) { $bad.Add("the title's line had $($s.LineEntries) entries, entry being done $($s.LineRunning)") }
        if ($s.At -and $facts.CrashTime) {
            $since = ($facts.CrashTime - $s.At).TotalSeconds + $s.Ms / 1000
            if ($since -lt 0 -or $since -gt 60) { $bad.Add(('the stall began {0:N0} s before the crash' -f $since)) }
        }
        if ($dumpThreads -and $dumpThreads.Threads.Count) {
            if ($busy.Count) { $bad.Add('threads of ours not parked: ' + (($busy | Select-Object -First 4) -join '; ')) }
        } else { $bad.Add('our threads not checked (no minidump)') }
        if ($bad.Count) { $why3 = $bad -join '; ' }
        else {
            $c3 = $true; $why3 = "relay on fence $($s.Target), card at $($s.Completed), 0 lists, $parked of $ourThreads threads of ours parked"
            if ($keyPolls) { $why3 += ", $keyPolls in the named key-state poll" }
        }
    }

    $pattern = $c1 -and $c2 -and $c3
    $known = $pattern -and -not $inFlight
    [pscustomobject]@{
        Class = if ($known) { 'known' } elseif ($pattern) { 'known-with-hook' } else { 'new' }; Known = $known; C1 = $c1; C2 = $c2; C3 = $c3
        HookFrames = $inFlight
        Reason = "1 $(if ($c1) {'yes'} else {'NO'}): $why1 | 2 $(if ($c2) {'yes'} else {'NO'}): $why2 | 3 $(if ($c3) {'yes'} else {'NO'}): $why3"
        Stall = $stallText
    }
}

function Get-CrashClass([string]$logPath, [string]$dump = '', [string]$cdb = '', [string]$symbols = '', [string[]]$pocSymbols = @()) {
    $facts = Get-LogFacts (Read-Shared $logPath)
    $dumpThreads = $null; $note = ''
    if (-not $dump) { $dump = Resolve-DumpPath $facts }
    if ($facts.Exception) {
        $cdbExe = Find-Cdb $cdb
        if (-not $dump) { $note = 'the log names no minidump' }
        elseif (-not (Test-Path -LiteralPath $dump)) { $note = "minidump not found: $dump" }
        elseif (-not $cdbExe) { $note = 'cdb.exe not found (Debugging Tools for Windows)' }
        else {
            if (-not $symbols -and $facts.Exe) { $symbols = Split-Path -Parent $facts.Exe }
            $text = Invoke-Cdb $cdbExe $dump $symbols
            if (-not $text) { $note = 'cdb did not finish' }
            else { $dumpThreads = Get-DumpThreads $text; if ($dumpThreads.Threads.Count -eq 0) { $note = 'cdb listed no threads' } }
        }
    }
    $v = Test-KnownCrash $facts $dumpThreads $pocSymbols $note
    $v | Add-Member -NotePropertyName Log -NotePropertyValue $logPath
    $v | Add-Member -NotePropertyName Dump -NotePropertyValue $(if ($facts.Exception) { $dump } else { '' })
    $v | Add-Member -NotePropertyName CrashAt -NotePropertyValue $(if ($facts.Exception) { '{0}+0x{1:x}' -f $facts.Exception.Module, $facts.Exception.Rva } else { '' })
    $v
}

$script:LedgerColumns = @('id', 'started_utc', 'kind', 'label', 'sha', 'exe', 'switches', 'cache', 'outcome', 'phase',
    'crash_class', 'crash_at', 'class_reason', 'stall', 'config', 'log', 'dump', 'supersedes', 'note',
    'held_stalls', 'held_max_s', 'boot_to_scene_s',
    'ndi_running', 'ndi_cpu_mean', 'ndi_cpu_max', 'video_mean', 'other_compute_mean', 'other_compute_max', 'confounded',
    'boot_samples', 'sampler_cpu',
    'other_3d_mean', 'other_3d_max', 'dwm_3d_mean',
    'since_build_s',
    'condition', 'obs_running', 'obs_cpu_mean', 'obs_cpu_max', 'obs_video_mean', 'obs_3d_mean', 'parsec_running',
    'parsec_video_mean', 'sunshine_running',
    'preboot_condition', 'preboot_obs_video', 'preboot_parsec_video', 'preboot_display', 'display_end', 'confound_reason',
    'focus_lost', 'focus_lost_s',
    'validity', 'validity_note',
    'ndi_video_mean', 'ndi_band', 'preboot_ndi_video',
    'window_samples', 'window_ndi_video_mean', 'window_ndi_video_min', 'window_ndi_video_max', 'window_ndi_cpu_mean',
    'window_ndi_cpu_max', 'window_parsec_video_mean', 'window_ndi_band',
    'd3d12_runtime',
    'window_mode', 'window_monitor',
    'pm_frames', 'pm_ft_p50', 'pm_ft_p95', 'pm_ft_p99', 'pm_dropped')

function Test-TaskSwitchName($name) {
    $name -match '^(?:LARP|VICTORY)_[EMNV]\d+(?:[a-z]\d*)?_\w+$'
}

function Get-OnSwitches($envMap) {
    $on = foreach ($k in $envMap.Keys) {
        if ((Test-TaskSwitchName $k) -and $envMap[$k] -notmatch '^(|0|off|false|no)$') { "$k=$($envMap[$k])" }
    }
    (@($on) | Sort-Object) -join ';'
}

function Get-ConfigHash($envMap) {
    $parts = foreach ($k in ($envMap.Keys | Sort-Object)) {
        if ((Test-TaskSwitchName $k) -or $k -match '_(EXE|DIR|PATH|CONFIG)$') { continue }
        "$k=$($envMap[$k])"
    }
    if (-not $parts) { return '' }
    $bytes = [System.Text.Encoding]::UTF8.GetBytes(($parts -join "`n"))
    -join ([System.Security.Cryptography.SHA256]::HashData($bytes)[0..3] | ForEach-Object { $_.ToString('x2') })
}

function Get-BinarySha($facts, [string]$given) {
    if ($given) { return $given }
    if ($facts.Exe) {
        $dir = Split-Path -Leaf (Split-Path -Parent $facts.Exe)
        if ($dir -match '-([0-9a-f]{7,40})$') { return $Matches[1] }
    }
    if ($facts.GitLine -match '[@-]([0-9a-f]{7,40})$') { return $Matches[1] }
    return 'unknown'
}

function Get-SceneReached([string]$text, $facts, [int]$sceneDraws) {
    $lines = $text -split "`r?`n"
    $end = if ($facts.Exception) { $facts.Exception.Line } else { $lines.Count }
    for ($i = 0; $i -lt $end; $i++) {
        if ($lines[$i] -match '(?:larp|victory)_gpu::host: [0-9.]+ fps, .* ([0-9]+) draws/frame' -and [int]$Matches[1] -ge $sceneDraws) { return $true }
    }
    return $false
}

function Get-SceneTime([string]$text, $facts, [int]$sceneDraws) {
    $lines = $text -split "`r?`n"
    $end = if ($facts.Exception) { $facts.Exception.Line } else { $lines.Count }
    for ($i = 0; $i -lt $end; $i++) {
        if ($lines[$i] -match '(?:larp|victory)_gpu::host: [0-9.]+ fps, .* ([0-9]+) draws/frame' -and [int]$Matches[1] -ge $sceneDraws) { return (Get-LogTime $lines[$i]) }
    }
    return $null
}

function Get-HoldColumns([string]$text, $facts, [int]$sceneDraws) {
    $inv = [cultureinfo]::InvariantCulture
    $held = ''; $max = ''; $boot = ''
    if ($facts.BootHold) {
        $held = [string]@($facts.HeldStalls).Count
        $max = if (@($facts.HeldStalls).Count) { ([double](@($facts.HeldStalls) | Measure-Object -Maximum).Maximum).ToString('0.0', $inv) } else { '0' }
    }
    $first = Get-FirstTime $text
    $scene = Get-SceneTime $text $facts $sceneDraws
    if ($first -and $scene) { $boot = ($scene - $first).TotalSeconds.ToString('0.0', $inv) }
    [pscustomobject]@{ HeldStalls = $held; HeldMax = $max; BootToScene = $boot }
}

$script:ConfoundOtherCompute = 20.0
$script:ConfoundNdiCpu = 50.0
$script:ConfoundOther3d = 20.0

function ConvertTo-GpuPercent($prev, $cur) {
    $pct = @{}
    if (-not $prev -or -not $cur) { return $pct }
    foreach ($name in $cur.Keys) {
        if ($name -notmatch 'engtype_(video|compute|3d)') { continue }
        if ($prev.Contains($name)) { $pct[$name] = [System.Diagnostics.CounterSample]::Calculate($prev[$name].Sample, $cur[$name].Sample) }
    }
    $pct
}

function Get-GpuUse($pct, [int]$gamePid, [int]$selfPid, [int]$ndiPid = 0, [int]$dwmPid = 0, [int[]]$apartPids = @()) {
    $video = @{}; $compute = @{}; $byPid = @{}; $other3d = @{}; $dwm = @{}; $game = @{}
    foreach ($name in @($pct.Keys)) {
        if ($name -notmatch '^pid_(\d+)_luid_(\w+?_\w+?)_phys_(\d+)_eng_(\d+)_engtype_(.+)$') { continue }
        $procId = [int]$Matches[1]; $engine = '{0}/{1}/{2}' -f $Matches[2], $Matches[3], $Matches[4]; $type = $Matches[5]
        $v = [double]$pct[$name]
        if ($type -match '^video') { $video[$engine] = [double]$video[$engine] + $v; continue }
        $is3d = $type -match '^3d'
        if (-not $is3d -and $type -notmatch '^compute') { continue }
        if ($gamePid -and $procId -eq $gamePid) { $game[$engine] = [double]$game[$engine] + $v; continue }
        if ($procId -eq $selfPid -or $apartPids -contains $procId) { continue }
        if (-not $is3d) { $compute[$engine] = [double]$compute[$engine] + $v; $byPid[$procId] = [double]$byPid[$procId] + $v }
        elseif ($dwmPid -and $procId -eq $dwmPid) { $dwm[$engine] = [double]$dwm[$engine] + $v }
        elseif (-not ($ndiPid -and $procId -eq $ndiPid)) { $other3d[$engine] = [double]$other3d[$engine] + $v }
    }
    $most = { param($h) if ($h.Count) { [Math]::Min(100.0, [double]($h.Values | Measure-Object -Maximum).Maximum) } else { 0.0 } }
    $top = 0
    if ($byPid.Count) {
        $best = $byPid.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 1
        if ($best.Value -gt 1) { $top = $best.Key }
    }
    [pscustomobject]@{ Video = (& $most $video); OtherCompute = (& $most $compute); OtherPid = $top
        Other3d = (& $most $other3d); Dwm3d = (& $most $dwm); Game = (& $most $game) }
}

function Format-Pct($v) { if ($null -eq $v) { '' } else { ([double]$v).ToString('0.0', [cultureinfo]::InvariantCulture) } }

function Get-BootSamplePath([string]$logPath) { [System.IO.Path]::ChangeExtension($logPath, '.boot.csv') }
function Get-WindowSamplePath([string]$logPath) { [System.IO.Path]::ChangeExtension($logPath, '.window.csv') }
function Get-MemSamplePath([string]$logPath) { [System.IO.Path]::ChangeExtension($logPath, '.mem.csv') }
function Get-PresentMonPath([string]$logPath) { [System.IO.Path]::ChangeExtension($logPath, '.presentmon.csv') }

function Get-BootSample([string]$logPath, $Started = $null, $PreBoot = $null) {
    $inv = [cultureinfo]::InvariantCulture
    $r = [pscustomobject]@{ NdiRunning = ''; NdiMean = ''; NdiMax = ''; VideoMean = ''; OtherMean = ''; OtherMax = ''
        Confounded = ''; Samples = ''; SamplerCpu = ''; Other3dMean = ''; Other3dMax = ''; Dwm3dMean = ''; Blind = $false
        Condition = ''; ObsRunning = ''; ObsCpuMean = ''; ObsCpuMax = ''; ObsVideoMean = ''; Obs3dMean = ''
        ParsecRunning = ''; ParsecVideoMean = ''; SunshineRunning = ''; DisplayEnd = ''; ConfoundReason = ''; NdiVideoMean = ''
        NdiDropRun = '' }
    $path = Get-BootSamplePath $logPath
    if (-not (Test-Path -LiteralPath $path)) { return $r }
    $rows = @(Import-Csv -LiteralPath $path)
    $r.Samples = [string]$rows.Count
    if (-not $rows.Count) { return $r }
    $num = { param($v) [double]::Parse($v, $inv) }
    $fmt = { param($v) ([double]$v).ToString('0.0', $inv) }
    $ndi = @($rows | Where-Object { $_.ndi_cpu -ne '' } | ForEach-Object { & $num $_.ndi_cpu })
    $video = @($rows | Where-Object { $_.video -ne '' } | ForEach-Object { & $num $_.video })
    $other = @($rows | Where-Object { $_.other_compute -ne '' } | ForEach-Object { & $num $_.other_compute })
    $r.NdiRunning = if ($ndi.Count) { 'yes' } else { 'no' }
    $ndiMean = 0.0
    if ($ndi.Count) {
        $ndiMean = ($ndi | Measure-Object -Average).Average
        $r.NdiMean = & $fmt $ndiMean; $r.NdiMax = & $fmt ($ndi | Measure-Object -Maximum).Maximum
    }
    if ($video.Count) { $r.VideoMean = & $fmt ($video | Measure-Object -Average).Average }
    $otherMean = 0.0
    if ($other.Count) {
        $otherMean = ($other | Measure-Object -Average).Average
        $r.OtherMean = & $fmt $otherMean; $r.OtherMax = & $fmt ($other | Measure-Object -Maximum).Maximum
    }
    $other3dMean = 0.0
    if ($rows[0].PSObject.Properties['other_3d']) {
        $o3 = @($rows | Where-Object { $_.other_3d -ne '' } | ForEach-Object { & $num $_.other_3d })
        $dw = @($rows | Where-Object { $_.dwm_3d -ne '' } | ForEach-Object { & $num $_.dwm_3d })
        if ($o3.Count) {
            $other3dMean = ($o3 | Measure-Object -Average).Average
            $r.Other3dMean = & $fmt $other3dMean; $r.Other3dMax = & $fmt ($o3 | Measure-Object -Maximum).Maximum
        }
        if ($dw.Count) { $r.Dwm3dMean = & $fmt ($dw | Measure-Object -Average).Average }
    }
    $alive = if ($rows[0].PSObject.Properties['game_gpu']) {
        @($rows | Where-Object { $_.game_gpu -ne '' -and (& $num $_.game_gpu) -gt 0 }).Count -gt 0
    } else {
        @($video + $other | Where-Object { $_ -gt 0 }).Count -gt 0
    }
    $r.Blind = -not $alive
    $col = { param($name) @($rows | Where-Object { $_.PSObject.Properties[$name] -and $_.$name -ne '' } | ForEach-Object { & $num $_.$name }) }
    $mean = { param($a) if (@($a).Count) { [double](@($a) | Measure-Object -Average).Average } else { 0.0 } }
    $obsCpuMean = 0.0; $obs3dMean = 0.0
    $pre = if ($PreBoot -and $PreBoot.PSObject.Properties['Sample'] -and $PreBoot.Sample) { $PreBoot.Sample } else { $null }
    $any = { param($a, [double]$floor) @(@($a) | Where-Object { $_ -ge $floor }).Count -gt 0 }
    $preOn = { param($name, [double]$floor) $pre -and $pre.PSObject.Properties[$name] -and $null -ne $pre.$name -and [double]$pre.$name -ge $floor }
    if ($rows[0].PSObject.Properties['obs_video']) {
        $obsVideo = & $col 'obs_video'; $obsCpu = & $col 'obs_cpu'; $obs3d = & $col 'obs_3d'
        $parsecVideo = & $col 'parsec_video'; $sunVideo = & $col 'sunshine_video'; $ndiVideo = & $col 'ndi_video'
        $r.ObsRunning = if ($obsVideo.Count -or $obsCpu.Count) { 'yes' } else { 'no' }
        $r.ParsecRunning = if ($parsecVideo.Count) { 'yes' } else { 'no' }
        $r.SunshineRunning = if ($sunVideo.Count) { 'yes' } else { 'no' }
        if ($obsCpu.Count) { $obsCpuMean = & $mean $obsCpu; $r.ObsCpuMean = & $fmt $obsCpuMean; $r.ObsCpuMax = & $fmt ($obsCpu | Measure-Object -Maximum).Maximum }
        if ($obsVideo.Count) { $r.ObsVideoMean = & $fmt (& $mean $obsVideo) }
        if ($obs3d.Count) { $obs3dMean = & $mean $obs3d; $r.Obs3dMean = & $fmt $obs3dMean }
        if ($parsecVideo.Count) { $r.ParsecVideoMean = & $fmt (& $mean $parsecVideo) }
        if ($ndiVideo.Count) {
            $r.NdiVideoMean = & $fmt (& $mean $ndiVideo)
            $run = 0; $longest = 0
            foreach ($v in $ndiVideo) { if ($v -lt $script:StreamFloors.ndi) { $run++; if ($run -gt $longest) { $longest = $run } } else { $run = 0 } }
            $r.NdiDropRun = [string]$longest
        }
        $obsOn = (& $preOn 'ObsVideo' $script:StreamFloors.obs) -or (& $any $obsVideo $script:StreamFloors.obs)
        $parsecOn = (& $preOn 'ParsecVideo' $script:StreamFloors.parsec) -or (& $any $parsecVideo $script:StreamFloors.parsec)
        $sunOn = (& $preOn 'SunshineVideo' $script:StreamFloors.sunshine) -or (& $any $sunVideo $script:StreamFloors.sunshine)
        $ndiOn = (& $preOn 'NdiVideo' $script:StreamFloors.ndi) -or (& $any $ndiVideo $script:StreamFloors.ndi)
        $r.Condition = (Get-ConditionOn $obsOn $parsecOn $sunOn $ndiOn).Condition
        $shown = @($rows | Where-Object { $_.PSObject.Properties['display'] -and $_.display } | ForEach-Object { $_.display })
        if ($shown.Count) { $r.DisplayEnd = $shown[-1] }
        if ($r.Condition -in $script:ParsecConditions -and $shown -contains $script:NativeDisplay) { $r.Condition = 'off-condition' }
    } elseif ($Started -and ([datetime]$Started).ToUniversalTime() -ge $script:ObsParsecSince) {
        $r.Condition = 'off-condition'
    } else {
        $r.Condition = if ($ndi.Count) { 'stream-ndi' } else { 'clean' }
    }
    if ($r.Blind) { $r.Condition = '' }
    $why = @()
    if ($otherMean -gt $script:ConfoundOtherCompute) { $why += 'other_compute' }
    if ($other3dMean -gt $script:ConfoundOther3d) { $why += 'other_3d' }
    if ($ndiMean -gt $script:ConfoundNdiCpu) { $why += 'ndi_cpu' }
    if ($obsCpuMean -gt $script:ConfoundObsCpu) { $why += 'obs_cpu' }
    if ($obs3dMean -gt $script:ConfoundObs3d) { $why += 'obs_3d' }
    $r.Confounded = if ($r.Blind) { 'blind' } elseif ($why.Count) { 'yes' } else { 'no' }
    if (-not $r.Blind) { $r.ConfoundReason = $why -join ';' }
    $first = $rows[0]; $last = $rows[-1]
    $span = (& $num $last.wall_ms) - (& $num $first.wall_ms)
    if ($span -gt 0) { $r.SamplerCpu = & $fmt (100.0 * ((& $num $last.sampler_ms) - (& $num $first.sampler_ms)) / $span) }
    $r
}

function Get-WindowSample([string]$logPath, $From = $null, $To = $null, [string]$Condition = '', $Started = $null) {
    $inv = [cultureinfo]::InvariantCulture
    $r = [pscustomobject]@{ Samples = ''; NdiVideoMean = ''; NdiVideoMin = ''; NdiVideoMax = ''; NdiCpuMean = ''; NdiCpuMax = ''
        ParsecVideoMean = ''; Band = '' }
    $path = Get-WindowSamplePath $logPath
    if (-not $From -or -not $To -or -not (Test-Path -LiteralPath $path)) { return $r }
    $from = ([datetime]$From).ToUniversalTime(); $to = ([datetime]$To).ToUniversalTime()
    $all = @(Import-Csv -LiteralPath $path)
    if (-not $all.Count -or -not $all[0].PSObject.Properties['utc']) { return $r }
    $rows = @($all | Where-Object {
            $_.utc -and ($t = [datetime]::Parse($_.utc, $inv, 'AdjustToUniversal,AssumeUniversal')) -ge $from -and $t -le $to })
    $r.Samples = [string]$rows.Count
    if (-not $rows.Count) { return $r }
    $num = { param($v) [double]::Parse($v, $inv) }
    $fmt = { param($v) ([double]$v).ToString('0.0', $inv) }
    $col = { param($name) @($rows | Where-Object { $_.PSObject.Properties[$name] -and $_.$name -ne '' } | ForEach-Object { & $num $_.$name }) }
    $video = & $col 'ndi_video'; $cpu = & $col 'ndi_cpu'; $parsec = & $col 'parsec_video'
    if ($video.Count) {
        $m = ($video | Measure-Object -Average -Minimum -Maximum)
        $r.NdiVideoMean = & $fmt $m.Average; $r.NdiVideoMin = & $fmt $m.Minimum; $r.NdiVideoMax = & $fmt $m.Maximum
        if ($Condition -eq 'stream-ndi-parsec') { $r.Band = Get-NdiBand $m.Average $Condition $Started }
    }
    if ($cpu.Count) { $m = ($cpu | Measure-Object -Average -Maximum); $r.NdiCpuMean = & $fmt $m.Average; $r.NdiCpuMax = & $fmt $m.Maximum }
    if ($parsec.Count) { $r.ParsecVideoMean = & $fmt ($parsec | Measure-Object -Average).Average }
    $r
}

function Get-PresentMonSample([string]$logPath, $From = $null, $To = $null) {
    $inv = [cultureinfo]::InvariantCulture
    $r = [pscustomobject]@{ Frames = ''; P50 = ''; P95 = ''; P99 = ''; Dropped = '' }
    $path = Get-PresentMonPath $logPath
    if ($null -eq $From -or $null -eq $To -or -not (Test-Path -LiteralPath $path)) { return $r }
    $from = [long]$From; $to = [long]$To
    $all = @(Import-Csv -LiteralPath $path)
    if (-not $all.Count -or -not $all[0].PSObject.Properties['CPUStartQPC'] -or -not $all[0].PSObject.Properties['MsBetweenPresents']) { return $r }
    $rows = @($all | Where-Object { $_.CPUStartQPC -match '^\d+$' -and ($t = [long]$_.CPUStartQPC) -ge $from -and $t -le $to })
    $r.Frames = [string]$rows.Count
    if (-not $rows.Count) { return $r }
    $ms = @($rows | Where-Object { $_.MsBetweenPresents -and $_.MsBetweenPresents -ne 'NA' } | ForEach-Object { [double]::Parse($_.MsBetweenPresents, $inv) } | Sort-Object)
    if ($ms.Count) {
        $rank = { param($p) $ms[[Math]::Max(0, [int][Math]::Ceiling($p * $ms.Count) - 1)].ToString('0.0', $inv) }
        $r.P50 = & $rank 0.50; $r.P95 = & $rank 0.95; $r.P99 = & $rank 0.99
    }
    if ($rows[0].PSObject.Properties['MsUntilDisplayed']) { $r.Dropped = [string]@($rows | Where-Object { $_.MsUntilDisplayed -eq 'NA' }).Count }
    $r
}

function Get-NewestRows($rows) {
    $rows = @($rows)
    $byId = @{}; foreach ($r in $rows) { $byId["$($r.id)"] = $r }
    $last = [ordered]@{}
    foreach ($r in $rows) { $last[(Get-LoadRoot $rows $r $byId)] = $r }
    @($last.Values)
}

function Get-BootReport($rows) {
    $inv = [cultureinfo]::InvariantCulture
    $items = foreach ($r in @($rows)) {
        if (-not $r.PSObject.Properties['boot_to_scene_s'] -or "$($r.boot_to_scene_s)" -eq '') { continue }
        $fast = "$($r.note)" -match 'fast preset: -Fast'
        $cache = if ("$($r.cache)") { "$($r.cache)" } else { 'unknown' }
        [pscustomobject]@{ Group = $(if ($fast) { 'fast (skip-Bink)' } else { "control ($cache)" })
            Seconds = [double]::Parse("$($r.boot_to_scene_s)", $inv) }
    }
    $items | Group-Object Group | ForEach-Object {
        $vals = @($_.Group.Seconds | Sort-Object)
        $n = $vals.Count
        $p50 = $vals[[Math]::Max(0, [int][Math]::Ceiling(0.5 * $n) - 1)]
        [pscustomobject]@{ Group = $_.Name; Loads = $n
            BootP50 = $p50.ToString('0.0', $inv); BootMin = $vals[0].ToString('0.0', $inv)
            BootMax = $vals[-1].ToString('0.0', $inv) }
    }
}

function Get-LoadRoot($rows, $row, $byId = $null) {
    if (-not $byId) { $byId = @{}; foreach ($r in @($rows)) { $byId["$($r.id)"] = $r } }
    $seen = 0
    while ("$($row.supersedes)" -and $byId.ContainsKey("$($row.supersedes)") -and $seen -lt 100) { $row = $byId["$($row.supersedes)"]; $seen++ }
    if ("$($row.supersedes)") { "$($row.supersedes)" } else { "$($row.id)" }
}

function Get-WindowMode($r) {
    if ($r.PSObject.Properties['window_mode'] -and "$($r.window_mode)" -ne '') { "$($r.window_mode)" } else { 'not recorded' }
}

function Get-LoadCounts($rows, [string]$Switches = '') {
    $inv = [cultureinfo]::InvariantCulture
    $groups = [ordered]@{}
    foreach ($r in (Get-CountedLoads $rows $Switches)) {
        $cond = Get-RowCondition $r
        $rt = if ($r.PSObject.Properties['d3d12_runtime']) { "$($r.d3d12_runtime)" } else { '' }
        if ($rt) { $cond += ", $rt" }
        if ($r.PSObject.Properties['ndi_band'] -and "$($r.ndi_band)" -in @('below', 'above', 'dropped')) { $cond += ', NDI video outside the band' }
        if ("$($r.confounded)" -eq 'yes') { $cond += ', confounded' }
        elseif ("$($r.confounded)" -eq 'blind') { $cond += ', GPU counters blind' }
        $win = Get-WindowMode $r
        $key = "$cond`n$win"
        if (-not $groups.Contains($key)) {
            $groups[$key] = [pscustomobject]@{ Condition = $cond; Window = $win; Loads = 0; Crashes = 0; Averted = 0; Sum = 0
                Counts = $(if ($cond -in $script:Conditions) { 'yes' } else { 'no' }) }
        }
        $g = $groups[$key]; $g.Loads++
        if ($r.outcome -eq 'crashed') { $g.Crashes++ }
        elseif ("$($r.held_max_s)" -ne '' -and [double]::Parse($r.held_max_s, $inv) -ge 30) { $g.Averted++ }
        $g.Sum = $g.Crashes + $g.Averted
    }
    @($groups.Values)
}

function Get-CountedLoads($rows, [string]$Switches = '') {
    @(Get-NewestRows $rows | Where-Object {
            $_.phase -eq 'load' -and $_.outcome -in @('loaded', 'crashed') -and ($Switches -eq '*' -or "$($_.switches)" -eq $Switches) })
}

function Get-RowCondition($r) {
    $inv = [cultureinfo]::InvariantCulture
    if ($r.PSObject.Properties['condition'] -and "$($r.condition)" -ne '') { return "$($r.condition)" }
    if ("$($r.confounded)" -eq 'blind') { return 'not sampled' }
    if ("$($r.ndi_running)" -in @('yes', 'no') -and "$($r.started_utc)" -and
        [datetime]::Parse($r.started_utc, $inv, 'AdjustToUniversal,AssumeUniversal') -ge $script:ObsParsecSince) { return 'off-condition' }
    switch ("$($r.ndi_running)") { 'yes' { 'stream-ndi' } 'no' { 'clean' } default { 'not sampled' } }
}

function Get-SetApart($rows, [string]$Switches = '') {
    $tally = [ordered]@{}
    $add = { param($k) $tally[$k] = 1 + [int]$tally[$k] }
    foreach ($r in (Get-CountedLoads $rows $Switches)) {
        $cond = Get-RowCondition $r
        $rt = if ($r.PSObject.Properties['d3d12_runtime']) { "$($r.d3d12_runtime)" } else { '' }
        if ($rt) { & $add "d3d12: $rt" }
        if ("$($r.confounded)" -eq 'blind') { & $add 'GPU counters blind (no sample)' }
        elseif ($cond -eq 'not sampled') { & $add 'not sampled' }
        if ($cond -eq 'off-condition') { & $add 'off-condition' }
        if ($r.PSObject.Properties['ndi_band'] -and "$($r.ndi_band)" -in @('below', 'above')) { & $add "NDI video $($r.ndi_band) the band" }
        elseif ($r.PSObject.Properties['ndi_band'] -and "$($r.ndi_band)" -eq 'dropped') { & $add 'NDI capture dropped in the boot' }
        if ("$($r.confounded)" -eq 'yes') {
            $why = if ($r.PSObject.Properties['confound_reason']) { "$($r.confound_reason)" } else { '' }
            if ($why) { foreach ($w in ($why -split ';')) { & $add "confounded: $w" } } else { & $add 'confounded, rule not recorded' }
        }
    }
    @($tally.Keys | ForEach-Object { [pscustomobject]@{ SetApart = $_; Loads = $tally[$_] } })
}

function Get-FirstTime([string]$text) {
    foreach ($l in ($text -split "`r?`n" | Select-Object -First 400)) { $t = Get-LogTime $l; if ($t) { return $t } }
    return $null
}

function Format-Field([string]$s) { ($s -replace "`r?`n", ' / ').Trim() }

function New-LedgerRow {
    param(
        [Parameter(Mandatory)][string]$LogPath,
        [string]$Kind = 'other', [string]$Label = '', [string]$Sha = '',
        [string]$Outcome = '', [string]$Phase = '', [string]$Cache = '', [string]$Note = '',
        [switch]$ExitedEarly, [int]$SceneDraws = 300, [datetime]$Started = [datetime]::MinValue, [string]$Supersedes = '',
        [string]$SinceBuild = '',
        $PreBoot = $null,
        [string]$FocusLost = '', [string]$FocusLostSec = '',
        $WindowFrom = $null, $WindowTo = $null,
        $WindowQpcFrom = $null, $WindowQpcTo = $null,
        [string]$WindowMode = '', [string]$WindowMonitor = ''
    )
    $text = Read-Shared $LogPath
    $facts = Get-LogFacts $text
    $reached = Get-SceneReached $text $facts $SceneDraws
    $crashed = [bool]$facts.Exception -or $ExitedEarly
    if (-not $Outcome) { $Outcome = if ($crashed) { 'crashed' } elseif ($reached) { 'loaded' } else { 'failed' } }
    if (-not $Phase -and $Outcome -eq 'crashed') { $Phase = if ($reached) { 'run' } else { 'load' } }
    elseif (-not $Phase -and $Outcome -eq 'loaded') { $Phase = 'load' }
    if (-not $Cache) { $Cache = if ($facts.Misses -gt 20) { 'cold' } elseif ($facts.Misses -ge 0) { 'warm' } else { 'unknown' } }
    $class = ''; $reason = ''; $at = ''; $stall = ''; $dump = ''
    if ($Outcome -eq 'crashed') {
        if ($facts.Exception) {
            $v = Get-CrashClass $LogPath
            $class = $v.Class; $reason = $v.Reason; $at = $v.CrashAt; $stall = $v.Stall; $dump = $v.Dump
        } else {
            $class = 'new'; $reason = 'the game exited with no unhandled exception in the log'
        }
    }
    if ($Started -eq [datetime]::MinValue) { $t = Get-FirstTime $text; $Started = if ($t) { $t } else { (Get-Item -LiteralPath $LogPath).CreationTimeUtc } }
    $hold = Get-HoldColumns $text $facts $SceneDraws
    $boot = Get-BootSample $LogPath $Started $PreBoot
    $window = Get-WindowSample $LogPath $WindowFrom $WindowTo $boot.Condition $Started
    $pm = Get-PresentMonSample $LogPath $WindowQpcFrom $WindowQpcTo
    if ($boot.Blind) { $Note = (@($Note, 'GPU counters blind: the game showed 0 % on its own engines through the boot, so the row is no sample') | Where-Object { $_ }) -join ' / ' }
    $logName = [System.IO.Path]::GetFileNameWithoutExtension($LogPath)
    $id = '{0}-{1}' -f $Started.ToUniversalTime().ToString('yyyyMMddTHHmmssZ', [cultureinfo]::InvariantCulture), $logName
    if ($Supersedes) { $id = '{0}-r{1}' -f $Supersedes, (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmss', [cultureinfo]::InvariantCulture) }
    [pscustomobject][ordered]@{
        id = $id; started_utc = $Started.ToUniversalTime().ToString('o', [cultureinfo]::InvariantCulture); kind = $Kind; label = $Label
        sha = (Get-BinarySha $facts $Sha); exe = $(if ($facts.Exe) { Split-Path -Leaf $facts.Exe } else { '' })
        switches = (Get-OnSwitches $facts.Env); cache = $Cache; outcome = $Outcome; phase = $Phase
        crash_class = $class; crash_at = $at; class_reason = (Format-Field $reason); stall = $stall
        config = (Get-ConfigHash $facts.Env); log = $LogPath; dump = $dump; supersedes = $Supersedes; note = (Format-Field $Note)
        held_stalls = $hold.HeldStalls; held_max_s = $hold.HeldMax; boot_to_scene_s = $hold.BootToScene
        ndi_running = $boot.NdiRunning; ndi_cpu_mean = $boot.NdiMean; ndi_cpu_max = $boot.NdiMax; video_mean = $boot.VideoMean
        other_compute_mean = $boot.OtherMean; other_compute_max = $boot.OtherMax; confounded = $boot.Confounded
        boot_samples = $boot.Samples; sampler_cpu = $boot.SamplerCpu
        other_3d_mean = $boot.Other3dMean; other_3d_max = $boot.Other3dMax; dwm_3d_mean = $boot.Dwm3dMean
        since_build_s = $SinceBuild
        condition = $boot.Condition; obs_running = $boot.ObsRunning; obs_cpu_mean = $boot.ObsCpuMean; obs_cpu_max = $boot.ObsCpuMax
        obs_video_mean = $boot.ObsVideoMean; obs_3d_mean = $boot.Obs3dMean; parsec_running = $boot.ParsecRunning
        parsec_video_mean = $boot.ParsecVideoMean; sunshine_running = $boot.SunshineRunning
        preboot_condition = $(if ($PreBoot) { "$($PreBoot.Condition)" + $(if (-not $PreBoot.Ok) { ' (failed)' } else { '' }) } else { '' })
        preboot_obs_video = $(if ($PreBoot -and $PreBoot.Sample) { Format-Pct $PreBoot.Sample.ObsVideo } else { '' })
        preboot_parsec_video = $(if ($PreBoot -and $PreBoot.Sample) { Format-Pct $PreBoot.Sample.ParsecVideo } else { '' })
        preboot_display = $(if ($PreBoot -and $PreBoot.Sample) { "$($PreBoot.Sample.Display)" } else { '' })
        display_end = $boot.DisplayEnd; confound_reason = $boot.ConfoundReason
        focus_lost = $FocusLost; focus_lost_s = $FocusLostSec
        validity = ''; validity_note = ''
        ndi_video_mean = $boot.NdiVideoMean; ndi_band = (Get-NdiBand $boot.NdiVideoMean $boot.Condition $Started $boot.NdiDropRun)
        preboot_ndi_video = $(if ($PreBoot -and $PreBoot.Sample) { Format-Pct $PreBoot.Sample.NdiVideo } else { '' })
        window_samples = $window.Samples; window_ndi_video_mean = $window.NdiVideoMean; window_ndi_video_min = $window.NdiVideoMin
        window_ndi_video_max = $window.NdiVideoMax; window_ndi_cpu_mean = $window.NdiCpuMean; window_ndi_cpu_max = $window.NdiCpuMax
        window_parsec_video_mean = $window.ParsecVideoMean; window_ndi_band = $window.Band
        d3d12_runtime = $facts.D3d12Runtime
        window_mode = $WindowMode; window_monitor = $WindowMonitor
        pm_frames = $pm.Frames; pm_ft_p50 = $pm.P50; pm_ft_p95 = $pm.P95; pm_ft_p99 = $pm.P99; pm_dropped = $pm.Dropped
    }
}

function Update-LedgerHeader([string]$path, [string]$header) {
    $all = [System.IO.File]::ReadAllLines($path)
    if ($all.Count -eq 0 -or $all[0] -eq $header) { return }
    if (-not $header.StartsWith($all[0] + ',')) { throw "the ledger $path has another header; start a new ledger file" }
    $all[0] = $header
    [System.IO.File]::WriteAllLines($path, $all, (New-Object System.Text.UTF8Encoding($false)))
}

function Add-LedgerRow([string]$path, $row) {
    $lines = @($row | Select-Object $script:LedgerColumns | ConvertTo-Csv -UseQuotes Always)
    $dir = Split-Path -Parent $path
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    for ($try = 0; ; $try++) {
        try {
            if (-not (Test-Path -LiteralPath $path)) { Set-Content -LiteralPath $path -Value $lines[0] -Encoding utf8 }
            else { Update-LedgerHeader $path $lines[0] }
            Add-Content -LiteralPath $path -Value $lines[1] -Encoding utf8
            return
        } catch [System.IO.IOException] { if ($try -ge 20) { throw }; Start-Sleep -Milliseconds 250 }
    }
}

function Get-LedgerColumns { $script:LedgerColumns }

$script:checkedScenes = $null
function Get-CheckedScenes([string]$Catalogue = '') {
    if (-not $Catalogue -and $script:checkedScenes) { return $script:checkedScenes }
    $names = @('balcony', 'dense', 'driving-manual')
    try {
        $path = if ($Catalogue) { $Catalogue } else { Join-Path $PSScriptRoot 'scenes.ps1' }
        $errs = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$null, [ref]$errs)
        $h = if (-not $errs.Count) { $ast.Find({ param($a) $a -is [System.Management.Automation.Language.HashtableAst] }, $false) }
        if ($h) {
            $all = $h.SafeGetValue()
            $checked = @($all.Keys | Where-Object { $d = $all[$_]; $d -is [hashtable] -and ($d.ContainsKey('DrawMark') -or ($d.ContainsKey('Manual') -and $d.Manual)) })
            $alias = @($all.Keys | Where-Object { $d = $all[$_]; $d -is [hashtable] -and $d.ContainsKey('Alias') -and ($checked -contains $d.Alias) })
            $names = @($checked + $alias | Sort-Object -Unique)
        }
    } catch { }
    if (-not $Catalogue) { $script:checkedScenes = $names }
    $names
}

function Get-SceneRowState($row) {
    $label = "$($row.label)"
    $v = if ($row.PSObject.Properties['validity']) { "$($row.validity)" } else { '' }
    if ($label -notlike 'scene-*') { return [pscustomobject]@{ State = 'not a scene row'; Counts = $true } }
    $outcome = if ($row.PSObject.Properties['outcome']) { "$($row.outcome)" } else { '' }
    if ($outcome -ne 'loaded') { return [pscustomobject]@{ State = "not loaded ($(if ($outcome) { $outcome } else { 'no outcome' }))"; Counts = $false } }
    if ($label -like 'scene-driving-manual*' -and $v -ne 'confirmed') {
        return [pscustomobject]@{ State = $(if ($v) { $v } else { 'pending' }); Counts = $false }
    }
    $scene = $label.Substring(6) -replace '-series-x$', ''
    if (-not $v -and (Get-CheckedScenes) -contains $scene) {
        return [pscustomobject]@{ State = 'invalid (no validity on a checked scene)'; Counts = $false }
    }
    switch ($v) {
        '' { [pscustomobject]@{ State = 'no check'; Counts = $true } }
        'valid' { [pscustomobject]@{ State = 'valid'; Counts = $true } }
        'confirmed' { [pscustomobject]@{ State = 'confirmed'; Counts = $true } }
        default { [pscustomobject]@{ State = $v; Counts = $false } }
    }
}
