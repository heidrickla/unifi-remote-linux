# The desktop source

`unifi-remote-agent-desktop` (`crates/desktop`) shows and controls a signed-in user's GNOME or Hyprland desktop. The service starts it as that user, with one end of a socket pair as file descriptor 3, and speaks the messages of `crates/source` with it.

The GNOME measurements below are from 2026-12-22 on Ubuntu 26.10 (GNOME Shell 51.0, GStreamer 1.28.7, PipeWire 1.6.8, RTX 4070 Ti SUPER, an AMD integrated GPU), in a private headless GNOME Shell with a virtual monitor.

## Starting it

It needs `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS` and `HOME` from the user's session. On GNOME set `WAYLAND_DISPLAY` if it differs from `wayland-0`. `--monitor` takes `primary`, `all` or a connector such as `DP-1`, `--list-monitors` names them, and `--encoder <name>` allows only one encoder.

On Ubuntu it needs the packages `gstreamer1.0-pipewire`, `gstreamer1.0-gl`, `gstreamer1.0-plugins-base` and `gstreamer1.0-plugins-bad` (NVENC, OpenH264 and the stream parsers); `gstreamer1.0-plugins-extra` adds VA-API and `gstreamer1.0-plugins-ugly` adds x264. Building needs `libgstreamer1.0-dev`, `libgstreamer-plugins-base1.0-dev`, `libwayland-dev` and `libxkbcommon-dev`, and `libgtk-4-dev` for the windows of screen sharing; a build against GStreamer 1.26 on Debian trixie runs here.

At least one of these encoders has to work. They are tried in this order, and `Ready` names the one in use:

| Codec | Encoders |
|---|---|
| H.264, constrained baseline or high | `nvh264enc`, `vah264enc`, `x264enc`, `openh264enc` (constrained baseline only) |
| H.265 | `nvh265enc`, `vah265enc` |
| AV1 | `nvav1enc` |

At the start each codec is tried with five small pictures, and `Codecs` lists those that work. If an encoder fails later, it is started again; after four failures in a row without a frame the next one takes over.

`Ended` has the reason `screenLocked`, `stoppedOnDesktop` (someone pressed Stop in the top bar) or `sessionEnded`. `Failed` has the code `captureUnavailable` or `encoderUnavailable`.

## Hyprland

The helper reads `$XDG_RUNTIME_DIR/hypr/*/hyprland.lock` and checks the process and socket. Set `WAYLAND_DISPLAY` to choose between running instances. On Hyprland 0.56.2 it uses Wayland screencopy v3 with the cursor and shared memory, without a portal or picker. Hyprland must allow capture and, for control, the virtual keyboard. The first physical output from the left is primary. `all` packs the native pictures side by side, omitting gaps, then scales the result to fit.

Control uses a virtual pointer bound to each output and a virtual keyboard with the compositor's keymap. A temporary map types missing symbols. The clipboard uses `ext-data-control-v1` for text and ignores its own offers and those marked `x-kde-passwordManagerHint`. A view-only start with clipboard off creates neither virtual devices nor a clipboard reader.

The helper stays connected through a lock. A private Hyprland test showed the lock surface and delivered keys to it, including when the helper started locked. Omarchy's actual password prompt was not tested. [Hyprland counts an idle inhibitor on an unmapped surface](https://github.com/hyprwm/Hyprland/blob/v0.56.2/src/managers/input/IdleInhibitor.cpp). Omarchy's shell requests notifications that respect inhibitors.

To check live capture, the following example requests H.264 with control and clipboard off. It decodes locally with FFmpeg, discards the pictures and reports frame rate and helper CPU use. The last two arguments are the view and seconds to measure.

    cargo build --release -p desktop --bins --example view_only
    target/release/examples/view_only target/release/unifi-remote-agent-desktop primary 10

## A locked screen on GNOME

GNOME closes every remote session when the screen locks and refuses new ones until it is unlocked. So there is no picture of the lock screen and nothing can be typed into it.

