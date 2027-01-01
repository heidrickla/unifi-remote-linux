# UniFi for Linux (unofficial)
[Northstar for macOS](macOS/README.md) is an experimental native Remote Desktop host contributed by [MephistoJB](https://github.com/MephistoJB). It uses the same Rust protocol core. Linux retains the full suite below.

| Platform | Host features |
|---|---|
| Linux (x86-64 / ARM64) | Remote Desktop, VPN, WiFi, drives, attended screen sharing |
| macOS 15+ (Intel / Apple Silicon) | Main-display Remote Desktop, view-only or input control, optional connection password; no console, lock-screen control, clipboard, VPN, WiFi, drives or attended sharing |

One Linux app for what UniFi Endpoint does on Windows and macOS: open the computer from UniFi Site Manager, join the site's VPN and WiFi, reach its drives, and share the screen.

It works on a desktop and on a server that only has a text console.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/remote-desktop-dark.png">
  <img alt="The page for Remote Desktop, with somebody connected" src="docs/screenshots/remote-desktop.png" width="600">
</picture>

## Install

On macOS, see [Northstar installation and verification](macOS/README.md). On Debian, Ubuntu or Arch Linux:

    curl -fsSLO https://github.com/heidrickla/unifi-remote-linux/releases/latest/download/install.sh
    sudo sh install.sh

It checks the packages against their checksums, installs the one that fits, and asks what you want set up. Where there is a desktop it adds the settings window. Run the same command again to update; your pairing and settings stay.

For Remote Desktop, the setup asks for a code. Make it in Site Manager: Clients, this computer, UniFi Remote Desktop, Set Up Anyway. Then open the computer from the same place.

## What it does

| Feature | |
|---|---|
| Remote Desktop | Opens the GNOME or Hyprland desktop, or a text console where there is no desktop. Full control or view only, several monitors, clipboard, an optional connection password. A locked screen asks for your password. |
| VPN | One click or one command. Split VPN to several places at once, and sites that ask for a second factor. |
| WiFi and wired sign-in | Through NetworkManager. |
| Drives | Mounts UniFi drives as folders. |
| Screen sharing | Someone in your organization asks to see your screen, and you have 30 seconds to allow or refuse. No answer allows it, unless you change that. |

Everything that needs no screen also works from the command line.

## The window

Open "Unofficial UniFi Remote" from the app menu. It sets the computer up, shows who is connected with a button to stop them, and signs in to UniFi sites. Ubuntu and KDE also get a tray icon.

With several monitors, Ctrl+Alt+Shift+D in the viewer goes from one to the next and then to all of them. If your computer keeps those keys to itself, add them in Site Manager's viewer under Settings, Virtual Keyboard, Shortcuts.

Under Remote Desktop, set Streaming priority to Balanced, Lower latency, or Higher quality. The next connection uses your choice. Lower latency favors rapid updates while typing or dragging. Higher quality spends more of the available bandwidth on each picture.

For a 5120×1440 desktop, choose HEVC or AV1 under Preferred codec, select all monitors and expand the viewer to full size. The encoder and viewer both need to support that width. Automatic uses H.264 and fits a 32:9 desktop into 3840×1080. [How the agent chooses a size and recovers from congestion](docs/desktop.md#streaming-priorities-and-recovery).

## Commands

    sudo unifi-remote setup             # change what is set up
    unifi-remote status
    sudo unifi-remote monitor all       # start with every monitor
    sudo unifi-remote tune --priority quality
    unifi-remote login                  # sign in to a site with an invitation or organization name
    unifi-remote vpn connect            # add --split for several places at once
    unifi-remote wifi join
    unifi-remote wired on
    unifi-remote drives mount <name>
    unifi-remote sharing on
    unifi-remote logout                 # removes everything that came from the site

For VPN or WiFi before anyone signs in to the computer, use `sudo` or add `--computer`.

## Requirements

- Debian, Ubuntu or Arch Linux with systemd; tested on Debian 13, Ubuntu 26.10 and Arch Linux. x86-64, and arm64 on Debian and Ubuntu.
- GNOME on Wayland or Hyprland for Remote Desktop. Hyprland 0.56.2 and 0.57.2 have been tested. See [capture, control and lock screen requirements](docs/desktop.md#hyprland). Other desktops use the text console.
- GNOME for screen sharing.
- NetworkManager for WiFi and wired sign-in.
- A UniFi site you may manage, or an invitation to one.

## Optional Omarchy widget

On Omarchy, the [native Arch package](docs/development.md#omarchy) adds a Quickshell widget in place of the tray icon. It includes the app and the desktop helper. Use it instead of the two standard Arch packages if you want the widget. Hyprland also works without it.

Run `unifi-remote-bar` in your desktop session. Click the icon to see who is connected, stop the session, block or allow new connections, choose a VPN or open Settings. Right-click to disconnect your VPN or connect the only available VPN. If you need to choose, the panel opens.

## Remove

`sudo apt purge unifi-remote` removes it with its pairing; `sudo apt remove unifi-remote` keeps the pairing. On Arch Linux, use `sudo pacman -Rc unifi-remote`.

## Build it yourself

[docs/development.md](docs/development.md) says how to build and test the packages, and [docs/design.md](docs/design.md) how the parts fit together.

## To Ubiquiti

Please steal this code. If any of it helps you ship Linux support in UniFi Endpoint, take it: all of it or a few lines, in open or closed source. The MIT license already allows that, and the only thing it asks is that you keep the copyright notice with the parts you copy. An official Linux version would be the best outcome for this project.

## Not affiliated

This is an independent project. Ubiquiti does not make, support or endorse it, and a change on their side can break it. UniFi and Ubiquiti are trademarks of Ubiquiti Inc. The repository holds none of their code or files, and the app names itself honestly to their service: as this app on the actual host platform.

## License

[MIT](LICENSE)
