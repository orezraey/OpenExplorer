<#
Measures local copies on Windows, old build against new, with the command line's
`openexplorer copy`: what a performance commit touching the local copy path cites.

    pwsh bench/local-copy.ps1 -Old <old openexplorer.exe> -New <new openexplorer.exe>
    pwsh bench/local-copy.ps1 -Old ... -New ... -Rounds 7 -Sets small,mixed -Other E:\bench
    pwsh bench/local-copy.ps1 -Old ... -New ... -Robocopy   # robocopy /MT:16 timed in turn too

Both exes are release builds (`cargo build --release -p openexplorer`) copied out of target
first, since the next build overwrites them. Their runs read and write settings of their own
(APPDATA and LOCALAPPDATA point at an empty folder), never the maintainer's. Nothing opens on
screen.

The sets are made once under -Work: 10,000 files of 4 KB in 100 folders (`small`), the same
100 folders inside one folder (`tree`), one folder of 5,000 files among 50 of 100 (`uneven`),
2,000 files of 4 KB side by side, each its own item (`flat`),
150 files of 4 KB to 64 MB (the same sizes every time), and one file of 4 GB (`big`). Each set is copied from -Work into -Work (the same disk) and into
-Other (another disk), old and new in alternating pairs (old, new, then new, old), after one
untimed copy each so neither side pays for reading the set cold. It prints each set's median and
every run, checks the 4 GB copy is identical, and stops at the first failed copy. Needs about
9 GB free on the first disk and 5 GB on the other. With -Robocopy, Windows' own
`robocopy <src> <dst> /E /MT:16` takes its turn too, each side first in turn: a
yardstick for copies several files at once, which RustyFiles' notes measure its engine level with.
#>
param(
    [Parameter(Mandatory)] [string] $Old,
    [Parameter(Mandatory)] [string] $New,
    [int] $Rounds = 5,
    [string[]] $Sets = @('small', 'tree', 'uneven', 'flat', 'mixed', 'big'),
    [string] $Work = 'C:\oe-bench-local',
    [string] $Other = 'D:\oe-bench-local',
    [switch] $Robocopy
)
$ErrorActionPreference = 'Stop'
$Sets = @($Sets | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim("' ") } | Where-Object { $_ })
$Old = (Resolve-Path $Old).Path
$New = (Resolve-Path $New).Path
New-Item -ItemType Directory -Force $Work, $Other | Out-Null
$home_ = Join-Path $Work 'home'
New-Item -ItemType Directory -Force $home_ | Out-Null

# What Windows' real-time scan does to every new file weighs on small copies: said with the numbers.
try { $rt = (Get-MpComputerStatus).RealTimeProtectionEnabled } catch { $rt = 'unknown' }
$cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name
Write-Host "Defender real-time protection: $rt; $cpu, $([Environment]::ProcessorCount) threads"
foreach ($p in $Work, $Other) {
    $letter = (Split-Path -Qualifier $p).TrimEnd(':')
    $disk = Get-Partition -DriveLetter $letter | Get-Disk
    $phys = Get-PhysicalDisk | Where-Object DeviceId -eq $disk.Number
    Write-Host "${p}: $($phys.FriendlyName), $($phys.MediaType), $($phys.BusType)"
}

function New-Data([string] $set) {
    $dir = Join-Path $Work "src-$set"
    if (Test-Path -LiteralPath "$dir.done") { return $dir }
    if (Test-Path -LiteralPath $dir) { Remove-Item -Recurse -Force -LiteralPath $dir }
    New-Item -ItemType Directory $dir | Out-Null
    $rng = [Random]::new(7)
    $buf = [byte[]]::new(4MB)
    $rng.NextBytes($buf)
    $write = {
        param([string] $path, [long] $size)
        $f = [IO.File]::Create($path)
        try {
            for ($left = $size; $left -gt 0; $left -= $buf.Length) {
                $f.Write($buf, 0, [int][math]::Min($left, $buf.Length))
            }
        } finally { $f.Dispose() }
    }
    switch ($set) {
        { $_ -in 'small', 'tree' } {
            # `tree` puts the same 100 folders in one folder: the copy is then one item, where
            # `small` is 100 (the command line copies what the source folder holds, item by item).
            $top = if ($set -eq 'tree') { New-Item -ItemType Directory (Join-Path $dir 'project') } else { Get-Item $dir }
            for ($d = 0; $d -lt 100; $d++) {
                $sub = Join-Path $top.FullName ('d{0:d3}' -f $d)
                New-Item -ItemType Directory $sub | Out-Null
                for ($i = 0; $i -lt 100; $i++) { & $write (Join-Path $sub ('f{0:d3}.bin' -f $i)) 4KB }
            }
        }
        'uneven' {
            # One folder of 5,000 files among 50 of 100: the big one mustn't go one file at a time.
            for ($d = 0; $d -le 50; $d++) {
                $sub = Join-Path $dir ('d{0:d3}' -f $d)
                New-Item -ItemType Directory $sub | Out-Null
                $count = if ($d -eq 0) { 5000 } else { 100 }
                for ($i = 0; $i -lt $count; $i++) { & $write (Join-Path $sub ('f{0:d4}.bin' -f $i)) 4KB }
            }
        }
        'flat' {
            # 2,000 items in one copy: what each selected item costs beyond its file shows here.
            for ($i = 0; $i -lt 2000; $i++) { & $write (Join-Path $dir ('f{0:d4}.bin' -f $i)) 4KB }
        }
        'mixed' {
            # From 4 KB to 64 MB, evenly over the powers of two: as many small files as big ones.
            for ($i = 0; $i -lt 150; $i++) {
                $size = [long][math]::Pow(2, 12 + $rng.NextDouble() * 14)
                & $write (Join-Path $dir ('f{0:d3}.bin' -f $i)) $size
            }
        }
        'big' { & $write (Join-Path $dir 'one.bin') 4GB }
    }
    New-Item -ItemType File "$dir.done" | Out-Null
    $dir
}

