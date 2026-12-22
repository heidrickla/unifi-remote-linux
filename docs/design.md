# unifi-remote-linux: design

A UniFi Remote Desktop agent for Linux, so a Linux computer can be opened from Site Manager like a Windows or Mac one. It works on a desktop such as Ubuntu and on a server that only has a text console.

The repository ships no Ubiquiti code or files.

## Shape

One Rust binary, `unifi-remote-agent`, run as a systemd system service. It holds the credential, the relay connection and the WebRTC session. What the viewer sees comes from a screen source, chosen when a session starts:

| Source | When | Picture | Input |
|---|---|---|---|
| `desktop` | a graphical session is active on the seat (GNOME on Wayland first) | Mutter's screen cast through PipeWire, encoded by GStreamer (NVENC, VA-API, then x264 or OpenH264) | Mutter's remote desktop interface |
| `console` | otherwise, and always on a machine without a desktop | a terminal drawn by the agent and encoded with OpenH264 | keys become terminal input |

The desktop source runs in a helper process as the signed-in user (same binary, `helper-desktop`), started by the service, talking over a socket pair: encoded frames up, input and targets down. The console source starts `/bin/login` on a new pseudo-terminal, so the machine asks for a user and password exactly as its own console does, and hangs that login up when the session ends. The terminal's columns and rows follow the viewer's window.

## One app for everything UniFi Endpoint does

Nobody should have to install two apps, so this one replaces UniFi's own Linux app and needs nothing from it. It covers what UniFi Endpoint 4.1.3 for Windows, 4.4.1 for macOS and 1.1.7 for Linux do between them:

| Feature | UniFi's Linux 1.1.7 | Here |
|---|---|---|
| Remote Desktop (unattended, from Site Manager) | no | yes |
| Sign-in to a workspace, several sites, single sign-on | yes | yes, desktop and terminal |
| One-click VPN, split VPN, VPN sessions with MFA | yes | yes |
| One-click WiFi | yes | yes, through NetworkManager |
| Wired sign-in (802.1X) | present but switched off | yes, through NetworkManager |
| File access on UniFi drives | mounts folders | opens the same folders; no offline sync, because it uses a private interface that is still changing |
| Private resources behind the VPN (zero trust) | no | yes |
| Screen sharing a person accepts, with optional control | yes | yes, on the same capture code as Remote Desktop |
| Workspace certificate for SSL inspection | yes | yes, asked for each time, never silent |
| Support file, report an issue | yes | support file; it is shown before it is sent |
| Usage analytics | Windows only | none |

Everything that makes sense without a desktop also works from the command line, so a server can use the VPN and Remote Desktop with no graphical packages installed. When UniFi's own app is installed too, setup says that both would manage the same VPN and WiFi and offers to remove it; it never removes it unasked.

## Two services, and a part for drives

What a sign-in brings runs apart from Remote Desktop, in processes of its own, so that a right one part needs is not given to another and a fault in one never ends a session of the other.

| Unit | Runs | Rights |
|---|---|---|
| `unifi-remote-agent.service` | Remote Desktop, when it was set up | as before: nothing was added |
| `unifi-remote-connect.service` | the sign-ins, both VPNs, WiFi and wired sign-in, the cloud, certificates, once somebody signs in | CAP_NET_ADMIN and CAP_NET_BIND_SERVICE; writes its own folders and the system's certificate folders |
| `unifi-remote-drives.service` | mounting for the computer's own drives, while one is connected | CAP_SYS_ADMIN and two to reach files; no view of the files of its own, since a mount must be seen by everyone |
| `unifi-remote-session.service` | in the desktop session of a person who signed in: their keyring, their drives through GVFS, notices | the person's own |

The service for sign-ins holds every credential. The drives' unit is told the password of the drive it mounts, and before it sends that anywhere it asks the service whether the address is really the site's console. When the service is killed, systemd runs `unifi-remote-agent clean-up`, which takes the VPN down; NetworkManager keeps WiFi and wired connections by itself.

What a person chose (a VPN, networks, drives) is kept and connected again after a restart. For the computer's own account that happens before anyone signs in. Signing out removes the sign-in and all of it. An administrator's settings for managed computers can connect a VPN or WiFi at the start.

A site's certificate authority lets its owner read encrypted traffic, so three things have to come together: the site offers it, the person says yes to its fingerprint with "no" as the default, and an administrator confirms, each time. It goes with the sign-in, when the site takes it back, and with the package.

## For other people too

Nothing here may assume particular machines, names, networks or tools. A person who has never opened a terminal can use it on a desktop: a small settings window in the app menu with pairing, the password switch, who is connected, Stop, turning it off, and the sign-ins to sites with everything they connect. A server is set up with one guided command, `sudo unifi-remote setup`. Both do the same things through the service, which checks who may ask: root, or a member of `sudo` or `wheel` after polkit agrees. Messages are plain words that say what to do next.

