#!/bin/sh
set -eu
umask 077

package=$(realpath -- "${1:?Specify the nearby-support-amd64.deb file.}")
directory=${NEARBY_RELAY_DIRECTORY:-"$HOME/.local/share/nearby-relay/directory"}
test -f "$directory/directory-key.pk8"
test "$(dpkg-deb -f "$package" Package)" = nearby-support
test "$(dpkg-deb -f "$package" Architecture)" = amd64
version=$(dpkg-deb -f "$package" Version)
printf '%s\n' "$version" | grep -Eq '^[0-9]{1,9}(\.[0-9]{1,9}){2}$'
bytes=$(wc -c < "$package")
test "$bytes" -gt 0 && test "$bytes" -le 67108864
sha=$(sha256sum "$package" | cut -d ' ' -f1)

mkdir -p "$directory/updates"
cd "$directory/updates"
exec 9>.publish.lock
flock 9
manifest=linux-amd64.txt
previous=$(awk 'NR == 1 {print $1; exit}' "$manifest" 2>/dev/null || true)
if [ -n "$previous" ]; then
    printf '%s\n' "$previous" | grep -Eq '^[0-9]{1,9}(\.[0-9]{1,9}){2}$'
    dpkg --compare-versions "$version" ge "$previous"
fi
name="nearby-support-$version-linux-amd64.deb"
incoming=$(mktemp .linux-installer.XXXXXXXX)
next=$(mktemp .linux-manifest.XXXXXXXX)
trap 'rm -f -- "$incoming" "$next"' EXIT
if [ "$previous" = "$version" ] || [ -e "$name" ]; then
    printf '%s  %s\n' "$sha" "$name" | sha256sum -c
else
    install -m 600 "$package" "$incoming"
    mv -f "$incoming" "$name"
fi
printf '%s %s %s\n' "$version" "$bytes" "$sha" > "$next"
mv -f "$next" "$manifest"
if [ -n "$previous" ] && [ "$previous" != "$version" ]; then
    rm -f -- "nearby-support-$previous-linux-amd64.deb"
fi
printf 'Published Nearby Support %s for Linux amd64.\n' "$version"