# One timed copy of what `$src` holds into the new folder `$dst` (as rclone's copy), in seconds; stops everything when it fails.
function Invoke-Copy([string] $exe, [string] $src, [string] $dst) {
    if (Test-Path -LiteralPath $dst) { Remove-Item -Recurse -Force -LiteralPath $dst }
    $psi = [Diagnostics.ProcessStartInfo]::new($exe)
    foreach ($a in 'copy', $src, $dst) { $psi.ArgumentList.Add($a) }
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.Environment['APPDATA'] = $home_
    $psi.Environment['LOCALAPPDATA'] = $home_
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $p = [Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync()
    $err = $p.StandardError.ReadToEndAsync()
    $p.WaitForExit()
    $watch.Stop()
    if ($p.ExitCode -ne 0) { throw "$exe copy $src $dst failed ($($p.ExitCode)): $($err.Result)$($out.Result)" }
    $watch.Elapsed.TotalSeconds
}

# The same copy by robocopy, 16 files at once, in seconds.
function Invoke-Robocopy([string] $src, [string] $dst) {
    if (Test-Path -LiteralPath $dst) { Remove-Item -Recurse -Force -LiteralPath $dst }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    # No retries: a file it can't read fails the run instead of waiting 30 s a try.
    & robocopy $src $dst /E /MT:16 /R:0 /W:0 /NFL /NDL /NJH /NJS /NP | Out-Null
    $watch.Stop()
    # robocopy's codes from 8 up are failures.
    if ($LASTEXITCODE -ge 8) { throw "robocopy $src $dst failed ($LASTEXITCODE)" }
    $watch.Elapsed.TotalSeconds
}

function Get-Median([double[]] $v) { $s = $v | Sort-Object; $n = $s.Count; if ($n % 2) { $s[[int][math]::Floor($n / 2)] } else { ($s[$n / 2 - 1] + $s[$n / 2]) / 2 } }
$f = { param($x) [string]::Format([cultureinfo]::InvariantCulture, '{0:0.000}', $x) }

foreach ($set in $Sets) {
    $src = New-Data $set
    foreach ($where in 'same disk', 'other disk') {
        $dst = if ($where -eq 'same disk') { Join-Path $Work 'dst' } else { Join-Path $Other 'dst' }
        Invoke-Copy $Old $src $dst | Out-Null
        Invoke-Copy $New $src $dst | Out-Null
        $o = @(); $n = @(); $rc = @()
        if ($Robocopy) { Invoke-Robocopy $src $dst | Out-Null }
        $sides = if ($Robocopy) { @('old', 'new', 'robocopy') } else { @('old', 'new') }
        for ($r = 1; $r -le $Rounds; $r++) {
            # Each side goes first in turn: old, new (, robocopy); then new, robocopy, old; ...
            $k = ($r - 1) % $sides.Count
            $order = @($sides[$k..($sides.Count - 1)]) + @(if ($k) { $sides[0..($k - 1)] })
            foreach ($side in $order) {
                switch ($side) {
                    'old' { $o += Invoke-Copy $Old $src $dst }
                    'new' { $n += Invoke-Copy $New $src $dst }
                    'robocopy' { $rc += Invoke-Robocopy $src $dst }
                }
            }
        }
        if ($set -eq 'big') {
            # Checked on a copy the new build makes last: the timed rounds may end on another side.
            Invoke-Copy $New $src $dst | Out-Null
            $a = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $src 'one.bin')).Hash
            $b = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $dst 'one.bin')).Hash
            if ($a -ne $b) { throw "the 4 GB copy ($where) differs" }
            Write-Host "the 4 GB copy ($where) is identical"
        }
        Remove-Item -Recurse -Force -LiteralPath $dst
        Write-Host ("{0} -> {1}: old median {2} s [{3}]  new median {4} s [{5}]" -f $set, $where,
            (& $f (Get-Median $o)), (($o | ForEach-Object { & $f $_ }) -join ' '),
            (& $f (Get-Median $n)), (($n | ForEach-Object { & $f $_ }) -join ' '))
        if ($Robocopy) {
            Write-Host ("{0} -> {1}: robocopy /MT:16 median {2} s [{3}]" -f $set, $where,
                (& $f (Get-Median $rc)), (($rc | ForEach-Object { & $f $_ }) -join ' '))
        }
    }
}
