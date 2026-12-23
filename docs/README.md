# Nearby Support build and deployment guide

Nearby Support is a remote desktop app for Windows and Linux. The same desktop program can share a computer or connect as a viewer. The relay is a separate program that pairs outbound connections and optionally maintains the device ID directory for unattended access.

This repository contains the app and relay source, build scripts, and documentation. Build it locally using the instructions below. The app has no default relay.

- [Host your own relay](#host-your-own-relay)
- [Install a locally built package](#install-a-locally-built-package)
- [Choose a connection mode](#choose-a-connection-mode)
- [Build and deploy on Windows](#build-and-deploy-on-windows)
- [Build and deploy on Linux](#build-and-deploy-on-linux)
- [Build and deploy the relay](#build-and-deploy-the-relay)
- [Publish app updates](#publish-app-updates)
- [Build clients for a different relay](#build-clients-for-a-different-relay)
- [Verify a release](#verify-a-release)
- [Troubleshooting](#troubleshooting)

## Host your own relay

1. Choose a Linux server with a public IP address or a DNS name that points to it. Install Rust and the [Linux build prerequisites](#build-on-zorin-os-ubuntu-or-debian) on the server. Clone this repository and run these commands from the repository root.

   ```bash
   cargo +stable build --manifest-path app/Cargo.toml --locked --release --bin nearby-relay
   ./app/target/release/nearby-relay 0.0.0.0:47686
   ```

   This runs an invitation relay in the foreground. For a persistent deployment, use the [systemd service](#run-the-relay-as-a-systemd-user-service) or [Docker](#run-the-relay-in-docker-instead).

2. Make TCP port `47686` reachable on the relay server. Allow it in the server firewall and any cloud security group. If the server is behind a router, forward the port to the relay server. Both PCs connect outbound, so neither PC needs an inbound port for relay sessions.

3. On the PC sharing its screen, open **New Session**. Under **Share this PC**, click **Network settings** beside **Start sharing**. In **Relay server (optional)**, enter your public hostname or IP address and port, such as `relay.example.com:47686`. Click **Start sharing** to save the address and create an invitation.

4. Send the invitation to the viewer. The viewer pastes it into **New Session** and clicks **Connect**. The invitation carries the relay address for that session. Test from a separate network to verify that the relay is reachable from the internet.

For unattended connections by device ID, [enable the relay directory and build the clients with its public pin](#build-clients-for-a-different-relay).

## Install a locally built package

- **Windows**. Run `Nearby-Support-Setup-x64.exe` and choose the shortcuts you want. The Start menu shortcut is selected by default. The desktop shortcut and taskbar pinning instructions are optional. To pin it, open the app, right-click its taskbar icon, and choose **Pin to taskbar**. [Microsoft taskbar pinning documentation](https://learn.microsoft.com/en-us/windows/apps/develop/windows-integration/pin-to-taskbar)
- **Zorin, Ubuntu, or Debian (x86-64)**. Run `sudo apt install ./nearby-support-amd64.deb` from the folder containing the package. Open **Nearby Support** from Applications. Use the desktop’s menu to add the launcher to favorites or the dock.

On first launch, a build with a trusted relay directory asks you to choose and confirm this computer’s relay password. This password works with the computer’s device ID. The device ID appears once registration succeeds. The public build opens **New Session** and can create a local invitation immediately. On Linux, use X11 when you want to share the desktop.

To upgrade, disconnect and fully quit Nearby Support, then run the new setup EXE or install the new `.deb`. The installer replaces program files and keeps the account’s password, device ID, and saved computers. Use the same Windows or Linux account after upgrading. On Linux, if you previously started the manual copy from `~/.local/bin/nearby-support`, use the Applications launcher to start the packaged copy. A manually configured service will still use the executable in its `ExecStart` until you update that service or binary.

## Choose a connection mode

| Connection mode | What the viewer enters | Network requirements |
| --- | --- | --- |
| Relay invitation | The invitation from **Start sharing** | Both computers connect outbound to the relay. The sharing computer approves the session. |
| Unattended relay access | The sharing computer’s device ID and password | Both computers connect outbound to the relay. The relay must have its device directory enabled. |
| Device ID with approval | The sharing computer’s device ID | On the viewer, choose **Request access**. The online sharing computer must approve, even when unattended access is off. |
| Local invitation | The invitation from **Start sharing** | Both computers must be able to reach each other on the local network. The app can generate a local invitation when the relay is unavailable. |
| Direct password access | A reachable IP address, the host identity, and a password | The viewer reaches the sharing computer on TCP `47685` by default. Use a local network or private tunnel. |

Public builds start with local network invitations. To share over the internet, enter your own relay in **Network settings → Relay server**. Both computers connect outbound to that relay. Local IPv4 device discovery uses UDP `47687` on the sharing computer. Discovery helps populate **Nearby computers** and does not change how the session connects.

For unattended access through a trusted directory, build both clients with the relay address and public directory pin. On the sharing computer, open **Settings → Password access** and choose **Save and start listening** after setting a unique password of at least eight characters with a number and a punctuation character. Share the device ID and password privately. On the viewer, enter the ID in **New Session**, name the computer, and optionally choose **Remember password**. Later, click its name under **Saved computers**. For direct password access on a private network, use the listen address and host identity in Settings. See [unattended access](unattended-access.md).

## Build and deploy on Windows

### Build the x64 release

Install Rust with the `x86_64-pc-windows-msvc` toolchain. Also install Visual Studio Build Tools with **Desktop development with C++** and a Windows SDK. Open PowerShell in the project root. [Rust installation](https://rust-lang.org/install) · [Windows MSVC target](https://doc.rust-lang.org/stable/rustc/platform-support/windows-msvc.html)

```powershell
rustup update stable
rustup target add x86_64-pc-windows-msvc --toolchain stable
cargo +stable build --manifest-path app/Cargo.toml --locked --release `
    --target x86_64-pc-windows-msvc --bin nearby-support

$release = 'app/target/x86_64-pc-windows-msvc/release/nearby-support.exe'
Get-FileHash -Algorithm SHA256 -LiteralPath $release
```

If you build on an x64 Windows toolchain and omit `--target`, Cargo puts `nearby-support.exe` in `app/target/release/`. Build with `--locked` to use the dependencies in `app/Cargo.lock`.

To build the installer, install NSIS and open PowerShell in the repository root. The script builds the app and writes `app/target/installers/Nearby-Support-Setup-x64.exe`. Pass `-MakeNsis 'C:\path\to\makensis.exe'` if the compiler is outside `PATH`. [NSIS downloads](https://nsis.sourceforge.io/Download)

```powershell
& .\app\packaging\build-windows.ps1
```

For a public installer with no default relay, run `& .\app\packaging\build-windows.ps1 -Public`. For Linux, run `sh app/packaging/build-linux.sh --public`. Those commands clear the relay build inputs and place installers in `app/target/installers/public/`. The public app opens directly to **New Session** on first launch. It supports local invitations and invitations through an operator-configured relay. Device ID lookup and in-app relay updates require a build with a trusted directory.

For a staff release, pass `-PublishToRelay your-user@relay-host` so this same build is uploaded to the relay and becomes the offered update.

### Install or update the Windows app

The release executable runs directly. Copy it to the computer and compare its SHA-256 hash with the build output before installing. On upgrades, disconnect any session and choose **Quit** from the Nearby Support tray menu. Closing the window leaves Nearby Support running in the tray.

Run this example in PowerShell from the folder containing the verified `nearby-support.exe`:

```powershell
$install = Join-Path $env:LOCALAPPDATA 'Programs\Nearby Support'
$exe = Join-Path $install 'nearby-support.exe'
New-Item -ItemType Directory -Path $install -Force | Out-Null
Copy-Item -LiteralPath '.\nearby-support.exe' -Destination $exe -Force -ErrorAction Stop
Start-Process -FilePath $exe
```

Create shortcuts from the installed executable so they use the app’s embedded icon. Normal shortcuts open the app window. For Windows sign-in startup, place a separate shortcut in the folder opened by `shell:startup` and append `--startup` after the quoted executable path in its **Target** field. **Open in the system tray at sign-in** controls whether that startup shortcut opens the app hidden. Settings live in `%LOCALAPPDATA%\Nearby Support`, and remembered passwords use Windows Credential Manager. Keep the same user profile when updating.

## Build and deploy on Linux

### Build on Zorin OS, Ubuntu, or Debian

Build on a Linux machine that matches the target architecture and is the same age or older than the oldest distribution you intend to support. A binary built against a newer glibc may fail on an older Linux system. Run `uname -m` on the target to check its architecture. The examples below package an `x86_64` build. Install a current stable toolchain through [Rust installation](https://rust-lang.org/install).

```bash
sudo apt update
sudo apt install build-essential pkg-config libwayland-dev libxkbcommon-dev
rustup update stable

# Run from the project root on the Linux build machine.
cargo +stable build --manifest-path app/Cargo.toml --locked --release --bin nearby-support
install -m 755 app/target/release/nearby-support \
    app/target/release/nearby-support-linux-x86_64
sha256sum app/target/release/nearby-support-linux-x86_64
```

The GUI uses the desktop’s OpenGL stack. A minimal Debian or Ubuntu desktop may need `libgl1`, `libgl1-mesa-dri`, and `libxkbcommon0` alongside its graphics drivers. Linux screen sharing and remote input require an X11 desktop. If Zorin is using Wayland, sign out and choose an Xorg session before sharing the real desktop. Run `echo "$XDG_SESSION_TYPE"` in a desktop terminal to confirm `x11`.

Run `sh app/packaging/build-linux.sh` from the repository root to build `app/target/installers/nearby-support-amd64.deb`. Use an x86-64 Debian-family build machine with `dpkg-deb` and the Linux build prerequisites above. When publishing a new release, increment the version in `app/Cargo.toml` and update `app/Cargo.lock` before building both installers.

### Copy and install over SSH

From the build or operator computer, copy the binary to the target. Replace `your-user@zorin-host` with your SSH account and host. For an existing SSH tunnel, use its configured SSH host alias or `scp -P PORT` and `ssh -p PORT` with its forwarded SSH port.

```bash
scp app/target/release/nearby-support-linux-x86_64 your-user@zorin-host:nearby-support.new
ssh your-user@zorin-host
```

On Zorin, compare the uploaded SHA-256 with the build machine’s output. Quit the tray app before replacing it, or restart its existing user service after installing. Run this as the desktop user:

```bash
sha256sum "$HOME/nearby-support.new"
mkdir -p "$HOME/.local/bin"
install -m 755 "$HOME/nearby-support.new" "$HOME/.local/bin/.nearby-support.new"
mv -f "$HOME/.local/bin/.nearby-support.new" "$HOME/.local/bin/nearby-support"
```

For a desktop install, open a terminal **inside the Zorin desktop** and run `~/.local/bin/nearby-support`. If the machine already runs the app as `nearby-support-desktop.service`, use its existing login and display configuration:

```bash
systemctl --user restart nearby-support-desktop.service
systemctl --user status nearby-support-desktop.service --no-pager
journalctl --user -u nearby-support-desktop.service -n 30 --no-pager
```

The restart ends any active session. After the app is healthy, remove the uploaded `~/nearby-support.new` file. Existing settings stay in `~/.config/Nearby Support`, or under `$XDG_CONFIG_HOME` if set. Use the same desktop account and keyring for saved passwords.

### Add a Linux app launcher and start at login

Copy `app/assets/tray-icon.png` to the Zorin user’s home directory as `nearby-support.png`. Run these commands on Zorin after installing the executable:

```bash
mkdir -p "$HOME/.local/share/applications" "$HOME/.local/share/icons"
install -m 644 "$HOME/nearby-support.png" "$HOME/.local/share/icons/nearby-support.png"

cat > "$HOME/.local/share/applications/nearby-support.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Nearby Support
Exec="$HOME/.local/bin/nearby-support"
Icon=$HOME/.local/share/icons/nearby-support.png
Terminal=false
Categories=Network;
EOF
```

For a new desktop installation that should launch at login, copy that launcher to `${XDG_CONFIG_HOME:-$HOME/.config}/autostart/` and append `--startup` to the copy’s `Exec` line. If an existing graphical desktop service launches the app, add `--startup` to its `ExecStart` to use the tray-at-sign-in preference. Use one startup method per account.

### Run a monitorless Linux host

An ordinary SSH shell has no graphical display. To share the real desktop, start Nearby Support from the signed-in X11 session. For a separate monitorless desktop, install `xvfb`, `xauth`, and `openbox`, then create a virtual X11 session. The following example is for a fresh relay-enabled host. Run it as the account that should own the virtual desktop and the unattended settings:

```bash
sudo apt install xvfb xauth openbox
read -rsp 'Nearby Support password: ' nearby_password
printf '\n'
printf '%s\n' "$nearby_password" | \
    "$HOME/.local/bin/nearby-support" --configure-headless 127.0.0.1 --relay
unset nearby_password

XDG_SESSION_TYPE=x11 xvfb-run -a -s '-screen 0 1920x1080x24 -nolisten tcp' \
    sh -c 'openbox & exec "$HOME/.local/bin/nearby-support" --headless'
```

The running host prints its device ID after registering with the relay. For direct access through a private SSH forward, configure with `127.0.0.1` and omit `--relay`. The host prints its public host identity and listen address in direct mode. See [displays and headless hosting](displays-and-headless-hosting.md) for monitor switching and capture requirements.

## Build and deploy the relay

The relay source is [nearby-relay.rs](../app/src/bin/nearby-relay.rs). The [directory](../app/src/bin/directory/mod.rs) registers devices and persists their IDs. The relay listens for the app’s raw TCP protocol. An HTTP-only reverse proxy or an HTTP health check will not work for this listener. Active sessions stream through the relay, so size the server and its internet connection for concurrent sessions.

### Build the native Linux relay

Use the same Rust and Linux build prerequisites as the desktop build. The deployed relay runs without a graphical desktop.

```bash
cargo +stable build --manifest-path app/Cargo.toml --locked --release --bin nearby-relay
sha256sum app/target/release/nearby-relay
scp app/target/release/nearby-relay your-user@relay-host:nearby-relay.new
```

On the relay host, verify the SHA-256 and install as the service account. A fresh directory is initialized on first run or when querying its pin. On an upgrade or migration, use the existing directory path and keep its data intact.

```bash
sha256sum "$HOME/nearby-relay.new"
install -d -m 755 "$HOME/.local/bin"
install -d -m 700 "$HOME/.local/share/nearby-relay/directory"
install -m 755 "$HOME/nearby-relay.new" "$HOME/.local/bin/.nearby-relay.new"
mv -f "$HOME/.local/bin/.nearby-relay.new" "$HOME/.local/bin/nearby-relay"
```

The relay accepts `nearby-relay <listen-IP:port> [directory-path]`. Supply a persistent directory for unattended access. Without a directory, the relay handles invitations only. The directory contains `directory-key.pk8` (the private identity key) and `devices.txt` (device assignments). Keep both together in a private backup. An existing client build trusts the original relay identity, and saved devices depend on the directory records. The `--directory-pin` command prints only the public identity.

### Run the relay as a systemd user service

Use this unit for a fresh native Linux deployment. On an existing host, inspect the unit with `systemctl --user cat nearby-relay.service` and keep its deployment-specific settings.

```bash
mkdir -p "$HOME/.config/systemd/user"
cat > "$HOME/.config/systemd/user/nearby-relay.service" <<'EOF'
[Unit]
Description=Nearby Support TCP relay and device directory

[Service]
ExecStart=%h/.local/bin/nearby-relay 0.0.0.0:47686 %h/.local/share/nearby-relay/directory
Restart=on-failure
RestartSec=3s
UMask=0077

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable --now nearby-relay.service
systemctl --user status nearby-relay.service --no-pager
ss -ltn 'sport = :47686'
```

For boot startup before the service user signs in, enable lingering on the relay host with `loginctl enable-linger "$USER"`, using administrator authorization if required. [systemd loginctl manual](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html)

Allow the relay’s TCP port through the host firewall and any cloud security group. On a publicly reachable native relay that already uses UFW, the example rule is `sudo ufw allow 47686/tcp`. If the relay is behind a home router, forward the public TCP port to the relay host’s LAN IP and listening port. Set the public DNS name to the relay’s public address. [Ubuntu firewall documentation](https://ubuntu.com/server/docs/how-to/security/firewalls/)

From a connection outside that LAN, check TCP reachability with `Test-NetConnection relay.example.com -Port 47686` in Windows PowerShell, substituting your relay hostname, then verify an actual session with two clients. A local test can succeed while an external client still cannot reach the public port.

For upgrades, back up the relay directory privately, retain a copy of the previous executable for rollback, and replace only the binary. Run `systemctl --user restart nearby-relay.service` and check `journalctl --user -u nearby-relay.service -n 30 --no-pager`. Restarting the relay disconnects sessions going through it. If the relay fails to start or pass the connection test, reinstall the previous binary and restart the same unit with the original directory.

### Run the relay in Docker instead

Build using the [supplied Dockerfile](../app/Dockerfile). It defaults to container port `47685`. To offer unattended access, pass the directory argument and mount persistent writable storage. The example publishes port `47686` on the Docker host and initializes a fresh Docker volume for the image’s UID and GID `65534`.

```bash
# Run from the project root with Docker installed.
docker build -t nearby-relay:local app
docker volume create nearby-relay-directory
docker run --rm --user 0:0 --entrypoint /bin/sh \
    --mount type=volume,source=nearby-relay-directory,target=/state \
    nearby-relay:local -c 'chown 65534:65534 /state && chmod 0700 /state'

docker run -d --name nearby-relay --restart unless-stopped \
    --publish 47686:47685/tcp \
    --mount type=volume,source=nearby-relay-directory,target=/state \
    nearby-relay:local 0.0.0.0:47685 /state

docker logs nearby-relay
docker exec nearby-relay /usr/local/bin/nearby-relay --directory-pin /state
```

Run either Docker or the native service on a given host port. To update the container, build the new image, stop and replace the container, and reuse the same volume. Docker publishes the example’s port on all host interfaces, so apply your relay network policy to the Docker host. [Docker port publishing](https://docs.docker.com/engine/network/port-publishing/)

## Publish app updates

The x64 Windows and amd64 Linux apps check the trusted relay at startup and periodically while they run. Users can also choose **Check for updates** in the **Update** tab. Choosing **Update** downloads and verifies the installer for that platform. Windows opens Setup. Linux opens the desktop package installer, which may ask for administrator authorization. An app running from `~/.local/bin/nearby-support` under `nearby-support-desktop.service` updates the executable from the verified `.deb` and restarts that user service. Updates wait for an active Nearby Support session to end. [Windows shell execution](https://learn.microsoft.com/windows/win32/api/shellapi/nf-shellapi-shellexecutew) · [Debian package extraction](https://dyn.manpages.debian.org/bookworm/dpkg/dpkg-deb.1)

Deploy a relay build that supports updates before publishing. For the native relay layout above, run either command from the repository root:

```powershell
# Build, package, and publish a Windows release.
& .\app\packaging\build-windows.ps1 -PublishToRelay 'your-user@relay-host'

# Publish an installer that was already built and verified.
& .\app\packaging\publish-windows.ps1 -RelaySshHost 'your-user@relay-host'
```

To publish the Linux package, copy the built `.deb` to the relay host or build it on that host. Run the publisher on the relay host as the relay account:

```bash
sh app/packaging/publish-linux.sh app/target/installers/nearby-support-amd64.deb
```

The publishers place the versioned installer and its corresponding `windows-x64.txt` or `linux-amd64.txt` manifest under `~/.local/share/nearby-relay/directory/updates/`. Publication uses the existing TCP relay port and takes effect without a relay restart. Bump the app version before publishing a new set of bytes. Keep the update directory writable only by the relay operator.

For a container or another directory layout, place `nearby-support-VERSION-windows-x64.exe` and `windows-x64.txt`, or `nearby-support-VERSION-linux-amd64.deb` and `linux-amd64.txt`, under `updates/` inside the directory volume. Write each manifest as one line containing the three-part version, file size in bytes, and SHA-256 hex digest, separated by spaces. Publish the installer first, then atomically replace the manifest.

Older builds need one install of an update-capable release before they can check the feed.

## Build clients for a different relay

Moving an existing relay can preserve the installed clients’ trust and device IDs if you migrate the original directory and retain its public DNS name and port. For a new relay identity or a different public endpoint, distribute desktop builds configured with the relay’s public address and public directory pin. Set both build variables on the **sharing** and **viewer** build machines.

On the relay host, print the public pin and copy that single line to the build machines as `relay-pin.txt`:

```bash
"$HOME/.local/bin/nearby-relay" --directory-pin "$HOME/.local/share/nearby-relay/directory"
```

Windows PowerShell, from the project root:

```powershell
$env:NEARBY_DEFAULT_RELAY = 'relay.example.com:47686'
$env:NEARBY_DIRECTORY_PIN = (Get-Content -LiteralPath '.\relay-pin.txt' -Raw).Trim()
cargo +stable build --manifest-path app/Cargo.toml --locked --release `
    --target x86_64-pc-windows-msvc --bin nearby-support
Remove-Item Env:NEARBY_DEFAULT_RELAY, Env:NEARBY_DIRECTORY_PIN
```

Linux, from the project root:

```bash
NEARBY_DEFAULT_RELAY='relay.example.com:47686' \
NEARBY_DIRECTORY_PIN="$(cat relay-pin.txt)" \
    cargo +stable build --manifest-path app/Cargo.toml --locked --release --bin nearby-support
```

The **Relay server** field in invitation network settings can change the endpoint for invitations at runtime. Unattended device ID connections use the address and directory pin compiled into the app. After moving to a fresh directory, verify the host’s displayed device ID and recreate saved connections if the ID changed.

## Verify a release

From the project root, run these on Windows and Linux with the build toolchain. Install `rustfmt` and `clippy` with `rustup component add rustfmt clippy` if they are missing.

```bash
cargo fmt --manifest-path app/Cargo.toml --check
cargo clippy --manifest-path app/Cargo.toml --locked --all-targets --all-features -- -D warnings
cargo test --manifest-path app/Cargo.toml --locked
```

1. Record SHA-256 hashes for the Windows, Linux, and relay release files you plan to distribute. Build all three from the same source revision.
2. Launch the Windows EXE and the Linux app on the intended desktop environments. Check the tray, quit and reopen behavior, and the device ID in the header after registration.
3. Test a relay invitation from separate networks. Test unattended access by entering a device ID and password, then reconnect with a saved entry. Restart the relay once in a maintenance window and confirm that the device ID still resolves.
4. Verify screen capture, keyboard and mouse, and text clipboard in a full-control session. On a multi-monitor host, confirm that the monitor icons select the correct screen and that temporarily disabled displays can be restored.
5. Test local invitation fallback on the same network with the relay unreachable. If distributing headless mode, also verify an X11 virtual desktop from a Windows or Linux viewer.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| `LNK1104` on Windows | Quit the running copy from the tray so the linker can replace the executable. If `link.exe` or SDK files are missing, check the Visual Studio C++ workload and Windows SDK. |
| `GLIBC_... not found` on Linux | Rebuild on the target distribution or an older compatible build host. Check `ldd --version` and `uname -m` on the destination. |
| `neither WAYLAND_DISPLAY nor WAYLAND_SOCKET nor DISPLAY is set` | Launch from a real desktop terminal or use the headless X11 procedure above. |
| The viewer lacks the connection password | Enter the device ID and choose **Request access**, or open **Sign-in details** for a saved computer. Someone on the sharing desktop must approve. |
| **Nearby computers** is empty | Check local IPv4 connectivity, UDP `47687`, Wi-Fi client isolation, and whether password access is listening on the sharing computer. Enter the device ID or direct address manually if needed. |
| No device ID appears | Check that a password was saved with relay mode selected, the compiled relay endpoint is reachable, the relay has a directory, and the app’s compiled pin matches that directory. |
| Works on the relay LAN only | Test from a separate network. Verify the public DNS record, firewall, TCP forward, and whether the internet provider permits inbound connections to the router. |
| Relay port is reachable, but sessions fail | Check that the port leads to `nearby-relay`, the sharing computer is online, and both clients have the intended relay build. Use the service logs or Docker logs to confirm startup and listener binding. |

The desktop embeds Liberation Sans. Include its license with any distribution that separately bundles the font file. [Liberation Sans license](../app/assets/LiberationSans-LICENSE.txt)
