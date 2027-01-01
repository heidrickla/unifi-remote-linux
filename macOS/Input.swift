import AppKit

// Preserve sub-notch deltas independently on each axis. Values come from the
// source protocol (120 units per notch); do not round each event in isolation.
struct WheelAccumulator {
    private var x: Int64 = 0
    private var y: Int64 = 0
    mutating func delta(dx: Int, dy: Int) -> (Int32, Int32) {
        x += Int64(Int32(clamping: dx))
        y += Int64(Int32(clamping: dy))
        let horizontal = Int32(clamping: -(x / 120))
        let vertical = Int32(clamping: -(y / 120))
        x %= 120
        y %= 120
        return (horizontal, vertical)
    }
}

struct ClickTracker {
    private struct Click {
        let at: TimeInterval
        let point: CGPoint
        let count: Int64
    }
    private var last: [UInt32: Click] = [:]
    private var active: [UInt32: Int64] = [:]
    mutating func down(button: UInt32, point: CGPoint, at: TimeInterval, interval: TimeInterval) -> Int64 {
        if let count = active[button] { return count }
        let old = last[button]
        let count: Int64
        if let old, at >= old.at, at - old.at <= interval,
           abs(point.x - old.point.x) <= 4, abs(point.y - old.point.y) <= 4 {
            count = min(old.count + 1, 3)
        } else { count = 1 }
        active[button] = count
        last[button] = Click(at: at, point: point, count: count)
        return count
    }
    mutating func up(button: UInt32) -> Int64 { active.removeValue(forKey: button) ?? 1 }
    func count(button: UInt32) -> Int64 { active[button] ?? 1 }
}

// Keep the viewer's logical lock state in this session; do not toggle the
// Mac's physical Caps Lock setting just to type an uppercase remote letter.
struct CapsLockState {
    private(set) var enabled = false
    private var pressed = false
    mutating func update(isLockKey: Bool, down: Bool, reported: Bool?) {
        if let reported {
            enabled = reported
        } else if isLockKey && down && !pressed {
            enabled.toggle()
        }
        if isLockKey { pressed = down }
    }
}

let keyCodes: [String:UInt16] = [
        "KeyA":0,"KeyS":1,"KeyD":2,"KeyF":3,"KeyH":4,"KeyG":5,"KeyZ":6,"KeyX":7,"KeyC":8,
        "KeyV":9,"KeyB":11,"KeyQ":12,"KeyW":13,"KeyE":14,"KeyR":15,"KeyY":16,"KeyT":17,
        "Digit1":18,"Digit2":19,"Digit3":20,"Digit4":21,"Digit6":22,"Digit5":23,"Equal":24,
        "Digit9":25,"Digit7":26,"Minus":27,"Digit8":28,"Digit0":29,"BracketRight":30,"KeyO":31,
        "KeyU":32,"BracketLeft":33,"KeyI":34,"KeyP":35,"Enter":36,"KeyL":37,"KeyJ":38,
        "Quote":39,"KeyK":40,"Semicolon":41,"Backslash":42,"Comma":43,"Slash":44,"KeyN":45,
        "KeyM":46,"Period":47,"Tab":48,"Space":49,"Backquote":50,"Backspace":51,"Escape":53,
        "MetaRight":54,"MetaLeft":55,"ShiftLeft":56,"AltLeft":58,"ControlLeft":59,"ShiftRight":60,
        "AltRight":61,"ControlRight":62,"Home":115,"PageUp":116,"Delete":117,"End":119,
        "PageDown":121,"ArrowLeft":123,"ArrowRight":124,"ArrowDown":125,"ArrowUp":126,
        "F1":122,"F2":120,"F3":99,"F4":118,"F5":96,"F6":97,"F7":98,"F8":100,
        "F9":101,"F10":109,"F11":103,"F12":111,
        "F13":105,"F14":107,"F15":113,"F16":106,"F17":64,"F18":79,"F19":80,"F20":90,
        "NumpadDecimal":65,"NumpadMultiply":67,"NumpadAdd":69,"NumpadClear":71,
        "NumpadDivide":75,"NumpadEnter":76,"NumpadSubtract":78,"NumpadEqual":81,
        "Numpad0":82,"Numpad1":83,"Numpad2":84,"Numpad3":85,"Numpad4":86,
        "Numpad5":87,"Numpad6":88,"Numpad7":89,"Numpad8":91,"Numpad9":92,"NumpadComma":95,
        "IntlBackslash":10,"IntlHash":42,"IntlYen":93,"IntlRo":94,"Help":114,
        "OSLeft":55,"OSRight":54
    ]
