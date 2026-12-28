# Builds ReTrack with only the tools that come with Rust.
# Setup once: rustup component add llvm-tools
param([string[]]$CargoArgs = @('build', '--release'))
$ErrorActionPreference = 'Stop'
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
$rust = Join-Path (rustc --print sysroot) 'lib\rustlib\x86_64-pc-windows-gnu\bin'
$tools = Join-Path $PSScriptRoot 'build-tools'

# Rust runs programs with these names, so give it its own LLVM ones
if (-not (Test-Path "$tools\ld.exe")) {
    New-Item -ItemType Directory -Force $tools | Out-Null
    Copy-Item "$rust\llvm-ar.exe" "$tools\dlltool.exe"
    Copy-Item "$rust\rust-lld.exe" "$tools\ld.exe"
    Copy-Item "$rust\*.dll" $tools
}
$env:PATH = "$tools;$env:PATH"
# The program must not contain the folders, and so the user name, of this PC
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "-Clink-arg=-B$($tools -replace '\\', '/')"
    "--remap-path-prefix=$env:USERPROFILE=home"
    "--remap-path-prefix=$cargoHome=cargo"
    "--remap-path-prefix=$PSScriptRoot=retrack"
) -join [char]0x1f
$ErrorActionPreference = 'Continue'
Set-Location $PSScriptRoot
cargo @CargoArgs
exit $LASTEXITCODE
