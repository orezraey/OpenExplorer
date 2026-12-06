# Two builds of the app's cost tests, side by side: the `#[ignore]` benchmarks that time the
# window headless (hover, wheel, focus, tab switch, progress, Sync's table, Batch rename, the
# previews), run in turns old, new, new, old, old, new... so a slower minute of the machine weighs
# on both. Nothing opens on screen.
#
#   pwsh bench\test-ab.ps1 -Old <old test exe> -New <new test exe>
#
# The test executables come from `cargo test --release -p openexplorer --no-run` ("Executable
# unittests src\main.rs (target\release\deps\openexplorer-<hash>.exe)") in two checkouts; copy
# them out first, since the next build overwrites them. Both must hold the same tests. Each run's
# output goes to -Out, one file per side and round; the summary prints each line's numbers as the
# median of the rounds.

param(
    [Parameter(Mandatory)] [string] $Old,
    [Parameter(Mandatory)] [string] $New,
    [int] $Rounds = 6,
    [string[]] $Tests = @(
        'tests::hover_sweep_cost', 'tests::wheel_rows_entering_cost', 'tests::focus_switch_cost',
        'tests::tab_switch_cost', 'tests::turn_swap_cost', 'tests::list_view_progress_cost',
        'tests::queue_progress_cost', 'sync_ui::tests::compare_table_cost',
        'batch_rename::tests::batch_rename_cost_window', 'preview::tests::text_preview_timings',
        'preview::tests::pdf_preview_timings'
    ),
    # The PDF the PDF preview's timing opens (its 40 pages of mixed sizes).
    [string] $Pdf = (Join-Path $PSScriptRoot '..\crates\app\tests\data\mixed-sizes.pdf'),
    [string] $Out = (Join-Path $PSScriptRoot ("results\test-ab-" + (Get-Date -Format 'yyyy-MM-dd_HHmm')))
)
$ErrorActionPreference = 'Stop'
# From another shell the list may come as one string: 'a,b'.
$Tests = @($Tests | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim("' ") } | Where-Object { $_ })
New-Item -ItemType Directory -Force $Out | Out-Null
$env:OPENEXPLORER_PDF = (Resolve-Path $Pdf).Path

function Invoke-Side([string] $exe, [string] $file) {
    $lines = foreach ($t in $Tests) {
        "## $t"
        # A test's own lines follow "test <name> ... " on the same line, or stand alone.
        & $exe --ignored --exact --nocapture --test-threads=1 $t 2>&1 | ForEach-Object {
            $l = "$_" -replace '^test \S+ \.\.\. ', ''
            if ($l -and $l -notmatch '^(running \d|ok$|test result|successes:|failures:|FAILED$)') { $l }
        }
    }
    $lines | Set-Content -LiteralPath $file -Encoding utf8
}

for ($r = 1; $r -le $Rounds; $r++) {
    # old new, then new old: each side goes first as often.
    $order = if ($r % 2) { @('old', 'new') } else { @('new', 'old') }
    foreach ($side in $order) {
        $exe = if ($side -eq 'old') { $Old } else { $New }
        Write-Host "round $r $side"
        Invoke-Side $exe (Join-Path $Out "$side-$r.txt")
    }
}

# Each line's numbers, as the median of the rounds: lines match by their words, numbers aside.
function Get-Median([double[]] $v) { $s = $v | Sort-Object; $n = $s.Count; if ($n % 2) { $s[[int][math]::Floor($n / 2)] } else { ($s[$n / 2 - 1] + $s[$n / 2]) / 2 } }
$number = '-?\d+(\.\d+)?'
# Where a number stood in a line (headers start with '#').
$slot = [string][char]1
foreach ($side in 'old', 'new') {
    $table = [ordered]@{}
    foreach ($f in Get-ChildItem -LiteralPath $Out -Filter "$side-*.txt") {
        foreach ($l in Get-Content -LiteralPath $f.FullName) {
            $shape = [regex]::Replace($l, $number, $slot)
            if (-not $table.Contains($shape)) { $table[$shape] = [System.Collections.Generic.List[double[]]]::new() }
            $table[$shape].Add(@([regex]::Matches($l, $number) | ForEach-Object { [double]$_.Value }))
        }
    }
    $summary = foreach ($shape in $table.Keys) {
        $rows = $table[$shape]
        $parts = $shape.Split($slot)
        $line = $parts[0]
        for ($k = 1; $k -lt $parts.Count; $k++) {
            $m = Get-Median @($rows | Where-Object { $null -ne $_ -and $_.Count -ge $k } | ForEach-Object { $_[$k - 1] })
            $line += [string]::Format([cultureinfo]::InvariantCulture, '{0:0.##}', $m) + $parts[$k]
        }
        $line
    }
    $summary | Set-Content -LiteralPath (Join-Path $Out "$side-median.txt") -Encoding utf8
}
Write-Host "Results in $Out (old-median.txt, new-median.txt)"