- The helper reports `Ended` with `screenLocked` 281 ms after the lock, lets go of every key and button, and exits with success.
- Started while the screen is locked, it reports the same at once instead of `Ready`.
- Started after an unlock, it was ready in 912 ms.

While it runs the helper asks GNOME not to count the person as idle, so that a desktop someone only watches does not go dark and lock itself. That ends with the helper. Someone can still lock the screen.

What the service can do is in [design.md](design.md): ask for the password on a page of its own, have logind unlock the session, and start the helper again.

The test locks through GNOME Shell's own code, with a stand-in for logind and with the shell told that it is not headless (a headless shell is exempt from the rule). A real lock on a real seat is tested with the service in `tests/vm/desktop.mjs`. Signing out is tested in `tests/vm/connect/sharing.mjs`. Not tested: switching to another user.

## Picture

Frames are sent only when the screen changes. After a change the last picture is encoded again for one second once the screen has rested for 100 ms, because one frame's share of the bitrate leaves a page that changed whole blurred. After that a still screen costs next to nothing: the same picture goes out again every 200 ms, as a frame that changes nothing, because Site Manager's page takes a pause of a few seconds for a lost connection. The service sees to it that this stays so in a session: Chrome asks for a keyframe after three seconds without a frame, and each one would start another second of encoding, so the service does not pass the request on when Chrome's reports show that it already has the whole last picture.

The pointer is drawn into the picture. Sending it separately would need the viewer page to draw it.

The latency is from the moment the compositor says a picture was on the screen until the service has the whole frame. Encoding is the part from handing the picture over. Both are the median and the 95th percentile in milliseconds at 60 pictures a second, 1920x1080, 8 Mb/s. The processor and encoder columns are for 30 pictures a second in which a block of text changes whole. The first latency column varies by about 2 ms from run to run.

| Encoder | On screen to received | Encoding | One processor core | NVIDIA encoder |
|---|---|---|---|---|
| `nvh264enc` | 2.9 / 3.2 | 2.7 / 2.9 | 4.8% | 2.0% |
| `nvh264enc`, high | 4.9 / 5.0 | 2.6 / 2.7 | 4.4% | 2.0% |
| `nvh265enc` | 3.5 / 3.6 | 3.1 / 3.4 | 4.8% | 2.8% |
| `nvav1enc` | 2.8 / 3.2 | 2.6 / 2.8 | 4.8% | 1.5% |
| `vah264enc` | 10.1 / 13.2 | 9.9 / 12.8 | 5.0% | |
| `vah265enc` | 7.0 / 9.3 | 6.1 / 8.0 | 9.4% | |
| `x264enc` | 7.5 / 8.4 | 2.8 / 3.7 | 35.4% | |
| `openh264enc` | 5.8 / 7.9 | 5.3 / 6.9 | 18.2% | |
| `nvh264enc`, 3840x2160 | 8.1 / 8.5 | 7.8 / 8.1 | 6.2% | 9.0% |

- At 30 pictures a second a picture also waits for its turn: 8.5 / 27.4 ms with `nvh264enc`.
- A still screen costs at most 1% of a core. The helper holds 160 to 440 MB of memory, the most with NVENC at 4K.
- It is ready about 1.0 s after its start with NVENC and 0.25 to 0.55 s without.
- Asked for 60 pictures a second, Mutter gives 48 to 50.
- AMD's encoder load was not measured.

### Codecs and text

Sharpness (SSIM, 1 is identical) of a page of text that replaced another: at once, a third of a second later, and two seconds later. Encoded from a file with the helper's settings, 1920x1080 at 30 pictures a second.