func textFitsProtocol(_ text: String) -> Bool { text.utf16.count <= 4096 }

// Accept only the explicit desktop commands supplied by the authenticated session.
final class Input {
    var enabled = false
    private var held = Set<CGKeyCode>()
    private var buttons = Set<UInt32>()
    private var clicks = ClickTracker()
    private var wheel = WheelAccumulator()
    private var caps = CapsLockState()
    private var point = CGEvent(source:nil)?.location ?? .zero
    private let modifiers: [CGKeyCode:CGEventFlags] = [
        56:.maskShift,60:.maskShift,59:.maskControl,62:.maskControl,58:.maskAlternate,
        61:.maskAlternate,55:.maskCommand,54:.maskCommand
    ]
    private func post(_ e: CGEvent?, extra: CGEventFlags = []) {
        // Rebuild modifiers from remote key state so local modifiers do not leak into a remote chord.
        let base: CGEventFlags = caps.enabled ? .maskAlphaShift : []
        e?.flags = held.reduce(base.union(extra)) { $0.union(modifiers[$1] ?? []) }
        e?.post(tap:.cghidEventTap)
    }
    private func key(_ n: CGKeyCode,_ down: Bool) {
        if down { held.insert(n) } else { held.remove(n) }
        let numericPad = keyCodes.contains { $0.key.hasPrefix("Numpad") && $0.value == n }
        post(CGEvent(keyboardEventSource:nil,virtualKey:n,keyDown:down),
             extra:numericPad ? .maskNumericPad : [])
    }
    private func mouse(_ id: UInt32,_ down: Bool) {
        guard let b = CGMouseButton(rawValue:id) else { return }
        if down { buttons.insert(id) } else { buttons.remove(id) }
        let types: [CGEventType] = down ? [.leftMouseDown,.rightMouseDown,.otherMouseDown] : [.leftMouseUp,.rightMouseUp,.otherMouseUp]
        let count = down ? clicks.down(button:id, point:point, at:ProcessInfo.processInfo.systemUptime,
                                       interval:NSEvent.doubleClickInterval) : clicks.up(button:id)
        let e = CGEvent(mouseEventSource:nil,mouseType:types[Int(id)],mouseCursorPosition:point,mouseButton:b)
        e?.setIntegerValueField(.mouseEventClickState, value:count)
        post(e)
    }
    func release() {
        // Key-up and mouse-up mutate these sets, so iterate snapshots on disconnect.
        for k in Array(held) { key(k,false) }
        for b in Array(buttons) { mouse(b,false) }
        clicks = ClickTracker()
        wheel = WheelAccumulator()
        caps = CapsLockState()
        enabled = false
    }
    func handle(_ action:String,_ data:Message) {
        guard enabled, AXIsProcessTrusted() else { return }
        let down = data["down"] as? Bool == true
        switch action {
        case "pointerMove":
            guard let x = data["x"] as? Double, let y = data["y"] as? Double else { return }
            // The viewer sends fractions of the encoded image. Quartz expects logical display points.
            let bounds = CGDisplayBounds(CGMainDisplayID())
            guard x.isFinite, y.isFinite, bounds.width > 0, bounds.height > 0 else { return }
            point = CGPoint(x:bounds.minX + min(1,max(0,x))*(bounds.width-1),
                            y:bounds.minY + min(1,max(0,y))*(bounds.height-1))
            let id = buttons.min() ?? 0
            let drag: [CGEventType] = [.leftMouseDragged,.rightMouseDragged,.otherMouseDragged]
            let e = CGEvent(mouseEventSource:nil,mouseType:buttons.isEmpty ? .mouseMoved : drag[Int(id)],
                            mouseCursorPosition:point,mouseButton:CGMouseButton(rawValue:id)!)
            if !buttons.isEmpty { e?.setIntegerValueField(.mouseEventClickState, value:clicks.count(button:id)) }
            post(e)
        case "pointerButton":
            if let b = ["left","right","middle"].firstIndex(of:data["button"] as? String ?? "") { mouse(UInt32(b),down) }
        case "wheel":
            let (dx,dy) = wheel.delta(dx:data["dx"] as? Int ?? 0, dy:data["dy"] as? Int ?? 0)
            if dx != 0 || dy != 0 {
                post(CGEvent(scrollWheelEvent2Source:nil,units:.line,wheelCount:2,wheel1:dy,wheel2:dx,wheel3:0))
            }
        case "key":
            let name = data["code"] as? String ?? ""
            caps.update(isLockKey:name == "CapsLock", down:down, reported:data["caps_lock"] as? Bool)
            // CapsLock is represented by the event flag, not by changing host-global state.
            if let code = keyCodes[name] { key(code,down) }
        case "text":
            guard let text = data["text"] as? String, textFitsProtocol(text) else { return }
            for scalar in text.unicodeScalars {
                let chars = Array(String(scalar).utf16)
                for press in [true,false] {
                    let e = CGEvent(keyboardEventSource:nil,virtualKey:0,keyDown:press)
                    e?.keyboardSetUnicodeString(stringLength:chars.count,unicodeString:chars)
                    e?.flags = []
                    e?.post(tap:.cghidEventTap)
                }
            }
        default: break
        }
    }
}

