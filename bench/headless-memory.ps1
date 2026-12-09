# Peak memory and CPU of two builds of the app, side by side, headless: each run opens a scene
# (the 50,000-file mock folder, with and without 120 wheel notches over it, and the image, code
# and PDF previews), takes its picture and quits. Runs go in turns, old, new, new, old..., after
# one warm-up each, so a slower minute of the machine weighs on both. Nothing opens on screen, and
# each run gets an empty settings folder, as tools/snap.ps1 gives, so no real account is read.
#
#   pwsh bench\headless-memory.ps1 -Before <old exe> -After <new exe> [-Pairs 10] [-Only imagem]
#
# Both exes need Rune's tooling: a debug build, or `cargo build --release -p openexplorer
# --features rune/tooling` (closer to what ships). Copy them out first; the next build overwrites
# them. The peaks cover the whole run, start included; idle memory in a real window and video
# memory are not measured.

param(
    [Parameter(Mandatory)] [string] $Before,
    [Parameter(Mandatory)] [string] $After,
    [int] $Pairs = 5,
    [string] $Work = (Join-Path ([IO.Path]::GetTempPath()) 'oe-headless-memory'),
    [string[]] $Only = @()
)
$ErrorActionPreference = 'Stop'
$work = $Work
New-Item -ItemType Directory -Force $work | Out-Null

# 120 wheel notches over the right pane's file list, holding the 50,000-file mock folder, one every 0.05 s.
$events = @()
for ($i = 0; $i -lt 120; $i++) {
    $events += @{ t = 0.5 + $i * 0.05; type = 'wheel'; x = 1050; y = 450; dy = -120 }
}
$events += @{ t = 7.0; type = 'mark'; name = 'end' }
$scroll = Join-Path $work 'scroll.json'
$events | ConvertTo-Json -Compress | Set-Content -LiteralPath $scroll -Encoding utf8NoBOM

$cases = [ordered]@{
    'pasta-50mil-abrir'  = @('--scene', 'stress')
    'pasta-50mil-rolar'  = @('--scene', 'stress', '--script', $scroll, '--at', 'mark:end')
    'imagem'             = @('--scene', 'image-preview')
    'texto-codigo'       = @('--scene', 'text-preview-code')
    'pdf'                = @('--scene', 'pdf-preview')
}

function Measure-Run([string] $exe, [string] $side, [string] $case, [string[]] $argv, [int] $n) {
    $home_ = Join-Path ([IO.Path]::GetTempPath()) ("oe-perf-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    $config = Join-Path $home_ 'OpenExplorer'
    New-Item -ItemType Directory -Force $config | Out-Null
    Set-Content -LiteralPath (Join-Path $config 'settings.json') -Value '{"theme": "light"}' -Encoding utf8NoBOM
    $png = Join-Path $work "$case-$side-$n.png"
    $all = $argv + @('--snap', $png, '--size', '1280x800', '--scale', '1', '--settle', '--theme', 'light')
    $psi = [Diagnostics.ProcessStartInfo]::new($exe)
    foreach ($a in $all) { $psi.ArgumentList.Add($a) }
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.Environment['APPDATA'] = $home_
    $psi.Environment['LOCALAPPDATA'] = $home_
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($psi)
    $ws = 0; $priv = 0
    while (-not $p.HasExited) {
        try { $p.Refresh(); $ws = [Math]::Max($ws, $p.PeakWorkingSet64); $priv = [Math]::Max($priv, $p.PeakPagedMemorySize64) } catch {}
        Start-Sleep -Milliseconds 15
    }
    $p.WaitForExit()
    $sw.Stop()
    $cpu = $p.TotalProcessorTime.TotalSeconds
    $code = $p.ExitCode
    Remove-Item -Recurse -Force -LiteralPath $home_ -ErrorAction SilentlyContinue
    [pscustomobject]@{
        case = $case; side = $side; n = $n; exit = $code
        ws_mb = [Math]::Round($ws / 1MB, 1); priv_mb = [Math]::Round($priv / 1MB, 1)
        cpu_s = [Math]::Round($cpu, 2); wall_s = [Math]::Round($sw.Elapsed.TotalSeconds, 2)
    }
}

$rows = @()
foreach ($case in @($cases.Keys)) {
    if ($Only.Count -and $case -notin $Only) { continue }
    # One warm-up each, not counted: the first run pays for disk caches and shader caches.
    Measure-Run $Before 'before' $case $cases[$case] 0 | Out-Null
    Measure-Run $After 'after' $case $cases[$case] 0 | Out-Null
    for ($i = 1; $i -le $Pairs; $i++) {
        $order = if ($i % 2) { @(@('before', $Before), @('after', $After)) } else { @(@('after', $After), @('before', $Before)) }
        foreach ($s in $order) {
            $r = Measure-Run $s[1] $s[0] $case $cases[$case] $i
            $rows += $r
            $r | Format-Table -HideTableHeaders | Out-String | Write-Host -NoNewline
        }
    }
}
$rows | Export-Csv -NoTypeInformation -LiteralPath (Join-Path $work 'results.csv')
"`nMedians:"
$rows | Group-Object case, side | ForEach-Object {
    $g = $_.Group
    $med = { param($v) $s = $v | Sort-Object; $s[[int][Math]::Floor(($s.Count - 1) / 2)] }
    [pscustomobject]@{
        case = $g[0].case; side = $g[0].side
        ws_mb = & $med ($g.ws_mb); priv_mb = & $med ($g.priv_mb)
        cpu_s = & $med ($g.cpu_s); wall_s = & $med ($g.wall_s)
        fails = ($g | Where-Object exit -ne 0).Count
    }
} | Format-Table -AutoSize
