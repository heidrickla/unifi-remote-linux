import QtQuick
import Quickshell
import qs.Commons
import qs.Ui

// UniFi Remote Desktop and VPN. Left click opens the panel, right click switches the VPN.
Panel {
  id: root
  moduleName: "io.github.mattvv.unifi-remote"
  ipcTarget: "io.github.mattvv.unifi-remote"
  manageIpc: false

  readonly property color foreground: barForeground
  readonly property color dim: Qt.darker(foreground, 1.55)
  readonly property color urgent: bar ? bar.urgent : Color.urgent
  readonly property string fontFamily: bar ? bar.fontFamily : Style.font.family
  // Another folder is for tests.
  readonly property string run: settings && settings.run ? String(settings.run) : "/run"

  readonly property var remote: desk.status
  readonly property var session: remote && remote.session ? remote.session : null
  readonly property bool paired: !!remote && remote.connection !== "unpaired"
  readonly property bool blocked: !!remote && (remote.closed === true || !!remote.stoppedUntil)

  // The person's own account and, for an administrator, the computer's.
  readonly property var accounts: signIns.status && signIns.status.accounts ? signIns.status.accounts : []
  readonly property bool signedIn: accounts.some(one => (one.sites || []).length > 0)
  // The account whose VPN is on. The computer has one VPN at a time.
  readonly property var account: accounts.find(one => one.vpn && one.vpn.mine !== false && one.vpn.phase !== "off")
    || accounts[0] || null
  readonly property var vpn: account && account.vpn ? account.vpn : null
  readonly property string phase: vpn ? String(vpn.phase) : "off"
  readonly property var vpns: {
    const found = []
    for (const owner of accounts)
      for (const site of owner.sites || [])
        for (const one of site.vpns || [])
          if (one.usable !== false)
            found.push({ computer: owner.computer === true, site: site.site, siteName: String(site.name || ""),
              id: one.id, name: String(one.name || "VPN") })
    return found
  }

  property string problem: ""

  function connectVpn(one) {
    problem = ""
    signIns.ask({ command: "vpnConnect", computer: one.computer, site: one.site, vpn: one.id })
  }

  function disconnectVpn() {
    problem = ""
    signIns.ask({ command: "vpnDisconnect", computer: !!account && account.computer === true })
  }

  function switchVpn() {
    if (phase !== "off") disconnectVpn()
    else if (vpns.length === 1) connectVpn(vpns[0])
    else open()
  }

  function tellDesk(command) {
    problem = ""
    desk.ask({ command: command })
  }

  function clock(seconds) {
    return Qt.formatTime(new Date(seconds * 1000), "h:mm AP")
  }

  function deskText() {
    if (!remote) return "The service is not running"
    if (session) return session.source === "desktop" ? "Seeing your desktop" : "Using a text console"
    if (!paired) return "Not paired with Site Manager"
    if (remote.closed) return "Blocked until you allow it"
    if (remote.stoppedUntil) return "Paused until " + clock(remote.stoppedUntil)
    if (remote.connection === "online") return "Ready, nobody is connected"
    return remote.problem ? String(remote.problem) : "Connecting to UniFi"
  }

  function vpnText() {
    if (!signedIn) return "Not signed in to a site"
    if (phase === "off") return vpns.length === 0 ? "This site offers no VPN" : "Off"
    if (phase === "connected") return "Connected" + (vpn.name ? " to " + vpn.name : "")
    if (phase === "sign_in") return "Waiting for you to sign in"
    return phase === "reconnecting" ? "Reconnecting" : "Connecting"
  }

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight
  onOpenedChanged: if (opened) problem = ""

  ShellIpc {
    target: root.ipcTarget
    function open(): void { root.open() }
    function close(): void { root.close() }
    function toggle(): void { root.toggle() }
    function switchVpn(): void { root.switchVpn() }
    function stop(): void { root.tellDesk("stop") }
    function status(): string { return root.deskText() + "; VPN: " + root.vpnText() }
  }

  Feed {
    id: desk
    path: root.run + "/unifi-remote-agent/control"
    onFailed: message => root.problem = message
  }

  Feed {
    id: signIns
    path: root.run + "/unifi-remote-linux/control"
    onFailed: message => root.problem = message
  }

  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    tooltipText: root.session ? "UniFi Remote: someone is connected" : "UniFi Remote"
    iconComponent: Component {
      UnifiIcon {
        // Someone who sees the screen must be noticed.
        color: root.session ? root.urgent
          : root.phase === "connected" || (root.remote && root.remote.connection === "online") ? button.foreground
          : Qt.darker(button.foreground, 1.55)
      }
    }
    onPressed: mouseButton => {
      if (mouseButton === Qt.RightButton) root.switchVpn()
      else root.toggle()
    }
  }

  // Names and messages come from UniFi and from viewers.
  component Line: Text {
    textFormat: Text.PlainText
    color: root.foreground
    font.family: root.fontFamily
    font.pixelSize: Style.font.body
    wrapMode: Text.Wrap
    elide: Text.ElideRight
    maximumLineCount: 3
  }

  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    open: root.opened
    focusTarget: panel.loadedContent
    contentWidth: panel.fittedContentWidth(Style.space(340))
    contentHeight: panel.fittedContentHeight(panel.loadedContentHeight, Style.space(560))

    content: PanelKeyCatcher {
      implicitHeight: column.implicitHeight
      onCloseRequested: root.close()
      onTabRequested: direction => {
        if (root.bar && typeof root.bar.switchPanelFrom === "function") root.bar.switchPanelFrom(root, direction)
      }

      Column {
        id: column
        width: parent.width
        spacing: Style.space(12)

        PanelSectionHeader {
          width: parent.width
          text: "REMOTE DESKTOP"
          foreground: root.foreground
          fontFamily: root.fontFamily
        }

        Column {
          width: parent.width
          spacing: Style.space(4)

          Line {
            visible: !!root.session
            width: parent.width
            color: root.urgent
            text: root.session ? String(root.session.viewer || "Someone") + " is connected" : ""
          }
          Line {
            width: parent.width
            color: root.session ? root.dim : root.foreground
            text: root.deskText() + (root.session ? " since " + root.clock(root.session.since) : "")
          }
          Line {
            visible: root.paired && root.remote.password === false
            width: parent.width
            color: root.dim
            text: "No connection password is set"
          }
        }

        Row {
          visible: root.paired
          spacing: Style.space(8)

          Button {
            visible: !!root.session
            text: "Stop"
            bordered: true
            foreground: root.urgent
            fontFamily: root.fontFamily
            tooltipText: "End it and pause for five minutes"
            onClicked: root.tellDesk("stop")
          }
          Button {
            text: root.blocked ? "Allow" : "Block"
            bordered: true
            foreground: root.foreground
            fontFamily: root.fontFamily
            tooltipText: root.blocked ? "Let people connect again" : "Let nobody connect until you allow it"
            onClicked: root.tellDesk(root.blocked ? "open" : "close")
          }
        }

        PanelSeparator { width: parent.width; foreground: root.foreground }

        PanelSectionHeader {
          width: parent.width
          text: "VPN"
          foreground: root.foreground
          fontFamily: root.fontFamily
        }

        Line {
          width: parent.width
          text: root.vpnText()
        }
        Line {
          visible: !!root.vpn && !!root.vpn.message && root.phase !== "connected"
          width: parent.width
          color: root.dim
          text: root.vpn ? String(root.vpn.message || "") : ""
        }

        Repeater {
          model: root.vpns

          Item {
            id: row
            required property var modelData
            readonly property bool on: root.phase !== "off" && !!root.vpn
              && root.vpn.vpn === modelData.id && root.vpn.site === modelData.site
              && root.account.computer === modelData.computer
            width: column.width
            height: Math.max(name.implicitHeight, toggle.implicitHeight) + Style.space(6)

            Line {
              id: name
              anchors.verticalCenter: parent.verticalCenter
              width: parent.width - toggle.width - Style.space(12)
              maximumLineCount: 1
              text: row.modelData.name + (row.modelData.siteName ? "  ·  " + row.modelData.siteName : "")
            }
            ToggleSwitch {
              id: toggle
              anchors.right: parent.right
              anchors.verticalCenter: parent.verticalCenter
              checked: row.on
              onToggled: row.on ? root.disconnectVpn() : root.connectVpn(row.modelData)
            }
          }
        }

        Line {
          visible: root.problem !== ""
          width: parent.width
          color: root.urgent
          text: root.problem
        }

        PanelSeparator { width: parent.width; foreground: root.foreground }

        Row {
          spacing: Style.space(8)
          Button {
            text: "Settings"
            bordered: true
            foreground: root.foreground
            fontFamily: root.fontFamily
            onClicked: {
              root.close()
              Quickshell.execDetached(["uwsm-app", "--", "unifi-remote-window"])
            }
          }
          Button {
            text: "Site Manager"
            bordered: true
            foreground: root.foreground
            fontFamily: root.fontFamily
            tooltipText: "Control your other computers"
            onClicked: {
              root.close()
              Quickshell.execDetached(["xdg-open", "https://unifi.ui.com"])
            }
          }
        }
      }
    }
  }
}
