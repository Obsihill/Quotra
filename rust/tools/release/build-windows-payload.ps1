[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $OutputDirectory
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$manifest = Join-Path $repo 'rust/crates/quotra-widget/Cargo.toml'
$target = 'x86_64-pc-windows-msvc'
$buildDirectory = Join-Path $repo 'artifacts/rust-target'
$output = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $output) {
    throw "Choose a new payload directory: $output"
}

cargo build --release --locked --target $target --target-dir $buildDirectory --manifest-path $manifest --bin quotra-widget
if ($LASTEXITCODE -ne 0) { throw "Rust release build failed with exit code $LASTEXITCODE." }

$executable = Join-Path $buildDirectory "$target/release/quotra-widget.exe"
$icon = Join-Path $repo 'rust/crates/quotra-widget/assets/Quotra.ico'
foreach ($file in @($executable, $icon)) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing payload file: $file" }
}

$assets = Join-Path $output 'assets'
New-Item -ItemType Directory -Path $assets -Force | Out-Null
Copy-Item -LiteralPath $executable -Destination $output
Copy-Item -LiteralPath $icon -Destination $assets
Write-Output $output
