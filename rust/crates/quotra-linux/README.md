# Quotra for Linux (experimental)

Native GTK4 dock using the shared `../quotra-linux-backend` crate. Build dependencies include GTK4 and X11 development libraries and a Rust toolchain. Install a Korean font for the supplied labels. From this directory:

```sh
cargo run --locked -- --demo  # synthetic data, visibly marked DEMO/예시
cargo run --locked            # live mode; backend may read local credentials and contact providers
```

The default is live, never demo. Do not run live mode unless you intend to authorize its backend access. See the backend documentation for source and credentials behavior.

Hover a provider for details; click it to keep the flyout open, and click it again to close. Provider controls and their details are updated in place across snapshots; a removed provider's flyout closes. If scrolling moves a locked flyout's anchor out of the visible viewport, it closes and unlocks; scroll back and click the provider to reopen it. Click the OpenAI API credit segment to open the public OpenAI organization billing overview in the default browser (including in demo mode); the fixed URL contains no credentials. Drag the dotted handle to move. Right-click the bar for shell status, theme, autostart, refresh, and exit. The theme persists per user. Values are remaining capacity; unknown/non-finite values display `—`. The credit segment is shown only when supplied by the backend. The demo indicator remains visible even if the backend supplies no rows.

When the bar exceeds the available width, a visible horizontal scrollbar appears below the controls; scroll it to reach credit and every provider. The drag handle, demo marker and pin remain fixed. Very narrow detail headings and reset text may be ellipsized; hover them for their full text. X11 uses the monitor and the current desktop's `_NET_WORKAREA` when available, falling back to monitor geometry; other backends use GTK monitor geometry. The window manager or compositor controls final placement, and may ignore movement requests. The normal, unscrolled bar keeps its existing dimensions when it fits.

## Read-only connection help

Open a provider detail, then click **연결 도움말** (connection help); **← 상세로** returns to the detail. The help locks the flyout open. Click the provider again to close it; scrolling its anchor off-screen also closes it. The help contains fixed instructions and an allowlisted status, not a credential, resolved path, or raw error. It has no credential input, login action, command execution, network action, or credential mutation. Instructions are selectable for copying, but Quotra does not run them. Demo help explicitly shows an offline example, not a live connection check; starting without `--demo` is live and can read credentials and contact providers even if help is never opened.

- **Codex:** `HOME` must be set even when `CODEX_HOME` is an absolute directory. A relative `CODEX_HOME` is resolved against `HOME`, not the current working directory; an unset or blank value selects `HOME/.codex`. Linux uses the discovered `auth.json` HTTP path only, not the app-server or keyring-only login. It requires an access token and account ID; if `auth_mode` is present it must be `chatgpt`. Consult the provider's official login documentation. Do not share the file or its contents.
- **Claude:** `HOME` must be set to an absolute path even when `CLAUDE_CONFIG_DIR` is an absolute directory. A relative `CLAUDE_CONFIG_DIR` is resolved against `HOME`, not the current working directory. Linux uses OAuth credentials from `.credentials.json` in `CLAUDE_CONFIG_DIR`, or in `HOME/.claude` when that variable is unset or blank. An explicitly configured missing or invalid directory does not fall back to the default. Quotra does not refresh credentials or fall back to CLI, Desktop or statusline samples. Expired, rejected, unavailable or insufficient-scope credentials cannot provide quota. A matching credential file does not prove which session produced a statusline sample.
- **Command Code / OpenCode Go:** use a desktop D-Bus session with an **already running**, unlocked Secret Service that supports DH-encrypted sessions, `/usr/bin/python3`, PyGObject and libsecret GI (Ubuntu: `python3-gi` and `gir1.2-secret-1`). Quotra does not start or unlock the service and does not fall back to a plain session. Create **one** item per exact attribute pair (`application=quotra-linux`, `provider=commandcode` or `provider=opencode-go`) using a Secret Service password manager. The item's secret is the corresponding API key. The help also shows the backend's optional open-source `secret-tool store` command, which prompts interactively: enter the key only at the prompt, never in command arguments or logs. Locked, duplicate, unavailable and invalid items are errors, not proof that no key exists. After external changes, use the bar's refresh action. Quotra does not create, unlock, update or delete the items.

Statuses are not account authentication or proof of usage provenance. Undetected account changes can temporarily leave old values visible; see the [backend README](../quotra-linux-backend/README.md) for discovery, stale-value and identity limitations. No real account or provider compatibility is established by the demo.

## Shell integration

