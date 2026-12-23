#!/bin/sh
set -eu
umask 022

app=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
version=$(sed -n 's/^version *= *"\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' "$app/Cargo.toml" | head -n 1)
test -n "$version"
if [ "$(uname -m)" != x86_64 ]; then
    echo 'Build this package on x86-64 Linux.' >&2
    exit 1
fi

output="$app/target/installers"
build=${CARGO_TARGET_DIR:-"$app/target/installer-build"}
case "${1:-}" in
    --public)
        unset NEARBY_DEFAULT_RELAY NEARBY_DIRECTORY_PIN
        output="$output/public"
        build="$build/public"
        ;;
    '') ;;
    *) echo 'Usage: build-linux.sh [--public]' >&2; exit 2 ;;
esac
mkdir -p "$output"
cargo build --manifest-path "$app/Cargo.toml" --target-dir "$build" --locked --release --bin nearby-support
binary="$build/release/nearby-support"
glibc=$(objdump -T "$binary" | sed -n 's/.*(GLIBC_\([0-9][0-9.]*\)).*/\1/p' | sort -V | tail -n 1)
test -n "$glibc"

work=$(mktemp -d "$output/.deb-build.XXXXXXXX")
trap 'rm -r -- "$work"' EXIT
package="$work/package"
install -d "$package/DEBIAN" "$package/usr/lib/nearby-support" "$package/usr/bin" \
    "$package/usr/share/applications" "$package/usr/share/pixmaps" "$package/usr/share/doc/nearby-support"
install -m 755 "$binary" "$package/usr/lib/nearby-support/nearby-support"
touch "$package/usr/lib/nearby-support/installed.txt"
install -m 644 "$app/assets/tray-icon.png" "$package/usr/share/pixmaps/nearby-support.png"
install -m 644 "$app/assets/LiberationSans-LICENSE.txt" "$package/usr/share/doc/nearby-support/copyright"

cat > "$package/DEBIAN/control" <<EOF
Package: nearby-support
Version: $version
Section: net
Priority: optional
Architecture: amd64
Maintainer: Nearby Support
Depends: libc6 (>= $glibc), libgcc-s1, libgl1, libx11-6, libxkbcommon0, libwayland-client0
Description: Nearby Support remote desktop
 Share a desktop or connect to another computer through the Nearby Support relay.
EOF

cat > "$package/usr/bin/nearby-support" <<'EOF'
#!/bin/sh
if [ "$#" -eq 0 ]; then
    set -- --installed
fi
exec /usr/lib/nearby-support/nearby-support "$@"
EOF
chmod 755 "$package/usr/bin/nearby-support"

cat > "$package/usr/share/applications/nearby-support.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Nearby Support
Exec=/usr/bin/nearby-support
Icon=nearby-support
Terminal=false
Categories=Network;
EOF

dpkg-deb --root-owner-group --build "$package" "$work/nearby-support-amd64.deb"
mv -f "$work/nearby-support-amd64.deb" "$output/nearby-support-amd64.deb"
sha256sum "$output/nearby-support-amd64.deb"