The window is called "Unofficial UniFi Remote", because the app menu shows a name and nothing else. It is a client of the two control sockets and decides nothing itself: what a setup asks, plans and says comes from the code of `unifi-remote setup`. Beside it a tray icon, where the desktop has a tray, shows who is connected and has Stop and the choice between full control and only watching. Everything in it is in the window too, since GNOME has no tray of its own.

It uses GTK 4 with libadwaita, because Ubuntu 24.04 and later, Debian 13 and Arch have both as system libraries, so the program needs nothing of its own beside them, looks at home on GNOME, follows light and dark, and is read by screen readers. Qt would fit KDE better but needs C++ in the build, a web view is far larger, and the toolkits written in Rust draw a look of their own and are weaker with screen readers.

## A locked screen

GNOME ends a program's remote session when the screen locks. Remote Desktop is mostly wanted when nobody is there, so a locked screen cannot be a dead end. When the helper reports `screenLocked`, the service keeps the viewer connected and shows its own page, drawn like the text console: the computer's name, "The screen is locked", and a password box for the signed-in user. The service checks the password through PAM (service file `unifi-remote-agent`, with its own limit on tries), asks logind to unlock that session, and starts the desktop source again. A wrong password never unlocks, and what is typed is never logged. The screen locks again when the viewer leaves, if it was locked when they came. The same page covers a session that is locked when the viewer connects. At a login screen with nobody signed in, the text console's login is offered, because a graphical login needs the display manager's help.

Shown by a test with the installed packages, GDM, GNOME 51 and the real logind in a virtual machine (`tests/vm/desktop.mjs`): the page replaces the desktop when the screen locks, a wrong password leaves it locked, the right one brings the desktop back in the same session, and a screen that was locked when the viewer came is locked again after they leave. Three wrong passwords end the session, and what was typed is not in the journal (`tests/e2e/root.mjs`).

## Rules

- A person must sign in on the console source. On the desktop source the viewer gets the session as it is, locked or not, as on Windows.
- The connection password is optional. Setup asks once, says in one sentence what it protects against, and takes no for an answer; it can be set, changed or removed at any time. When Site Manager asked for one, setup requires it. Nothing nags about it afterwards.
- A notification shows on the desktop when someone connects and leaves. `unifi-remote-agent stop` ends a session and refuses new ones for five minutes; `close` refuses them until `open`.
- The agent names itself honestly: platform `linux`, its own version and its own User-Agent. If the backend refuses that, stop and report it; do not pretend to be another platform.
- Every session is written to the journal: who, from where, which source, when, how it ended. Never keys, text, clipboard contents or credentials.
- The credential, the access key and any token never reach a log, an argument list or a child's environment.

## Installer

- One package per system: `.deb` for Debian and Ubuntu, an Arch package, for x86-64 and arm64. Programs in `/usr/bin`, units and polkit rules where the system expects them. Double-clicking the `.deb` in the software center works.
- `install.sh` for everyone else: it detects the system, downloads the release, checks its SHA-256, installs the package and starts the guided setup. It says what it will do first and works from local files too, with no network.
- The guided setup, `unifi-remote setup`, asks in plain words, with a sensible default for each answer: what to turn on (remote desktop, VPN, WiFi, files), the pairing code or link, the optional connection password, and whether to remove UniFi's own app when it is there. It shows everything it will change and changes nothing until the person confirms. Running it again changes one answer without starting over. On a desktop the settings window asks the same questions, from the same code.
- `--answers <file>` runs the setup unattended. The pairing code and password come from stdin or a file only root can read, never from the command line.
- A server and a desktop use the same package, `unifi-remote`, which needs no graphics. Everything that does is in a second one, `unifi-remote-desktop`: the settings window with the tray icon, the desktop helper with its GStreamer packages, and the question of screen sharing. `install.sh` adds it wherever there is a desktop. Only GNOME can be shown so far, so in any other desktop a viewer gets the text console, also with that package.
- Removing the package stops everything and leaves nothing running; purging it also removes the pairing and settings. An upgrade keeps them.

## Approval for screen sharing

Asking works as in Windows: a countdown of 30 seconds, and then the request is allowed, so that a person can reach their own running apps while they are away.

