import QtQuick
import Quickshell.Io

// Follows the status of one control socket (docs/control.md) and sends requests to it.
Item {
  id: root

  property string path: ""
  // The last status, or null while the service does not answer.
  property var status: null
  signal failed(string message)

  visible: false

  function ask(request) {
    one.createObject(root, { request: JSON.stringify(request) + "\n" })
  }

  Socket {
    id: feed
    path: root.path
    connected: root.path !== ""
    onConnectedChanged: {
      if (connected) {
        write('{"command":"watch"}\n')
        flush()
      } else {
        root.status = null
      }
    }
    parser: SplitParser {
      onRead: line => {
        try {
          const answer = JSON.parse(line)
          root.status = answer.ok ? answer.status : null
        } catch (error) {
          root.status = null
        }
      }
    }
  }

  // The socket for sign-ins is there only while someone is signed in.
  Timer {
    interval: 5000
    repeat: true
    running: root.status === null && root.path !== ""
    onTriggered: {
      feed.connected = false
      feed.connected = true
    }
  }

  // A watching connection takes no requests, so each has its own.
  Component {
    id: one
    Socket {
      id: socket
      property string request: ""
      property bool answered: false
      path: root.path
      Component.onCompleted: connected = true
      onConnectedChanged: {
        if (connected) {
          write(request)
          flush()
        } else if (answered) {
          destroy()
        }
      }
      parser: SplitParser {
        onRead: line => {
          socket.answered = true
          try {
            const answer = JSON.parse(line)
            if (!answer.ok) root.failed(String(answer.message || "That did not work."))
          } catch (error) {
            root.failed("The service gave an answer that makes no sense.")
          }
          socket.connected = false
        }
      }
    }
  }
}
