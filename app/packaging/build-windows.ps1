param(
    [string] $MakeNsis = 'makensis.exe',
    [string] $PublishToRelay,
    [switch] $Public
)

$ErrorActionPreference = 'Stop'
$app = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$manifest = Join-Path $app 'Cargo.toml'
$versionLine = Select-String -LiteralPath $manifest -Pattern '^version\s*=\s*"(\d+\.\d+\.\d+)"' | Select-Object -First 1
if (!$versionLine) { throw 'Could not find the release version in Cargo.toml.' }
$version = $versionLine.Matches[0].Groups[1].Value
if ($Public -and $PublishToRelay) { throw 'Publish the public installer to its download channel.' }
if ($PublishToRelay -and (!$env:NEARBY_DEFAULT_RELAY -or !$env:NEARBY_DIRECTORY_PIN)) {
    throw 'Set NEARBY_DEFAULT_RELAY and NEARBY_DIRECTORY_PIN before publishing to that relay.'
}
$output = Join-Path $app 'target/installers'
$build = Join-Path $app 'target/installer-build'
if ($Public) {
    $output = Join-Path $output 'public'
    $build = Join-Path $build 'public'
}
$setup = Join-Path $output 'Nearby-Support-Setup-x64.exe'

$relay = $env:NEARBY_DEFAULT_RELAY
$pin = $env:NEARBY_DIRECTORY_PIN
try {
    if ($Public) {
        Remove-Item Env:NEARBY_DEFAULT_RELAY, Env:NEARBY_DIRECTORY_PIN -ErrorAction SilentlyContinue
    }
    cargo build --manifest-path $manifest --target-dir $build --target x86_64-pc-windows-msvc --locked --release --bin nearby-support
    if ($LASTEXITCODE) { throw 'The Windows release build failed.' }
} finally {
    if ($Public) {
        $env:NEARBY_DEFAULT_RELAY = $relay
        $env:NEARBY_DIRECTORY_PIN = $pin
    }
}

New-Item -ItemType Directory -Path $output -Force | Out-Null
$stage = Join-Path $output 'Nearby-Support-Setup-x64.next.exe'
try {
    & $MakeNsis "/DAPP_VERSION=$version" "/DASSETS=$(Join-Path $app 'assets')" `
        "/DPAYLOAD=$(Join-Path $build 'x86_64-pc-windows-msvc/release/nearby-support.exe')" `
        "/DINSTALLER=$stage" (Join-Path $PSScriptRoot 'windows.nsi')
    if ($LASTEXITCODE) { throw 'The Windows installer build failed.' }
    Move-Item -LiteralPath $stage -Destination $setup -Force
} finally {
    Remove-Item -LiteralPath $stage -ErrorAction SilentlyContinue
}
Get-FileHash -LiteralPath $setup -Algorithm SHA256
if ($PublishToRelay) {
    & (Join-Path $PSScriptRoot 'publish-windows.ps1') -RelaySshHost $PublishToRelay -Installer $setup
}