- On X11, dragging uses X window movement. Always-on-top is enabled only if the window manager advertises `_NET_WM_STATE_ABOVE`; clicking the pin requests a change and the icon follows window-manager readback. A window manager may still deny a request. The pin is disabled when the capability is not advertised.
- On eligible native X11 sessions the app attempts to register **Ctrl+Alt+F9** to toggle visibility, provided the grab is available. **Warning:** many X servers reserve that combination for virtual-terminal switching and may consume it even when registration succeeds. Check the desktop's keyboard configuration before trying it. Auto-hide remains disabled until the application actually receives the shortcut at least once; this prevents an unreachable hidden bar when the key is reserved. When confirmed, an unpinned bar hides after two seconds away; a bar placed at the X root's top edge can also be revealed by moving the pointer to that edge. Open flyouts pause hiding. Show has a short grace period.
- Xwayland cannot guarantee a desktop-global X11 grab. The shortcut and auto-hide are disabled unless the environment identifies a local X11 session without Wayland or WSL indicators; forwarded and uncertain sessions are also disabled rather than risking an unreachable window. This conservative check can disable them on otherwise usable setups. On native Wayland, global shortcut, pin and X11 placement are unavailable; GTK requests compositor-managed dragging instead. These fallbacks do not promise unsupported compositor behavior.
- The tested WSLg X11 window manager did not advertise always-on-top; the pin and shortcut are disabled there. A direct X11 move request changed the test window's coordinates, but automated pointer dragging did not reach the GTK handle under WSLg; actual WSLg drag remains unverified. No system-wide shortcut was attempted there.
- A StatusNotifierItem with a DBusMenu offers Show, Refresh, and Quit when a compatible watcher and tray host are available. A host may render that menu itself. When a host invokes `ContextMenu` instead, Quotra presents the bar; on the GTK X11 backend it also tries to open the bar's right-click menu by the bar, not at the tray icon. The X11 fallback waits briefly for the bar to map and gives up if it cannot. **On native Wayland and other non-X11 backends, `ContextMenu` only presents the bar:** use the bar's own right-click menu, or a host that renders DBusMenu. Hosts differ and neither host-menu rendering nor the X11 fallback is guaranteed. Its Quotra icon is embedded in the executable; an icon theme is only needed for the generic fallback if embedded frames are unavailable. The app retries registration after watcher restarts and displays host registration status in its right-click menu. Host registration does not guarantee the icon is visible: the tray never hides the window and is not required to recover it. The protocol and icon pixel data were exercised against a synthetic watcher, not a real desktop panel; behavior with individual desktop environments and Wayland remains unverified. GNOME may need an extension or another tray host.

## Autostart and settings

Autostart is **off by default**. The right-click menu toggles a per-user XDG desktop entry; no system login settings are changed. Install or copy the binary to its permanent location **before** enabling it: the entry points to the currently running executable, not Cargo or a source directory. Moving/removing that executable invalidates the entry. If enabled from `--demo`, the entry retains `--demo` (and never silently switches to live mode); enabling from live mode starts live mode on login. The desktop environment must support XDG autostart.

The entry is `$XDG_CONFIG_HOME/autostart/quotra-linux.desktop`, and the theme is `$XDG_CONFIG_HOME/quotra-linux/settings` (default config home: `~/.config`). New files are published without replacing existing files; unrecognized files, symlinks, and autostart entries for a different binary/mode are not replaced or removed. Errors are shown in the menu. Executable paths must be absolute UTF-8 and cannot contain control characters, `=`, or `%` (the latter is rejected because GIO does not reliably launch an escaped percent in a quoted executable path). For a different installation or demo/live mode, disable the old entry from that instance first. Concurrent external edits are not coordinated with the app.

Position persistence is **off by default** and independent of the theme. Set `QUOTRA_SAVE_POSITION=1` in the launch environment to opt in on supported X11 sessions; an autostart entry does not itself set that variable. After a successful handle drag, the app records the window-manager-reported position in `$XDG_CONFIG_HOME/quotra-linux/position`. It restores only when the monitor layout and work area still match, the window fits, and X11 work-area information is available. It skips mixed-scale topologies, Wayland-indicating sessions, invalid/foreign position files and unsupported cases. A restore is an X11 request, not a guarantee: the window manager can reject or change it. Disabling the option leaves the saved file in place but does not use it.

## Isolated protocol smoke test

The optional synthetic test needs `python3-gi`, the AT-SPI typelib and accessibility bus (`gir1.2-atspi-2.0` and `at-spi2-core` on Ubuntu), `gdbus`, `dbus-run-session`, `Xvfb`, `xvfb-run`, `openbox`, `xwininfo`, and `xdotool`. It starts only demo mode, creates a private D-Bus watcher and window manager, and terminates its children. Build first, then from this directory (a working network namespace is required):

```sh
cargo build --offline --locked
d=$(mktemp -d /dev/shm/quotra-test-XXXXXX); mkdir -p "$d"/{config,cache,data,state,runtime,tmp}
chmod 700 "$d/runtime"
HOME="$d" XDG_CONFIG_HOME="$d/config" XDG_CACHE_HOME="$d/cache" \
  XDG_DATA_HOME="$d/data" XDG_STATE_HOME="$d/state" XDG_RUNTIME_DIR="$d/runtime" \
  TMPDIR="$d/tmp" GDK_BACKEND=x11 GTK_A11Y=atspi QUOTRA_TEST_ISOLATED=1 G_DEBUG=fatal-criticals \
  QUOTRA_TEST_SCREEN_WIDTH=320 QUOTRA_TEST_SCREEN_HEIGHT=600 \
  unshare -n dbus-run-session -- xvfb-run -a -s '-screen 0 320x600x24' python3 tests/tray_probe.py "$(pwd)/target/debug/quotra-linux"
rm -rf "$d"
```

