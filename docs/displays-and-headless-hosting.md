# Displays and headless hosting

## Multiple monitors

Update Nearby Support on the sharing computer and the viewer for sharper multi-monitor streaming. Use **All monitors** or an individual **Monitor** button in the viewer toolbar to change the view.

With full control, select **Keep only Monitor 1 active** to temporarily switch off the other displays on the sharing computer. Choose **Restore displays** to turn them back on during the session. Nearby Support also attempts to restore the previous layout when the session disconnects. A forced shutdown of the host app can interrupt restoration. Display switching requires configurable Windows displays or X11 outputs. Mirrored displays may appear as one monitor.

## Zorin and other Linux X11 hosts

An SSH shell has no desktop display selected by default. Run the viewer in a desktop terminal to see its window there. If Nearby Support is already running under the same Linux user, starting it again from SSH reopens that window on the desktop. For the first launch over SSH, provide the existing desktop session's DISPLAY and XAUTHORITY.

A host with no physical monitor can share an existing virtual X11 desktop using --headless. Headless mode accepts password connections and does not open a viewer window. For a fresh setup, configure the listener before starting the host. Use the host's LAN IP in place of 192.168.1.50. Use 127.0.0.1 for access through an SSH forward.

```bash
read -rsp 'Nearby Support password: ' nearby_password
printf '\n'
printf '%s\n' "$nearby_password" | ./nearby-support --configure-headless 192.168.1.50
unset nearby_password
```

With Xvfb and a lightweight X11 window manager such as Openbox installed, start an isolated virtual desktop. Stop any existing Nearby Support instance listening on the same IP and port first.

```bash
NEARBY_SUPPORT_BIN="$PWD/nearby-support" XDG_SESSION_TYPE=x11 \
    xvfb-run -a -s "-screen 0 1920x1080x24 -nolisten tcp" \
    sh -c 'openbox & exec "$NEARBY_SUPPORT_BIN" --headless'
```

The host prints its listen address and public host identity. Enter these on the viewer along with the password. This opens the virtual desktop and its applications. A separately logged-in physical desktop has its own display.

## Windows hosts without a monitor

Nearby Support captures the displays supplied by Windows, including virtual displays. If Windows exposes no usable display, a compatible virtual display driver or a display emulator is required. Run Nearby Support in a signed-in user desktop session.