// Pure arithmetic and click-state fixture: never posts system events.
func verifyInputState() {
    let keypad: [UInt16] = [82,83,84,85,86,87,88,89,91,92]
    for (digit, code) in keypad.enumerated() { precondition(keyCodes["Numpad" + String(digit)] == code) }
    precondition(keyCodes["NumpadEnter"] == 76 && keyCodes["NumpadAdd"] == 69)
    precondition(keyCodes["NumpadSubtract"] == 78 && keyCodes["NumpadMultiply"] == 67)
    precondition(keyCodes["NumpadDivide"] == 75 && keyCodes["NumpadDecimal"] == 65)
    precondition(keyCodes["NumpadEqual"] == 81 && keyCodes["NumpadComma"] == 95)
    precondition(textFitsProtocol(String(repeating:"é", count:4096)))
    precondition(!textFitsProtocol(String(repeating:"é", count:4097)))
    precondition(textFitsProtocol(String(repeating:"😀", count:2048)))
    precondition(!textFitsProtocol(String(repeating:"😀", count:2049)))
    var caps = CapsLockState()
    caps.update(isLockKey:false,down:true,reported:true)
    precondition(caps.enabled)
    caps.update(isLockKey:false,down:false,reported:false)
    precondition(!caps.enabled)
    caps.update(isLockKey:true,down:true,reported:nil)
    precondition(caps.enabled)
    caps.update(isLockKey:true,down:true,reported:nil)
    precondition(caps.enabled)
    caps.update(isLockKey:true,down:false,reported:nil)
    caps.update(isLockKey:true,down:true,reported:nil)
    precondition(!caps.enabled)
    caps.update(isLockKey:true,down:true,reported:true)
    precondition(caps.enabled)
    var wheel = WheelAccumulator()
    for _ in 0..<3 { precondition(wheel.delta(dx:0,dy:30) == (0,0)) }
    precondition(wheel.delta(dx:240,dy:30) == (-2,-1))
    precondition(wheel.delta(dx:-60,dy:-60) == (0,0))
    precondition(wheel.delta(dx:-60,dy:60) == (1,0))
    var clicks = ClickTracker()
    let origin = CGPoint(x:10,y:20)
    precondition(clicks.down(button:0,point:origin,at:1,interval:0.5) == 1)
    precondition(clicks.up(button:0) == 1)
    precondition(clicks.down(button:0,point:origin,at:1.2,interval:0.5) == 2)
    precondition(clicks.count(button:0) == 2)
    precondition(clicks.up(button:0) == 2)
    precondition(clicks.down(button:1,point:origin,at:1.3,interval:0.5) == 1)
    precondition(clicks.up(button:1) == 1)
    precondition(clicks.down(button:0,point:origin,at:1.4,interval:0.5) == 3)
    precondition(clicks.up(button:0) == 3)
    precondition(clicks.down(button:0,point:CGPoint(x:30,y:20),at:1.5,interval:0.5) == 1)
    precondition(clicks.up(button:0) == 1)
    precondition(clicks.down(button:0,point:CGPoint(x:30,y:20),at:3,interval:0.5) == 1)
}
