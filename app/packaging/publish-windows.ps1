param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9_.-]*(@[A-Za-z0-9][A-Za-z0-9_.-]*)?$')]
    [string] $RelaySshHost,
    [string] $Installer = (Join-Path $PSScriptRoot '../target/installers/Nearby-Support-Setup-x64.exe')
)

$ErrorActionPreference = 'Stop'
$file = Get-Item -LiteralPath $Installer
$version = $file.VersionInfo.FileVersion
if ($version -notmatch '^\d{1,9}\.\d{1,9}\.\d{1,9}$') { throw 'Use an installer built by the Nearby Support packaging script.' }
if ($file.Length -lt 1 -or $file.Length -gt 64MB) { throw 'The installer is outside the supported download size.' }
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $file.FullName).Hash.ToLowerInvariant()
$stage = ssh -o BatchMode=yes $RelaySshHost 'mktemp -d /tmp/nearby-release.XXXXXXXX'
if ($LASTEXITCODE -or $stage -notmatch '^/tmp/nearby-release\.[a-zA-Z0-9]{8}$') { throw 'Could not prepare the relay upload.' }

try {
    scp -q -o BatchMode=yes $file.FullName "${RelaySshHost}:${stage}/installer.exe"
    if ($LASTEXITCODE) { throw 'Could not upload the installer to the relay.' }
    $publish = @'
set -eu
umask 077
stage=UPLOAD_DIRECTORY
version=RELEASE_VERSION
sha=RELEASE_SHA256
bytes=RELEASE_SIZE
directory="$HOME/.local/share/nearby-relay/directory"
test -f "$directory/directory-key.pk8"
mkdir -p "$directory/updates"
cd "$directory/updates"
exec 9>.publish.lock
flock 9
manifest=windows-x64.txt
current=$(awk 'NR == 1 {print $1; exit}' "$manifest" 2>/dev/null || true)
if [ -n "$current" ]; then
    printf '%s\n' "$current" | grep -Eq '^[0-9]{1,9}(\.[0-9]{1,9}){2}$'
    if [ "$(printf '%s\n' "$current" "$version" | sort -V | head -n 1)" != "$current" ]; then
        printf 'Version %s is older than the published release %s.\n' "$version" "$current" >&2
        exit 1
    fi
fi
printf '%s  %s\n' "$sha" "$stage/installer.exe" | sha256sum -c
test "$(wc -c < "$stage/installer.exe")" -eq "$bytes"
name="nearby-support-$version-windows-x64.exe"
incoming=$(mktemp .installer.XXXXXXXX)
next=$(mktemp .manifest.XXXXXXXX)
trap 'rm -f -- "$incoming" "$next"' EXIT
if [ "$current" = "$version" ] || [ -e "$name" ]; then
    printf '%s  %s\n' "$sha" "$name" | sha256sum -c
else
    install -m 600 "$stage/installer.exe" "$incoming"
    mv -f "$incoming" "$name"
fi
printf '%s %s %s\n' "$version" "$bytes" "$sha" > "$next"
mv -f "$next" "$manifest"
if [ -n "$current" ] && [ "$current" != "$version" ]; then
    rm -f -- "nearby-support-$current-windows-x64.exe"
fi
printf 'Published Nearby Support %s for Windows x64.\n' "$version"
'@
    $publish = $publish.Replace('UPLOAD_DIRECTORY', $stage).Replace('RELEASE_VERSION', $version).Replace('RELEASE_SHA256', $sha).Replace('RELEASE_SIZE', [string]$file.Length)
    $encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($publish.Replace([string][char]13, '')))
    ssh -o BatchMode=yes $RelaySshHost "printf %s '$encoded' | base64 -d | bash"
    if ($LASTEXITCODE) { throw 'Could not publish the installer on the relay.' }
} finally {
    ssh -o BatchMode=yes $RelaySshHost "rm -f -- '$stage/installer.exe' && rmdir -- '$stage'"
}
