# Unattended password access

## Connect through the relay

1. On the sharing computer, open **Settings → Password access** and enable **Use relay for unattended access**. If password access is already listening, stop it before changing modes.
2. Set a connection password and select **Save and start listening**. The device ID appears when the host is registered with the relay. Keep the app running on the sharing computer.
3. Enter the device ID in **New Session** on the viewer. Enter the password, give the computer a name, and select **Remember password** if you want one-click access.
4. Use **Saved computers** for later connections.

Both devices make outbound connections. An invitation or an inbound port forward on the sharing computer is unnecessary. The device ID persists across app restarts, password changes, and disabling password access. Keep the account’s `relay-device-identity` file when upgrading or migrating the app.

## Ask the sharing computer to approve

On the viewer, enter the device ID in **New Session** and choose **Request access**. For a saved computer, use **Sign-in details** to reach the same option. Nearby Support prompts the sharing computer to allow full control. Until it approves, the viewer receives no screen or input access. Declined or unanswered requests expire.

This works when unattended access is off as long as Nearby Support is running in a supported desktop session and the relay is reachable. Headless password hosts require password sign-in because they have no person available to approve requests.

An X11 host can configure relay access with **--configure-headless ADDRESS --relay** and start it using **--headless**. See [headless hosting](displays-and-headless-hosting.md).

## Connect on the same network

On the New Session tab, **Nearby computers** appears when Nearby Support finds a password host on the local IPv4 network. The sharing computer must have password access running. A new direct connection still needs the host identity from the sharing computer. A discovered relay device uses the relay directory to verify its identity.

Discovery uses local UDP port 47687. Local firewall rules and Wi-Fi client isolation can affect whether devices appear. The device ID or IP address can also be entered manually.

## Relay directory

The relay runs with a directory path as its second argument. Keep that directory across service upgrades. It contains the relay identity and device records. The client distribution pins the public directory identity, so replacement relay hosts must retain the directory key or use a client build configured with the new pin. The **--directory-pin** command prints the public pin.
