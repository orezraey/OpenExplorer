# Click to screen with Rune's PointerDispatch::Batched (the default) and ::Immediate: how long a
# mouse click on a row of the file list takes from its arrival to the frame that shows it, as
# Rune itself times it (RUNE_PERF interaction timing: queue_wait, update, encode, present_wait).
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File bench\pointer-dispatch.ps1
#
# Windows PowerShell 5.1. It takes the mouse: it opens Open Explorer several times, each time
# with one mode (RUNE_POINTER_DISPATCH), clicks two rows of the left pane in turn, and closes it.
# Leave the mouse and keyboard alone while it runs. The modes take turns (B I I B B I ...), so a
# slower minute of the machine weighs on both. Rune sends each click's timing to a small
# collector this script runs on 127.0.0.1 (OTLP/HTTP JSON, as an OpenTelemetry collector takes).

param(
    [string] $OpenExplorer = (Join-Path $PSScriptRoot '..\target\release\openexplorer.exe'),
    # Openings of the app, half in each mode.
    [int] $Sessions = 6,
    # Clicks per opening.
    [int] $Clicks = 40,
    # A local folder with a few rows (two are clicked in turn).
    [string] $Folder = 'C:\Windows\Web',
    [int] $Port = 27686,
    # With an app built with Rune's frame log (cargo build --release -p openexplorer --features
    # rune/frame-profile --target-dir target\frame-profile): each click is also timed to the
    # present of the first frame that starts after it, from RUNE_FRAME_LOG. Rune's own timing
    # ends Immediate's clicks at the pass that runs them, before any frame, so only this one
    # compares the two modes up to the screen.
    [switch] $Frames,
    [string] $Out = (Join-Path $PSScriptRoot ("results\pointer-dispatch-" + (Get-Date -Format 'yyyy-MM-dd_HHmm') + '.json'))
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Win {
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool attach);
    public static bool Front(IntPtr h) {
        uint me = GetCurrentThreadId(), them = GetWindowThreadProcessId(GetForegroundWindow(), IntPtr.Zero);
        bool joined = them != 0 && them != me && AttachThreadInput(me, them, true);
        BringWindowToTop(h);
        SetForegroundWindow(h);
        if (joined) AttachThreadInput(me, them, false);
        return GetForegroundWindow() == h;
    }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(int flags, int x, int y, int data, IntPtr extra);
    // A real left click at screen pixel (x, y): the system's own mouse input, as a hand's.
    public static void Click(int x, int y) { SetCursorPos(x, y); mouse_event(2, 0, 0, 0, IntPtr.Zero); mouse_event(4, 0, 0, 0, IntPtr.Zero); }
    // Now on Rune's frame-log clock: QueryPerformanceCounter in nanoseconds.
    public static long Now() { return (long)((decimal)System.Diagnostics.Stopwatch.GetTimestamp() * 1000000000m / System.Diagnostics.Stopwatch.Frequency); }
}
"@
[void][Win]::SetProcessDPIAware()
$A = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
function Prop($p, $v) { New-Object System.Windows.Automation.PropertyCondition($p, $v) }

if (-not (Test-Path $OpenExplorer)) { throw "No ${OpenExplorer}: build it with cargo build --release -p openexplorer" }
if (Get-Process -Name openexplorer -ErrorAction SilentlyContinue) { throw 'Close Open Explorer first: the script opens it itself.' }
$work = Join-Path ([IO.Path]::GetTempPath()) "oe-pointer-dispatch-$PID"
New-Item -ItemType Directory -Force $work | Out-Null