The probe verifies the embedded icon's full ARGB pixel data against the asset files, registration, DBusMenu show and refresh, visible-window behavior on watcher loss, and re-registration. It calls `ContextMenu` on a minimized window, checks the mapped popup's bounds, and activates its refresh and quit controls through AT-SPI. Repeat at `1920x600x24`, setting `QUOTRA_TEST_SCREEN_WIDTH=1920`. It is not a panel icon-rendering, native host, or Wayland test.

The GTK interaction test is ignored by the ordinary test run because it needs a display and `xdotool`. The following uses demo data, a private session and a fake URI launcher; it never opens a browser. `/dev/shm` keeps the private runtime sockets off WSL's mounted Windows filesystem. Run from this directory:

```sh
cargo test --offline --locked
d=$(mktemp -d /dev/shm/quotra-test-XXXXXX); mkdir -p "$d"/{config,cache,data,state,runtime,tmp}
chmod 700 "$d/runtime"
HOME="$d" XDG_CONFIG_HOME="$d/config" XDG_CACHE_HOME="$d/cache" \
  XDG_DATA_HOME="$d/data" XDG_STATE_HOME="$d/state" XDG_RUNTIME_DIR="$d/runtime" \
  TMPDIR="$d/tmp" GDK_BACKEND=x11 GTK_A11Y=none QUOTRA_TEST_ISOLATED=1 G_DEBUG=fatal-criticals \
  unshare -n dbus-run-session -- xvfb-run -a sh -c 'openbox >/dev/null 2>&1 & wm=$!; trap "kill $wm 2>/dev/null; wait $wm 2>/dev/null" EXIT; sleep 1; cargo test --offline --locked isolated_refresh_and_billing_interactions -- --ignored --nocapture --test-threads=1'
rm -rf "$d"
```

It uses a fitted demo bar and real XTest pointer events to check a locked, mapped popover across a synthetic value/status/credit update and row reorder, updated detail contents, unlock, provider removal, scrolling, and the exact billing URL and failure handling through the injected launcher. `isolated_demo_refresh_pointer` additionally runs the production demo UI, clicks its actual refresh menu, checks the locked detail across timer ticks, and clicks billing with an injected launcher. Demo backend refresh does not change its snapshot, so the synthetic-update test is also necessary. These are not real-browser, Wayland, or desktop-wide interaction tests.

For pointer interaction coverage at a chosen virtual resolution, replace the test name in that command with `isolated_responsive_pointer_interactions` or `isolated_context_menu_interactions` and use `xvfb-run -a -s '-screen 0 320x600x24'`. The former tests real XTest scrolling, drag, pin, provider flyouts and the injected credit launcher; the latter uses a fresh isolated config to test the right-click menu, theme, autostart, refresh and quit. Both require `xdotool`. These are isolated X11/Openbox tests, not a guarantee of compositor behavior.

For connection help, run `isolated_connection_help_pointer` with the same private environment and `G_DEBUG=fatal-criticals`, under `unshare -n`, at both `320x600x24` and `1920x600x24`. It uses demo snapshots modified in memory to simulate disconnected, missing-credential and query-error statuses; no live backend is constructed. Real pointer events exercise all four providers, help scrolling, updates, back/close, off-screen anchor and removal. `isolated_demo_refresh_pointer` also opens help in the production demo UI and uses its actual refresh menu. These tests require a working network namespace, private D-Bus session, Xvfb, Openbox and `xdotool`; they do not exercise real providers, credential storage, native Wayland or a real tray panel.

The separate `isolated_unmapped_tray_context` test sends the actual D-Bus method while the bar widget is unmapped, waits out the retry limit, and verifies that mapping the bar later does not open a stale popup. Run it with the same isolated test command and a private X11 session.

## Limitations

This is not yet feature-equivalent to the Windows app. There are no desktop notifications, provider or credential management (help is read-only), provider branding, or rate/depletion forecast (the backend interface does not expose forecast data; the detail uses `—`). Top-edge reveal refers to the X root, not individual monitor edges. Unavailable providers may remain visible instead of being filtered like Windows. GTK may briefly dismiss and restore an open flyout when refreshed content changes its size; a provider that disappears closes its flyout. Extremely small screens, multiple monitors, native Linux compositors, Wayland, high contrast, assistive technologies and fractional DPI have not been comprehensively verified.

`screenshots/demo-bar.png` and `screenshots/demo-flyout.png` are separate captures from the running GTK app with the shared backend in demo mode under WSLg X11. `screenshots/demo-combined-x11.png` is one genuine desktop capture of the running demo bar and open flyout together in an isolated Xvfb/Openbox session; it is not a composite or a live-data screenshot.
