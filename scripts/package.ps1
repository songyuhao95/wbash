param([string]$OutputDirectory)

$ErrorActionPreference = 'Stop'

$workspace = Split-Path -Parent $PSScriptRoot
$targetDirectory = Join-Path $workspace 'target'
$architecture = 'x86_64-pc-windows-msvc'
$usingDefaultDirectory = -not $OutputDirectory
if ($usingDefaultDirectory) {
    $OutputDirectory = Join-Path $targetDirectory 'wbash-windows-x64'
}

cargo build --manifest-path (Join-Path $workspace 'Cargo.toml') --release --target $architecture --target-dir $targetDirectory --locked --bin wbash
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$executable = Join-Path $targetDirectory "$architecture/release/wbash.exe"
[IO.Directory]::CreateDirectory($outputDirectory) | Out-Null
$commands = (Get-Content -LiteralPath (Join-Path $PSScriptRoot '../src/commands.txt') -Raw).Trim() -split '\s+'
if ($usingDefaultDirectory) {
    foreach ($entry in $commands) {
        Remove-Item -LiteralPath (Join-Path $OutputDirectory "w$entry.exe") -Force -ErrorAction SilentlyContinue
    }
    foreach ($entry in 'wbash-pr.exe', 'wbash-test-driver.exe') {
        Remove-Item -LiteralPath (Join-Path $OutputDirectory $entry) -Force -ErrorAction SilentlyContinue
    }
}
foreach ($entry in @('wbash') + $commands) {
    Copy-Item -LiteralPath $executable -Destination (Join-Path $OutputDirectory "$entry.exe") -Force
}

Write-Output $OutputDirectory