# The collector, one for the whole run: one HTTP POST per connection (Rune sends "Connection:
# close"), each body kept as a line of the file `control` names (the session running). A GET
# /quit ends it: a stopped job would wait on its blocking accept.
$Sink = {
    param($port, $control)
    $l = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, $port)
    $l.Start()
    $quit = $false
    while (-not $quit) {
        $c = $l.AcceptTcpClient()
        try {
            $st = $c.GetStream()
            $buf = New-Object System.IO.MemoryStream
            $chunk = New-Object byte[] 65536
            $head = -1; $len = 0
            while ($true) {
                $n = $st.Read($chunk, 0, $chunk.Length)
                if ($n -le 0) { break }
                $buf.Write($chunk, 0, $n)
                if ($head -lt 0) {
                    $text = [Text.Encoding]::ASCII.GetString($buf.ToArray())
                    $i = $text.IndexOf("`r`n`r`n")
                    if ($i -ge 0) {
                        $head = $i + 4
                        if ($text.StartsWith('GET /quit')) { $quit = $true }
                        if ($text.Substring(0, $i) -match '(?im)^Content-Length:\s*(\d+)') { $len = [int]$Matches[1] }
                    }
                }
                if ($head -ge 0 -and $buf.Length - $head -ge $len) { break }
            }
            if ($head -ge 0 -and -not $quit) {
                $bytes = $buf.ToArray()
                $body = [Text.Encoding]::UTF8.GetString($bytes, $head, $bytes.Length - $head)
                $file = [IO.File]::ReadAllText($control).Trim()
                [IO.File]::AppendAllText($file, ($body -replace "`r?`n", ' ') + "`n")
            }
            $ok = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nContent-Length: 0`r`nConnection: close`r`n`r`n")
            $st.Write($ok, 0, $ok.Length)
        } catch { } finally { $c.Close() }
    }
    $l.Stop()
}

function Get-Window([int] $procId, [int] $wait = 60) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $wait) {
        $win = $A::RootElement.FindFirst($Scope::Children, (Prop $A::ProcessIdProperty $procId))
        if ($win -and $win.FindFirst($Scope::Descendants, (Prop $A::AutomationIdProperty 'pane-0'))) { return $win }
        Start-Sleep -Milliseconds 100
    }
    throw "no Open Explorer window after $wait s"
}

function Focus-Window($win) {
    $h = [IntPtr]$win.Current.NativeWindowHandle
    for ($try = 0; -not [Win]::Front($h); $try++) {
        if ($try -ge 20) { throw "couldn't bring Open Explorer to the front" }
        Start-Sleep -Milliseconds 100
    }
    Start-Sleep -Milliseconds 200
}

