<#
Measures local copies on Linux (WSL `archlinux`), old build against new, with the command line's
`openexplorer copy`: what a performance commit touching the local copy path cites.

    pwsh bench/linux-copy.ps1                     # origin/main against this worktree as it is now
    pwsh bench/linux-copy.ps1 -Old <commit> -Rounds 7

`-Old` must have the command line's `copy` (crates/app/src/cli.rs; v0.8.0 doesn't). Both trees
are archived here on Windows (git in WSL can't read a linked worktree; the worktree's
uncommitted changes are included through a temporary index), built in release in one target dir
in the distro, and run in alternating pairs (old, new, old, new) on three sets: 2,000 files of
64 KB, 40 of 16 MB, one of 1 GB, each copied ext4 to ext4 and ext4 to /dev/shm (another file
system). It prints each set's median and every run, checks the 1 GB copy is identical, and
stops at the first failed build or copy. Needs about 3 GB free in the distro's home and in
/dev/shm.
#>
param(
    [string] $Old = 'origin/main',
    [int] $Rounds = 5,
    [string] $Distro = 'archlinux'
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
function Invoke-Git { git @args; if ($LASTEXITCODE) { throw "git $args failed" } }
$root = (Invoke-Git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("oe-bench-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $scratch | Out-Null
try {
    Invoke-Git -C $root archive -o (Join-Path $scratch 'old.tar') $Old
    $env:GIT_INDEX_FILE = Join-Path $scratch 'index'
    try {
        Invoke-Git -C $root read-tree HEAD
        Invoke-Git -C $root add -A
        $tree = (Invoke-Git -C $root write-tree).Trim()
    } finally { Remove-Item Env:GIT_INDEX_FILE }
    Invoke-Git -C $root archive -o (Join-Path $scratch 'new.tar') $tree
    $dir = (wsl -d $Distro --exec wslpath -a $scratch).Trim()
    $sh = (wsl -d $Distro --exec wslpath -a (Join-Path $PSScriptRoot 'linux-copy.sh')).Trim()
    Write-Host "old: $Old ($((Invoke-Git -C $root rev-parse --short $Old).Trim())), new: this worktree (HEAD $((Invoke-Git -C $root rev-parse --short HEAD).Trim()) + uncommitted)"
    wsl -d $Distro --exec bash $sh $dir $Rounds
    $code = $LASTEXITCODE
} finally {
    Remove-Item -Recurse -Force -LiteralPath $scratch -ErrorAction SilentlyContinue
}
exit $code