| Encoder | 2 Mb/s | 4 Mb/s | 8 Mb/s |
|---|---|---|---|
| `nvh264enc` | .894 / .965 / .998 | .961 / .993 / .999 | .996 / .999 / 1.000 |
| `nvh264enc`, high | .919 / .977 / .998 | .981 / .996 / .999 | .997 / 1.000 / 1.000 |
| `nvh265enc` | .877 / .964 / .999 | .938 / .994 / 1.000 | .985 / .999 / 1.000 |
| `nvav1enc` | .888 / .989 / 1.000 | .981 / .999 / 1.000 | .999 / 1.000 / 1.000 |
| `vah264enc` | .998 / .999 / .999 | .998 / .999 / .999 | .999 / 1.000 / 1.000 |
| `vah265enc` | .999 / 1.000 / 1.000 | 1.000 / 1.000 / 1.000 | 1.000 / 1.000 / 1.000 |
| `x264enc` | .852 / .960 / .996 | .924 / .992 / 1.000 | .998 / 1.000 / 1.000 |
| `openh264enc` | .987 / .990 / .990 | .989 / .994 / .998 | .994 / .998 / .998 |

VA-API and OpenH264 look best at once because they overshoot: at 4 Mb/s the frame of a page change is 253 KB with `vah264enc`, 287 KB with `vah265enc` and 148 KB with `openh264enc`, against 96 KB with `nvh264enc`. On a 4 Mb/s line 253 KB take half a second. After an encoder has gone further over than the bitrate makes up for in a second, pictures wait.

On NVENC, AV1 is the sharpest codec from a third of a second after a change, at no cost in latency. H.265 is no sharper than H.264 high at once and about equal after. GStreamer's `nvav1enc` offers no setting for screen content tools.

### Instead of a keyframe after loss

Rolling intra refresh is left out, because it does not help Chrome. `nvh264enc` and `vah264enc` have no setting for it in GStreamer 1.28. `x264enc` does, so it was tried with Chrome 159: after one whole picture was lost, a stream refreshing itself every 30 pictures never recovered in 5 s, since Chrome waits for a real keyframe. The same stream with a keyframe on request went on after 182 ms. No element lets the sender choose an older reference picture either.

A keyframe on request takes 2.4 ms at 1920x1080 and 7 ms at 3840x2160.

## Input

Keys go in by their place on the keyboard, so the layout of the desktop decides what they type. Positions were exact to the pixel at 96 places, at scales 1, 1.5 and 2.

On GNOME, `text` is typed as characters. One that the layout lacks is entered by its number (Ctrl+Shift+U), which works in GTK programs and wherever IBus does, and takes about 0.1 s. That needs Latin letters on the layout in use: with a Russian layout, for example, only the characters on that layout are typed, and the rest are left out and counted in the log.

`CtrlAltDel` presses those keys. Whether a dialog appears cannot be seen from here, so `shown` only means that input is on.

Mutter's `SetKeymap` would let any text be typed, but it crashes GNOME Shell 51.0: 3 of 3 calls ended in a segmentation fault in Mutter's input thread, which takes the whole session down. It is not in the code and must not be added while that version is in use.

## Several monitors

One monitor is shown, or all of them in one picture. Ctrl+Alt+Shift+D in the viewer's window goes on to the next: each monitor from left to right, then all of them, then the first again. With one monitor it does nothing, and so it does on the text console and on the page that asks for the password. What a session starts with is a setting (`unifi-remote monitor`, [control.md](control.md)), and a view that was chosen comes back after a locked screen.

Browsers leave these keys to the page, and GNOME 51 and Ubuntu's settings for it have nothing on them: Ubuntu uses Ctrl+Alt+D, and GNOME uses Ctrl+Alt+Shift with the arrows, Tab, Escape and R. D has the same place on QWERTY, QWERTZ and AZERTY keyboards. Site Manager's page passes on each key event it gets (read from its data channel on 2026-12-22). Pressed by hand the same day, in Chrome on the desktop that was being shown, the shortcut did nothing. Clicked as a saved shortcut on the page's on-screen keyboard (Settings, Virtual Keyboard, Shortcuts), it went through all monitors, each monitor and back. Why the pressed keys did not arrive is not known. The left Alt key counts, since the right one types characters on many layouts.