# The left pane shows $Folder: a pane on the "+" picker opens This PC first, then the address
# bar (Ctrl+L) takes the path.
function Open-Folder($win) {
    $pc = $win.FindFirst($Scope::Descendants, (Prop $A::AutomationIdProperty 'tp-quick-pc-0'))
    if ($pc) { $pc.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 500 }
    $pane = $win.FindFirst($Scope::Descendants, (Prop $A::AutomationIdProperty 'pane-0'))
    $pane.SetFocus()
    [System.Windows.Forms.SendKeys]::SendWait('^l')
    Start-Sleep -Milliseconds 200
    $edit = $pane.FindAll($Scope::Descendants, (Prop $A::ControlTypeProperty ([System.Windows.Automation.ControlType]::Edit))) | Where-Object { $_.Current.AutomationId -notlike 'search-*' } | Select-Object -Last 1
    $edit.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue($Folder)
    [System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
    Start-Sleep -Milliseconds 1200
    $rows =@($pane.FindAll($Scope::Descendants, (Prop $A::ControlTypeProperty ([System.Windows.Automation.ControlType]::DataItem))) | Where-Object { -not $_.Current.IsOffscreen })
    if ($rows.Count -lt 3) { throw "$Folder shows $($rows.Count) rows; pick a folder with at least 3" }
    # Rows 1 and 3, away from each other: two clicks in turn never make a double click.
    @($rows[0], $rows[2]) | ForEach-Object { $r = $_.Current.BoundingRectangle; ,@([int]($r.X + 60), [int]($r.Y + $r.Height / 2)) }
}

# One opening of the app in `mode`: the click timings Rune sent, as session lines.
function Run-Session([string] $mode, [int] $n) {
    $file = Join-Path $work "session-$n-$mode.jsonl"
    $frameLog = Join-Path $work "frames-$n-$mode.jsonl"
    $clicked = New-Object System.Collections.Generic.List[long]
    if ($Frames) { $env:RUNE_FRAME_LOG = $frameLog }
    [IO.File]::WriteAllText($control, $file)
    $env:RUNE_PERF = '1'
    $env:RUNE_PERF_SLOW_MS = '0.001'
    $env:OTEL_EXPORTER_OTLP_ENDPOINT = "http://127.0.0.1:$Port"
    $env:RUNE_POINTER_DISPATCH = $mode
    $proc = Start-Process $OpenExplorer -PassThru
    try {
        $win = Get-Window $proc.Id
        Focus-Window $win
        $points = Open-Folder $win
        Focus-Window $win
        for ($i = 0; $i -lt $Clicks; $i++) {
            $p = $points[$i % 2]
            [Win]::Click($p[0], $p[1])
            $clicked.Add([Win]::Now())
            # Past the double-click time, and a frame's worth of quiet between clicks.
            Start-Sleep -Milliseconds 350
        }
        # Rune posts each timing as it's made and the frame log writes each line through: a
        # moment for the last ones, then the app goes at once.
        Start-Sleep -Milliseconds 1500
    } finally {
        if (-not $proc.HasExited) { $proc.Kill(); [void]$proc.WaitForExit(5000) }
        Remove-Item Env:\RUNE_PERF, Env:\RUNE_PERF_SLOW_MS, Env:\OTEL_EXPORTER_OTLP_ENDPOINT, Env:\RUNE_POINTER_DISPATCH, Env:\RUNE_FRAME_LOG -ErrorAction SilentlyContinue
    }
    [pscustomobject]@{ spans = $file; frames = $frameLog; clicked = $clicked.ToArray() }
}

# The presses on file rows in a session's lines: input to present and its parts, in ms.
function Read-Clicks([string] $file) {
    if (-not (Test-Path $file)) { return @() }
    $spans = foreach ($line in Get-Content -Encoding UTF8 $file) {
        if (-not $line.Trim()) { continue }
        $j = $line | ConvertFrom-Json
        foreach ($rs in $j.resourceSpans) { foreach ($ss in $rs.scopeSpans) { $ss.spans } }
    }
    $byParent = @{}
    foreach ($s in $spans) { if ($s.parentSpanId) { $byParent[$s.parentSpanId] = @($byParent[$s.parentSpanId]) + $s } }
    foreach ($s in $spans | Where-Object { $_.name -eq 'ui.interaction' }) {
        $at = @{}
        foreach ($kv in $s.attributes) { $v = $kv.value; $at[$kv.key] = if ($null -ne $v.doubleValue) { [double]$v.doubleValue } elseif ($null -ne $v.intValue) { [double]$v.intValue } else { $v.stringValue } }
        if ($at['rune.action'] -notmatch 'press') { continue }
        $part = @{}
        foreach ($c in @($byParent[$s.spanId])) { if ($c) { $part[$c.name] = ([double]$c.endTimeUnixNano - [double]$c.startTimeUnixNano) / 1e6 } }
        [pscustomobject]@{
            control = $at['rune.control']; action = $at['rune.action']
            total = [double]$at['rune.input_to_present_ms']
            queue_wait = [double]$part['queue_wait']; update = [double]$part['update']; encode = [double]$part['encode']; present_wait = [double]$part['present_wait']
        }
    }
}

# From each click to the present of the first frame that starts after it, in ms, from the frame
# log: each line's `t` is when the frame began and `total` how long until its present returned.
function Read-Presents($session) {
    if (-not (Test-Path $session.frames)) { return @() }
    # Only the two numbers of each line: read by pattern, a lot faster than whole JSON.
    $t = New-Object System.Collections.Generic.List[double]
    $total = New-Object System.Collections.Generic.List[double]
    foreach ($line in [IO.File]::ReadLines($session.frames)) {
        $a = [regex]::Match($line, '"t":(\d+)'); $b = [regex]::Match($line, '"total":(\d+)')
        if ($a.Success -and $b.Success) { $t.Add([double]$a.Groups[1].Value); $total.Add([double]$b.Groups[1].Value) }
    }
    # Frames and clicks both come in time order: one walk.
    $i = 0
    foreach ($c in $session.clicked) {
        while ($i -lt $t.Count -and $t[$i] -lt $c) { $i++ }
        if ($i -lt $t.Count) { ($t[$i] + $total[$i] - $c) / 1e6 }
    }
}

function Pct($xs, [double] $q) {
    $s = @($xs | Sort-Object)
    if ($s.Count -eq 0) { return [double]::NaN }
    $s[[Math]::Min($s.Count - 1, [Math]::Floor($q * ($s.Count - 1) + 0.5))]
}

$order = for ($i = 0; $i -lt $Sessions; $i++) { if (($i % 4) -in 0, 3) { 'batched' } else { 'immediate' } }
$all = @{ batched = @(); immediate = @() }
$shown = @{ batched = @(); immediate = @() }
$control = Join-Path $work 'session.txt'
[IO.File]::WriteAllText($control, (Join-Path $work 'between.jsonl'))
$job = Start-Job -ScriptBlock $Sink -ArgumentList $Port, $control
Start-Sleep -Seconds 2
$opened = @()
try {
    $n = 0
    foreach ($mode in $order) {
        $n++
        Write-Host "session $n/$Sessions ($mode)..."
        $opened += [pscustomobject]@{ mode = $mode; run = (Run-Session $mode $n) }
    }
} finally {
    try { [void](New-Object System.Net.WebClient).DownloadString("http://127.0.0.1:$Port/quit") } catch { }
    [void](Wait-Job $job -Timeout 5)
    Remove-Job $job -Force
}
# Read once every opening is done, so the openings follow each other.
foreach ($s in $opened) {
    $got = @(Read-Clicks $s.run.spans)
    $seen = @(Read-Presents $s.run)
    Write-Host "$($s.mode): $($got.Count) clicks timed by Rune, $($seen.Count) to a frame's present"
    $all[$s.mode] += $got
    $shown[$s.mode] += $seen
}

$report = [ordered]@{ date = (Get-Date).ToString('s'); folder = $Folder; sessions = $Sessions; clicks = $Clicks; modes = [ordered]@{} }
foreach ($mode in 'batched', 'immediate') {
    $c = $all[$mode]
    $row = [ordered]@{ clicks = $c.Count }
    foreach ($f in 'total', 'queue_wait', 'update', 'encode', 'present_wait') {
        $xs = $c | ForEach-Object { $_.$f }
        $row["${f}_p50"] = [Math]::Round((Pct $xs 0.5), 2)
        $row["${f}_p95"] = [Math]::Round((Pct $xs 0.95), 2)
    }
    if ($Frames) {
        $row['click_to_present_p50'] = [Math]::Round((Pct $shown[$mode] 0.5), 2)
        $row['click_to_present_p95'] = [Math]::Round((Pct $shown[$mode] 0.95), 2)
    }
    $report.modes[$mode] = $row
}
New-Item -ItemType Directory -Force (Split-Path $Out) | Out-Null
$report | ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 $Out
Write-Host ''
Write-Host ('{0,-10} {1,7} {2,16} {3,16} {4,16}' -f 'mode', 'clicks', 'input->present', 'queue_wait', 'present_wait')
foreach ($mode in 'batched', 'immediate') {
    $r = $report.modes[$mode]
    Write-Host ('{0,-10} {1,7} {2,16} {3,16} {4,16}' -f $mode, $r.clicks, ("{0} / {1}" -f $r.total_p50, $r.total_p95), ("{0} / {1}" -f $r.queue_wait_p50, $r.queue_wait_p95), ("{0} / {1}" -f $r.present_wait_p50, $r.present_wait_p95))
}
if ($Frames) {
    foreach ($mode in 'batched', 'immediate') {
        $r = $report.modes[$mode]
        Write-Host ('{0,-10} click->frame present: {1} / {2}' -f $mode, $r.click_to_present_p50, $r.click_to_present_p95)
    }
}
Write-Host '(ms, median / p95)'
Write-Host "Saved to $Out"
Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
