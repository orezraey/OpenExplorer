<#
Type-checks this worktree for macOS (Apple Silicon) from Windows: clippy with every target, so
tests are checked too. Nothing links or runs.

    pwsh tools/mac-check.ps1                       # the app
    pwsh tools/mac-check.ps1 -Package openexplorer-remote

A Rune bump needs it before its commit: Rune's dev breaks macOS now and then. Warnings don't fail
the run: compare them with origin/main's.

ring's build script needs a C compiler for macOS: tools/mac/cc.cmd and ar.cmd hand it to `zig cc`
and `zig ar` (zig from PATH). The target dir is outside the worktree (the mbx hook leaves cargo
alone then), under the short 8.3 form of the user folder: a non-ASCII user name breaks the .cmd
wrappers. Needs `rustup target add aarch64-apple-darwin` once.
#>
param(
    [string] $Package = 'openexplorer',
    [string] $TargetDir = ''
)
$ErrorActionPreference = 'Stop'
$target = 'aarch64-apple-darwin'
if (-not (Get-Command zig -ErrorAction SilentlyContinue)) { throw 'zig is not on PATH: winget install zig.zig' }
if (-not ((rustup target list --installed) -contains $target)) { throw "Missing the Rust target: rustup target add $target" }
$fso = New-Object -ComObject Scripting.FileSystemObject
if (-not $TargetDir) { $TargetDir = Join-Path $fso.GetFolder($env:USERPROFILE).ShortPath 'oe-mac-target' }
$mac = $fso.GetFolder((Join-Path $PSScriptRoot 'mac')).ShortPath
$env:CC_aarch64_apple_darwin = Join-Path $mac 'cc.cmd'
$env:AR_aarch64_apple_darwin = Join-Path $mac 'ar.cmd'
Write-Host "cargo clippy -p $Package --all-targets --target $target --target-dir $TargetDir"
cargo clippy -p $Package --all-targets --target $target --target-dir $TargetDir
exit $LASTEXITCODE