The service catches the keys (`crates/agent/src/shortcut.rs`). It keeps Ctrl, Alt and Shift back until the next key, click or turn of the wheel shows what they are for, or for 700 ms at most, and then passes them on in the order they were pressed. Of the shortcut itself the desktop gets nothing. Modifiers it already knew of are let go before the view changes.

On GNOME, `all` is one stream from Mutter's `RecordArea`, over the rectangle that covers the monitors, scaled down to fit 3840x2160. With monitors of different scales Mutter draws the picture at the largest one. A position from the viewer is turned into a monitor and a pixel on it. It goes in through a stream of that monitor, which is in the same session and whose pictures nobody takes, because the area's own stream rounds positions to whole units of the desktop. Where no monitor is, the nearest one counts.

GNOME holds up a pointer that crosses from one monitor to another beside the top bar, also one that is told where to go. So on the way to another monitor the pointer first goes to a place clear of the edges.

On GNOME, changing the view opens a new session with Mutter and takes 0.38 to 0.48 s. When monitors come, go or move, the picture follows in 1.1 to 1.2 s. If the monitor shown is gone, the primary is shown until it is back.

Two monitors of 2560x1440 in one picture, sent as 3840x1080, against one of them, with `nvh264enc` at 60 pictures a second:

| | On screen to received | Encoding | Memory |
|---|---|---|---|
| Both | 5.3 / 6.1 | 4.9 / 5.7 | 329 MB |
| One | 4.3 / 4.6 | 4.0 / 4.2 | 322 MB |

A block of text that changes 30 times a second costs 5.0% of a core for both and 4.8% for one. Both still, they cost under 1%.

The pointer was at most half a unit off, which is as fine as the test can tell, in both views and five layouts: side by side, one lower than the other, one above the other, at scales 1, 1.5 and 2, and with one monitor turned. Mutter 51 refuses a layout with gaps or one that does not begin at 0, 0, so those are only covered by unit tests. No label names the view in the picture, since that would need a drawing step before the encoder.

## Other desktops

None of these is built.

- KDE Plasma and other Wayland desktops: the RemoteDesktop and ScreenCast portals (`org.freedesktop.portal`), joined in one session. The person has to allow it in a dialog once, and a restore token can keep that. Input goes through libei or the portal's own calls. Desktops whose portal has no RemoteDesktop can be shown but not controlled.
- X11 sessions: XDamage and XShm (or NVIDIA's capture library) for the picture, XTEST for input, XFixes and selections for the pointer and the clipboard, and the user's `DISPLAY` and `XAUTHORITY`. The lock screen is an ordinary window there, so it could be shown and typed into.

## Testing

`crates/desktop/examples/private_session/run.sh` starts a GNOME Shell of its own, with its own buses, PipeWire, settings and runtime directory, so nothing reaches the desktop it is started from. The client plays the service, decodes the frames and checks them against a test window.

    cargo build -p desktop --bins --examples
    crates/desktop/examples/private_session/run.sh <new directory> 1920x1080 \
      target/debug/examples/private_session target/debug/unifi-remote-agent-desktop \
      crates/desktop/examples/private_session/target.js [--codec h265] [--encoder vah265enc] picture typing

The tests are `picture`, `still`, `keyframe`, `bitrate`, `rate`, `latency`, `cost`, `typing`, `capslock`, `unicode`, `pointer`, `buttons`, `clipboard`, `viewport`, `release`, `killed`, `terminated`, `stopped`, `locked`, `monitors`, `views`, `aim`, `across` and `switches`. `monitors` and the last four need a second monitor, which `MONITORS="1280x720"` adds. `--monitor all` shows all of them in the other tests, and `SOURCES` sets the keyboard layouts.

Screen sharing has tests of its own, with a browser as the viewer and a program that reads and presses the windows as a screen reader does. Both need Docker, and the second one `/dev/kvm`:

    tests/e2e/sharing-private.sh <built programs> <browser>     # a GNOME session in a container
    TEST=sharing tests/vm/connect/run.sh ubuntu <packages, mock, mock-helper and mock-console> \
      <the same> <browser> <work directory>                      # GDM, a lock screen and Remote Desktop
