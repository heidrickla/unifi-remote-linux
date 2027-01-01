<img src="Northstar.png" width="100" alt="Northstar">

# Northstar for macOS

Experimental, unofficial Remote Desktop host for macOS 15+ on Intel (x86-64) and Apple Silicon (arm64). Originally contributed by [MephistoJB](https://github.com/MephistoJB).
Linux keeps the upstream application. Both targets compile the same Rust
pairing, relay, WebRTC, session and video packetization sources. The Mac
target uses SwiftUI, ScreenCaptureKit, VideoToolbox and Quartz events.
The Mac build only implements Remote Desktop. See the [implementation guide](Architecture.md) for the process model, message formats and failure modes.

The optional `northstar` Cargo feature enables the Mac executable. The bundle script selects it explicitly. Default Linux builds omit that executable.

## Build and check

Use a Mac with the macOS 15 SDK (or newer), Swift 6, native Rust (matching the CPU architecture),
CMake and Python 3. Run from the repository root in a local directory.

```sh
export MACOSX_DEPLOYMENT_TARGET=15.0 CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -p mock --bin mock
cargo test --locked -p remote-native --features remote-native/northstar -p proto -p source
out=$(mktemp -d)
OUT_DIR="$out" bash macOS/build.sh
python3 macOS/smoke.py "$out/Northstar.app"
echo "$out/Northstar.app"
```

The bundle is signed ad hoc for local development, not notarized or Developer ID signed. Move it to Applications
before granting permissions. Rebuilding may require granting permissions again.

## Use and limits

Grant Screen Recording for video and Accessibility for input. Pair with a
Remote Desktop setup code for this device from Site Manager. Pairing trusts
the administrators authorized through the site. There is no additional
per-account filter or local confirmation for each session. Use view-only
mode to disable input, pause access temporarily or quit to stop the host.
Pairing state persists in ~/Library/Application Support/Northstar.

Keep the app open in an unlocked user session. Input supports standard keyboard and numeric keypad keys, pointer movement, primary/secondary/middle clicks, and scrolling; platform-specific media/system keys are not mapped. Only the main display is
supported. There is no login service, clipboard sync or lock-screen control.

## Install and update

Use the matching architecture ZIP from a release once offered, or the build above.
Check the archived ZIP against the release SHA256SUMS. The app is ad hoc signed;
macOS installation may require explicitly opening the verified app through System Settings.
Do not disable Gatekeeper or the operating system's security checks globally.

1. Quit Northstar and save a copy of the previous app outside Applications.
2. Copy the complete bundle to `/Applications/Northstar.app` and launch it.
3. In System Settings → Privacy & Security, grant Screen & System Audio Recording and Accessibility. The German UI labels are *Bildschirmaufnahme* and *Bedienungshilfen*.
4. After an ad hoc update the previous switches may still appear enabled. If *Status prüfen* shows empty circles, remove the old entries and add the installed copy again. Relaunch the app and check both indicators.
5. On first use, generate a Remote Desktop setup code for this client in Site Manager and enter it under *Koppeln*. Existing pairings survive a bundle replacement.

To roll back, quit the app, restore the saved bundle and repeat the permission check. To remove the pairing, use *Kopplung aufheben* before uninstalling. Treat the application support directory as confidential.

## Verify the connection

The automated tests use a local mock through the WebRTC offer. The smoke test checks the signed bundle, all icon sizes, both native binaries, the display worker launch guard, a synthetic H.264 keyframe, click counts, keypad and logical Caps Lock state, Unicode text limits, sub-notch scroll accumulation and invalid pairing input handling. Neither test sends screen contents to a remote viewer.

For a live check, connect from another device using Site Manager. Confirm that a moving window updates, click in a blank document and enter a test word. Enable *Nur ansehen* and confirm the existing session switches to view-only and input is blocked. Disable it to restore the viewer’s permitted control. The separate Stop button blocks new connections for five minutes. Finally pause access and verify that the viewer disconnects. Repeat after changing the encoder or relay behavior.

For troubleshooting, open Console and filter for Northstar, or run this command.

```sh
/usr/bin/log show --last 10m --style compact --predicate 'process == "Northstar" AND eventMessage BEGINSWITH "Northstar "'
```

| Last observation | What to check |
| --- | --- |
| Relay offline | Check network reachability and whether the client is still paired. |
| Relay online only | Open a fresh viewer for the correct client. Online confirms the relay handshake only. |
| Session started without capture | Check screen permissions, the active login and the main display. |
| Hardware encoder cannot deliver first keyframe | The host retries once using software H.264. Broadwell and unknown Intel CPUs start in software mode. Check the Northstar logs for the selected encoder; a software startup failure ends the session. |
| First frame delivered but viewer still loading | Check the WebRTC connection and viewer decoding. The log confirms local delivery to the Rust agent only. |
| Video works without input | Check *Nur ansehen*, Accessibility and the viewer's control permission. |

## Version 0.3.0

The integrated macOS port adds Intel and Apple Silicon bundles. A first-keyframe watchdog retries a stalled or unavailable hardware encoder once using software H.264; Broadwell and unknown Intel models use software directly. The original driver stall is not repaired. Live capture and input on the new revision still require real-macOS testing.

## Version 0.2.0

This release adds the app icon, software H.264 encoding, macOS relay keepalives and session diagnostics. The icon source is `Northstar.png`. The build script generates the standard and Retina representations and packages them in `Northstar.icns` before signing.

## Continuous integration

The [CI workflow](../.github/workflows/ci.yml) runs on pushes and pull requests into `main`. Linux checks the workspace and runs agent, mock, protocol and source tests. The [macOS workflow](../.github/workflows/macos.yml) runs on both Intel and Apple Silicon, builds the mock, checks the optional executable with Clippy, runs the shared tests and verifies the signed bundle. CI retains an architecture-specific ZIP; tagged release builds include both ZIPs in the existing draft-release workflow. Neither CI nor release tests use device credentials or capture real screens. Actual Site Manager sessions and macOS privacy prompts must be checked on a real Mac.