- A request shows who asks, why and for how long, with Allow, Refuse and a visible 30 second countdown. Refuse always wins, and it ends the request at once. When nobody answers, the request is allowed at the end of the countdown. A request for control gets a countdown of its own.
- One setting changes what silence means: allow (the default) or refuse. Setup asks it in one sentence, and a managed setup can fix it.
- Only silence at a working question counts. When the question could not be shown, because no desktop session runs or the question's window failed, the request is refused with the reason.
- A locked screen stays locked. The countdown runs, and after it the viewer gets the password page, as in Remote Desktop. Silence never replaces the password.
- During a session the person sees that the screen is shared and by whom, and can stop it with one click. A record says for each session whether a person allowed it or the countdown did.
- Remote Desktop needs nobody at the computer, so it has no such question.

### Who holds a shared screen

A shared screen needs three things that do not belong together: the sign-in, over which requests come; the rules and the settings, which must hold whatever a window does; and the desktop itself. They are divided so that no service gets a right it did not have:

| Part | Holds | Runs as |
|---|---|---|
| `unifi-remote-connect.service` | the sign-in and the connection to the site's cloud, the settings, who asks and what was answered, the countdown that counts, the journal | the service, with the rights in the table above |
| `unifi-remote-session.service` | the WebRTC connection to the viewer, the programs that capture the screen, take input and show the windows, and the password page of a locked screen | the person, in their desktop session |

- The picture never passes through a service. The person's own process captures what that person can see anyway, and Mutter gives it to nobody else.
- The two talk over the control socket (`attach` as `screen`). The credentials of the relay servers go that way, for one connection; the sign-in itself does not.
- Remote Desktop's service takes no part. It may not even run for somebody who only signed in, and it needs root to be there before anyone signs in. Its code does: the capture, the connection, the password page and the shortcut for the next monitor are the same.
- A viewer's input goes from the connection to the service and back before it is used, because the service knows whether control was given, is paused or was taken back.
- When either part ends, so does the session. The service then tells the viewer; the person's part locks a screen again that the viewer had unlocked.
- The question and the window that names the viewer are a program of their own, `unifi-remote-agent-question`. A crash in a window takes nothing with it, and a window that is gone is no silence: the request is refused.
- Those windows go through X11, also on Wayland. Only there can a program ask to stay above other windows and on every workspace without taking the keyboard. Under Wayland a window gets above a full screen program only by being the active one, and then the next key typed would answer the question.
- The picture has the desktop's own indicator as well, whose stop works too.
- A screen that is only asleep is woken for the question, with a movement of the mouse that ends where it began. A locked one is not.

GNOME does not say whether the person or the viewer moved the mouse, so a viewer in control is not paused while the person uses it. The person takes control back with one click instead.

## Only watching

- Screen sharing starts as view only. Control is a second request with its own question.
- Remote Desktop has a setting per computer: full control (the default) or view only. View only is a state the protocol has: the agent leaves `control`, `clipboard` and `ctrlAltDel` out of `hello`, and it drops any input that arrives all the same. It can be changed from the window, the tray icon and the command line, and takes effect at once for a session that is open.
- Watching must not disturb: no pointer movement, no resizing of the desktop to the viewer's window, no clipboard.
- A locked screen cannot be watched, since GNOME shows it to nobody. On the password page a viewer may type even in view only, because that input goes to our page and never to the desktop. A session that opens on that page therefore lists `control` in `hello`, and one that opens on the desktop does not. What Site Manager's page does with a `hello` without `control` is not known: if it then sends no keys at all, a screen that locks during such a session is opened by connecting again. A change from watching to full control may need the same, since `hello` is sent once.
- To the helper of a session that only watches, the service says so when it starts it, and the helper then asks GNOME for a picture without input. Changing the setting during a session starts the helper again, which also lets go of keys that are down. The text console keeps running, so that a login is not lost, and gets no input.
- Watching can last all day. Our side ends no session for being idle, a session that lasts days uses no more memory than one that lasts minutes, and a network change or a sleeping laptop at the viewer's end is survived where WebRTC allows it: tested, breaks of up to 20 seconds are, and one of a minute is not, because the browser and the service both give the connection up by then. The service has no way to offer a new connection in the same session. When UniFi's relay is lost, an open session goes on for two minutes (`relayGrace`), which is long enough for the service to come back; UniFi's own agents end it at once. The bitrate has a ceiling the person can set, for a work or mobile network. TURN over TCP and TLS matters here, because office networks often block UDP.

## Several monitors

- One shortcut in the viewer steps through the monitors one at a time and then all of them side by side in one picture. The service acts on it and the desktop never sees it.
- A setting names what a session starts with: the primary monitor, a named one, or all of them. It also serves a viewer that only watches, whose keys may not arrive.
- The combined picture is one GNOME recording of the area that covers the monitors, scaled to fit 3840x2160. The pointer lands where it is seen on every monitor, at each monitor's own scale.
- A separate window for each monitor is left out: Site Manager's page plays one video track.
