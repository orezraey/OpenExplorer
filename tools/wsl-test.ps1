<#
Builds and tests this worktree on Linux, in the WSL distro `archlinux`, as it is on disk now:
uncommitted changes and new files included (ignored files left out).

    pwsh tools/wsl-test.ps1                                   # the app's tests
    pwsh tools/wsl-test.ps1 test -p openexplorer-remote       # any cargo command
    pwsh tools/wsl-test.ps1 -Ref origin/main                  # a commit instead of the worktree
    pwsh tools/wsl-test.ps1 -Ref origin/main test -p openexplorer --bin openexplorer -- --exact sync::tests::x

`-Ref <commit>` and `-Distro <name>` come first; everything after them goes to cargo unchanged.

Why a script: git inside WSL can't read a linked worktree (its `.git` file points to a C:/ path),
and `git archive HEAD` leaves out what isn't committed. The tree is archived here on Windows
through a temporary index (the real index and the shared stash are never touched) and unpacked
in ~/oe-wsl/<worktree>/src; the target dir is ~/oe-wsl/<worktree>/target (the first run builds
cold, about 4 minutes). One run at a time per worktree. DISPLAY and
WAYLAND_DISPLAY are unset so nothing a test starts (a keyring prompt, a GTK dialog) opens a
window on the maintainer's screen through WSLg.
#>
# No param block: PowerShell would take cargo's `-p` and `--` as its own parameters.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$Ref = ''; $Distro = 'archlinux'; $rest = [Collections.Generic.List[string]]::new([string[]] $args)
while ($rest.Count -ge 2 -and $rest[0] -in '-Ref', '-Distro') {
    if ($rest[0] -eq '-Ref') { $Ref = $rest[1] } else { $Distro = $rest[1] }
    $rest.RemoveRange(0, 2)
}
$Cargo = if ($rest.Count) { @($rest) } else { @('test', '-p', 'openexplorer', '--bin', 'openexplorer') }
function Invoke-Git { git @args; if ($LASTEXITCODE) { throw "git $args failed" } }
$root = (Invoke-Git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
$name = Split-Path $root -Leaf
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("oe-wsl-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $scratch | Out-Null
$tar = Join-Path $scratch 'src.tar'
try {
    if ($Ref) {
        $tree = $Ref
    } else {
        $env:GIT_INDEX_FILE = Join-Path $scratch 'index'
        try {
            Invoke-Git -C $root read-tree HEAD
            Invoke-Git -C $root add -A
            $tree = (Invoke-Git -C $root write-tree).Trim()
        } finally { Remove-Item Env:GIT_INDEX_FILE }
    }
    Invoke-Git -C $root archive -o $tar $tree
    $wslTar = (wsl -d $Distro --exec wslpath -a $tar).Trim()
    $wslScript = (wsl -d $Distro --exec wslpath -a (Join-Path $PSScriptRoot 'wsl-test.sh')).Trim()
    wsl -d $Distro --exec bash $wslScript $wslTar $name @Cargo
    $code = $LASTEXITCODE
} finally {
    Remove-Item -Recurse -Force -LiteralPath $scratch -ErrorAction SilentlyContinue
}
exit $code
