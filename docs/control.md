# The control sockets

There are two, one for each service. This file describes the one for Remote Desktop first, then [the one for sign-ins](#the-socket-for-sign-ins).

# The socket for Remote Desktop

The service listens on `/run/unifi-remote-agent/control` (another path with `--control`). The command line and the settings window use it, and any other program may.

It is a Unix stream socket. A request is one JSON object on one line, at most 64 KiB, with no property twice. The answer to each is one JSON object on one line, in the order of the requests. A connection stays open for as many requests as the caller has, except after `watch`.

## Who may ask

The service reads the caller's user from the socket.

- root, and the user the service runs as: everything.
- a member of `sudo` or `wheel`: `status` and `watch` at once; `stop` and `close` after polkit agrees to the action `org.unifi-remote-linux.stop`, which it does without asking in an active local session; everything else after it agrees to `org.unifi-remote-linux.manage`. Polkit asks on the person's own screen, so an answer can take up to two minutes. A yes to `manage` counts for a few minutes in an active local session.
- anyone else: nothing.

## Answers

`{"ok": true}` with what the request adds to it, or

```json
{"ok": false, "error": "wrongDevice", "message": "This setup code was made for another computer. ..."}
```

`message` is a sentence for the person. `error` is for programs:

| `error` | Meaning |
|---|---|
| `badRequest` | not JSON, or not a request in this file |
| `notAllowed` | the caller does not administer this computer |
| `notConfirmed` | polkit said no, was dismissed, is missing or got no answer |
| `badCode` | not a setup code or link |
| `codeRefused` | the code has expired, was used or is unknown |
| `wrongDevice` | the code was made for another computer |
| `tooManyTries` | wait and try again; the message says how long when it is known |
| `passwordRequired` | Site Manager asked for a connection password; see `pair` |
| `noCode` | `pair` without a code when none is waiting |
| `alreadyPaired`, `notPaired` | as they say |
| `busy` | another caller is pairing now |
| `badPassword` | does not keep to the rules below, or is an access key with a typing error |
| `revoked`, `refused` | UniFi does not accept this computer or this request |
| `tryLater` | UniFi could not be reached or could not answer |
| `storage`, `internal` | the service itself failed; its journal says more |

## Requests

| Request | Does | Adds to the answer |
|---|---|---|
| `{"command": "status"}` | nothing | `status` |
| `{"command": "watch"}` | sends the status now and again after every change, one line each, until the caller closes the connection or sends anything | `status` |
| `{"command": "pair", "code": "..."}` | pairs with a code or link from Site Manager | |
| `{"command": "pair"}` | goes on with the code that was waiting for a password | |
| `{"command": "unpair"}` | ends the session and forgets the pairing. The computer stays listed in Site Manager until it is removed there | |
| `{"command": "passwordSet", "password": "..."}` | sets the connection password: 12 to 64 characters with an upper case letter, a lower case letter, a digit and a symbol, or an access key in its written form | `accessKey`, except while a pairing waits for it |
| `{"command": "passwordGenerate"}` | makes one | `accessKey` |
| `{"command": "passwordRemove"}` | connects without one | |
| `{"command": "source", "source": "auto"}` | what a viewer sees: `auto`, `desktop` or `console` | |
| `{"command": "monitor", "monitor": "primary"}` | what a session with the desktop starts with: `primary`, `all` for every monitor in one picture, or a monitor's connector, such as `DP-1`. A connector that is not there means the primary. Ctrl+Alt+Shift+D in the viewer's window goes on to the next one, for that session only, also for a viewer that only watches | |
| `{"command": "viewOnly", "on": true}` | whether a viewer may only watch. Counts at once, also for a session that is open. One that began as watching may have to connect again before Site Manager sends its input | |
| `{"command": "maxBitrate", "bits": 2000000}` | the most video to send, in bits per second and at least 100000, whatever the viewer asks for; without `bits` there is no limit. Counts at once | |
| `{"command": "tune", ...}` | what can make the connection faster, below; only what is given changes | |
| `{"command": "stop"}` | ends the session and refuses new ones for five minutes | |
| `{"command": "close"}` | ends the session and refuses new ones until `open`, also after a restart | |
| `{"command": "open"}` | lifts `stop` and `close` | |

`source`, `monitor`, `tune` and the password count from the next session, except `relayGrace`, which counts at once.

`tune` takes any of these:

| Property | Meaning |
|---|---|
| `codec` | the video codec to offer beside plain H.264: `auto`, `h264`, `h265` or `av1`. `auto` offers plain H.264 only, for now |
| `formatLine` | whether the offer describes H.264 with an `fmtp` line. UniFi's own agents leave it out |
| `pacing` | whether a large frame leaves over a moment instead of all at once |
| `playoutDelay` | whether to ask the browser to show frames without smoothing them |
| `arrivalEstimate` | whether to follow the bandwidth that packet arrival times show, when the browser reports them |
| `relayGrace` | for how many seconds, up to 300, a session goes on when only UniFi's relay is lost: 120 unless changed, 0 to end it at once as UniFi's own agents do |

`accessKey` is the connection password in its written form, 28 characters in groups of four. It is given once, in this answer, and never again. A generated one is what the person types in Site Manager when they connect. A password of their own they type there as it is; its key does the same, should Site Manager not take the password.

A password of one's own is tied to the pairing: it can be set only while the computer is paired or a pairing waits for it, and `unpair` removes it. A generated one stays.

When Site Manager asked for a connection password and none is set, `pair` answers `passwordRequired`. The code is used up by then, but the service remembers it for 14 minutes: send `passwordSet` or `passwordGenerate`, then `pair` without a code.

## Status

```json
{"version": "0.1.0", "connection": "online", "deviceId": "aa:bb:cc:dd:ee:ff", "password": true,
 "source": "auto", "monitor": "primary", "viewOnly": false, "maxBitrate": null, "closed": false,
 "performance": {"codec": "auto", "formatLine": true, "pacing": false, "playoutDelay": false, "arrivalEstimate": false, "relayGrace": 120},
 "session": {"viewer": "Ada", "address": "192.0.2.7", "source": "console", "since": 1797900000}}
```

| Property | Meaning |
|---|---|
| `connection` | `unpaired`, `connecting`, `online` or `offline` (paired, and trying again by itself) |
| `problem` | why it is not online, as a sentence. Missing when there is nothing to say |
| `deviceId` | the name UniFi knows this computer by. Missing while unpaired |
| `password` | whether a connection password is set |
| `source`, `monitor`, `viewOnly`, `maxBitrate`, `closed` | the settings above. `maxBitrate` is missing or `null` without a limit |
| `performance` | what `tune` sets |
| `stoppedUntil` | until when `stop` keeps viewers out, in seconds since 1970. Missing otherwise |
| `session` | who is connected, from where when UniFi said so, what they see (`console` or `desktop`), and since when. Missing when nobody is |

More properties may be added. Ignore the ones you do not know.

# The socket for sign-ins

`unifi-remote-connect.service` keeps the sign-ins to UniFi sites and what comes with them: VPN, WiFi, wired sign-in, drives, certificates. It listens on `/run/unifi-remote-linux/control` (another path with `--connect-control`), with the same form of requests and answers as above. The socket exists only while the service runs. It is off until the first sign-in, which starts it with `systemctl start unifi-remote-connect.service`, and it turns itself off a minute after the last sign-out.

## Whose account

Each user has an account of their own, and the computer has one, which works before anyone signs in and on a server. A request is about the caller's own, or about the computer's with `"computer": true`; root has no other. Each account holds one or more sites.

- the caller's own account: everything at once, except that connecting the VPN and changing networks takes the polkit action `org.unifi-remote-linux.connect`. An active local session has it without a question.
- the computer's account: a member of `sudo` or `wheel`, after polkit agrees to `org.unifi-remote-linux.manage`.
- trusting a certificate: `org.unifi-remote-linux.trust`, which asks an administrator every time, whoever's account it is for.

A user's stored sign-ins are encrypted with a key in their keyring. After a restart of the computer or the service that account is locked, and requests answer `locked` until someone sends the key with `unlock`. `inUse` with it says that something is stored already, so a missing key must not be replaced by a new one. `account::desktop_key` does this for a program.

## Requests

| Request | Does | Adds to the answer |
|---|---|---|
| `{"command": "status"}`, `{"command": "watch"}` | as above | `status` |
| `{"command": "unlock", "key": "..."}` | opens the caller's stored sign-ins with their key, in base64 | |
| `{"command": "login", "link": "..."}`, or with `organization` or `site` | begins a sign-in, with an invitation link, an organization's name, or a site whose sign-in has ended | `next` |
| `{"command": "answer", "code": "..."}`, or `username` and `password` | what the last step asked for | `next` |
| `{"command": "return", "link": "..."}` | the link a browser came back with, for a sign-in or the VPN | `next` for a sign-in |
| `{"command": "cancelLogin"}` | gives a sign-in up | |
| `{"command": "logout", "site": "..."}` | signs out and removes everything that came from the site | `signedOut` |
| `{"command": "refresh", "site": "..."}` | asks now whether the site offers something else | |
| `{"command": "trustConsole", "address": "..."}` | accepts the new certificate of a console that was replaced | |
| `{"command": "vpnConnect", "site": "...", "vpn": "..."}` | connects one VPN, in place of any other; `vpn` is not needed when there is one. `everything` says where a single console leaves the choice whether all traffic goes through it. `mtu` is optional | |
| `{"command": "vpnConnect", "site": "...", "split": true}` | the split VPN, also in place of any other | |
| `{"command": "vpnDisconnect"}`, `{"command": "vpnRenew"}` | ends it; asks for a new session before this one ends | |
| `{"command": "wifiJoin", "site": "...", "name": "...", "interrupt": false}` | joins a WiFi network, the best without a name. Where that would cut a connection it answers `inUse` and changes nothing; send `interrupt` only after a person said yes | `joined` |
| `{"command": "wifiLeave", "site": "..."}` | leaves the site's networks and forgets them | |
| `{"command": "wiredOn", "site": "...", "interrupt": false}` | signs in on every wired port. One in use waits for its next connection unless `interrupt` is true | `ports` |
| `{"command": "wiredOff", "site": "..."}` | stops that | |
| `{"command": "driveMount", "site": "...", "drive": "..."}` | connects a drive and keeps it connected. `access` with `uid`, `gid` and `mode` says who may use the computer's own drives; without it only root | `mounted` |
| `{"command": "driveUnmount", "site": "...", "drive": "..."}` | disconnects it | |
| `{"command": "certificateInstall", "site": "...", "sha256": "..."}` | trusts the site's certificate authority with this fingerprint, after an administrator confirmed it | |
| `{"command": "certificateRemove", "site": "..."}` | removes the site's | |
| `{"command": "screenSharing", "on": true, "silence": "allow"}` | whether sites may ask to see the caller's screen, and what silence at the question means: `allow` or `refuse`. Each is optional; one that is left out stays as it is. A session that runs ends when it is turned off | `screenSharing`, as in the status |
| `{"command": "screenSharingStop"}` | ends the session that shows the caller's screen, or takes back the question | |
| `{"command": "screenSharingControl", "on": false}` | takes control back from the viewer, who goes on watching | |
| `{"command": "attach", "role": "desktop"}`, `"drives"` or `"screen"` | lends the connection to the service, which from then on sends orders. For this app's own helpers | |

`next` has a `step`: `code` (the digits of the invitation), `password` (with `organization`), `browser` (with a `url` to open, whose last page leads back with a link for `return`) or `done` (with `site`). `signedOut` is `everywhere`, `hub_told_later` or `here_only`.

Before `certificateInstall`, show the person all of the certificate's properties from the status, with `meaning` and `limits`, and let "no" be the default.

## Errors

Those above, and:

| `error` | Meaning |
|---|---|
| `locked` | see above; `inUse` with it |
| `badLink`, `badAnswer`, `noSignInWaiting` | the link, the code or the password does not fit |
| `signInAgain`, `unknownSite`, `notOffered`, `noSuch`, `whichVpn` | as they say |
| `joinNetwork` | the site's own network is needed, `network` when its name is known |
| `certificateChanged` | a console has another certificate than before; see `trustConsole` |
| `inUse` | another connection is in the way: `interface` and `connection` |
| `noNetworkManager`, `otherWorkspace`, `serverNotTrusted`, `network` | WiFi and wired sign-in |
| `vpn` | with a `reason` for programs |
| `drive`, `noHelper`, `notChecked`, `noDesktop` | drives, and what needs the person's desktop |
| `unknownSystem`, `certificate` | the system's certificate store is unknown or could not be changed |
| `managed` | the organization that manages this computer does not allow it, such as a change of what silence means |
| `notShared` | nobody sees the screen, so there is nothing to end |
| `appRefused`, `refused`, `cancelled`, `failed` | the message says what is known |

## Status

`accounts` has the caller's own first and, for an administrator, the computer's.

| Property | Meaning |
|---|---|
| `computer` | whether it is the computer's |
| `locked`, `unreadable` | the stored sign-ins need the key; how many could not be read |
| `desktop` | the person's desktop is there for questions and notices |
| `notices` | what the person should know, newest last: `at`, `kind`, `message` and what belongs to it |
| `waiting` | the step a sign-in waits at, as in `next` |
| `vpn` | `phase` (`off`, `connecting`, `sign_in`, `connected`, `reconnecting`), `mine`, `split`, `message`, `signInUrl`, and what [vpn-api.md](vpn-api.md) and [split-api.md](split-api.md) list |
| `screenSharing` | below. Missing for the computer's account: a question needs a person, so only a person's own sign-in shares a screen |
| `sites` | below |

Each site has `site` (its id), `name`, `kind`, `current`, `person`, `ended`, `trouble` and `services`, and what it offers with its state: `vpns`, `resources`, `wifi`, `wired`, `drives`, `certificates`, and `cloud` with `up` and `problem`. After a sign-in has ended, `certificates` still has the ones that are installed: they stay trusted until the person signs out or removes them.

`managed` names the organization that manages this computer, or has a `problem` that keeps everyone from signing in.

An account's `screenSharing`:

```json
{"on": true, "silence": "allow", "silenceFixed": false,
 "session": {"asker": "Ann", "site": "Acme", "control": false, "allowedBy": "countdown", "since": 1797900000}}
```

| Property | Meaning |
|---|---|
| `on` | whether sites may ask. Off until the person turns it on |
| `silence` | what it means when nobody answers for 30 seconds: `allow` unless changed, or `refuse` |
| `silenceFixed` | whether an administrator's settings decide `silence`. Show it, and do not offer to change it |
| `problem` | why nobody can be shown the screen although it is on, as a sentence for the person, such as a missing package. Missing when it works, and while it is off |
| `session` | who sees the screen now: `asker` is what the viewer calls itself, `control` whether it may use the mouse and keyboard, `allowedBy` who let it in, `person` or `countdown`, and `since` when. Missing when nobody does |

Turning it on works also while there is a `problem`: sites see that this computer can share its screen once the problem is gone. UniFi may take up to four hours to hear that it was turned on or off; a request that comes after it was turned off gets no answer.
