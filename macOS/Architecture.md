# Northstar implementation guide

## Process boundaries

```text
Northstar (SwiftUI)  ⇄  remote-native (Rust)  ⇄  UniFi relay and WebRTC peer
                            ⇅
                     Northstar --display (Swift)
```

The left and vertical connections use private pipes. Only the Rust agent handles the remote protocol. Both Swift modes share the same executable and bundle identity.

| Source | Responsibility |
| --- | --- |
| [main.swift](main.swift) | Select process mode, check the worker parent, present the panel and manage the agent lifetime. |
| [mac.rs](../crates/native/src/mac.rs) | Include the shared agent modules, lock the per-user store and translate UI actions into service calls. |
| [machine.rs](../crates/native/src/machine.rs) | Report the host platform and hardware addresses for registration. |
| [link.rs](../crates/agent/src/link.rs) | Maintain relay presence, route requests and reconnect after failure. |
| [session.rs](../crates/agent/src/session.rs) | Negotiate the peer connection, permissions, video and input. |
| [screen.rs](../crates/native/src/screen.rs) | Spawn the display worker and bridge blocking pipes to asynchronous channels. |
| [Display.swift](Display.swift) | Capture the main display, encode frames and serialize output. |
| [Input.swift](Input.swift) | Translate browser key codes and normalized pointer positions into Quartz events. |

Linux retains its existing entry points. Swift talks to a separate Rust executable so the UI does not need to own the async runtime. Both crates load the same [module list](../crates/agent/src/remote/mod.rs). Each supplies its own machine and screen adapters. The machine adapter defines the capabilities used at registration and during session authorization, as well as the optional relay ping interval. Linux owns the logind lock lifecycle. When merging upstream changes, compare their expected interfaces with the Mac adapters and rerun the mock tests.

## Connection and session lifetime

The UI writes one JSON action per line to the agent. State notifications and replies share stdout and may arrive independently. Never log raw commands or pairing records. A directory lock prevents two agent instances from registering the same local pairing concurrently.

The relay welcome marks the host online. On macOS an idle connection sends a WebSocket ping every ten seconds. Only received traffic refreshes the silence deadline. A viewer request starts a separate negotiation. A relay connection alone says nothing about media delivery.

The worker verifies the parent executable path and piped input before accepting commands. This guard prevents accidental standalone invocation. Site permissions and the session protocol determine viewer access. Switching to view-only replaces the display worker using the shared live-policy path so its input grant is renegotiated; the explicit Stop action alone invokes the five-minute cooldown.

## Media and control

The [source protocol](../crates/source/src/lib.rs) uses a four-byte big-endian length followed by a one-byte type and payload. The length includes the type. Commands use type 1, JSON events type 2 and frames type 3. Each frame carries a keyframe flag and eight-byte microsecond timestamp before the H.264 access unit. Keep both implementations in sync.

ScreenCaptureKit supplies 4:2:0 frames up to 1920 × 1080. The native agent selects hardware VideoToolbox on Apple Silicon and known newer Intel CPU models. Broadwell and unrecognized Intel models use software, avoiding the reproduced first-frame stall. For hardware startup, the agent requires an SPS/PPS/IDR keyframe within four seconds of Start; an explicit encoder error or a missed deadline terminates the old worker and retries once in software, before announcing readiness or forwarding input. The software attempt also has a four-second deadline. Permission failures and session cancellation never trigger a retry. This recovers from a blocked driver without invoking it again in the same process; it does not repair the driver itself. The encoder converts length-prefixed NAL units to Annex B and prepends SPS and PPS on keyframes. A timer repeats the last image for a static desktop and checks for screen lock or display changes.

Input requires both a control grant and macOS Accessibility. The worker maps normalized coordinates to display points and tracks pressed buttons and keys for release during orderly shutdown. The host supports one unlocked desktop. It does not provide pre-login control.
