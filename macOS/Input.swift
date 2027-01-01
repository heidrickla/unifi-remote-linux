import AppKit

// Accept only the explicit desktop commands supplied by the authenticated session.
final class Input {
    var enabled = false
    private var held = Set<CGKeyCode>()
    private var buttons = Set<UInt32>()
    private var point = CGEvent(source:nil)?.location ?? .zero
    private let modifiers: [CGKeyCode:CGEventFlags] = [
        56:.maskShift,60:.maskShift,59:.maskControl,62:.maskControl,58:.maskAlternate,
        61:.maskAlternate,55:.maskCommand,54:.maskCommand
    ]
    private static let codes: [String:CGKeyCode] = [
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
        "F9":101,"F10":109,"F11":103,"F12":111
    ]
    private func post(_ e: CGEvent?) {
        // Rebuild modifiers from remote key state so local modifiers do not leak into a remote chord.
        e?.flags = held.reduce(CGEventFlags()) { $0.union(modifiers[$1] ?? []) }
        e?.post(tap:.cghidEventTap)
    }
    private func key(_ n: CGKeyCode,_ down: Bool) {
        if down { held.insert(n) } else { held.remove(n) }
        post(CGEvent(keyboardEventSource:nil,virtualKey:n,keyDown:down))
    }
    private func mouse(_ id: UInt32,_ down: Bool) {
        guard let b = CGMouseButton(rawValue:id) else { return }
        if down { buttons.insert(id) } else { buttons.remove(id) }
        let types: [CGEventType] = down ? [.leftMouseDown,.rightMouseDown,.otherMouseDown] : [.leftMouseUp,.rightMouseUp,.otherMouseUp]
        post(CGEvent(mouseEventSource:nil,mouseType:types[Int(id)],mouseCursorPosition:point,mouseButton:b))
    }
    func release() {
        // Key-up and mouse-up mutate these sets, so iterate snapshots on disconnect.
        for k in Array(held) { key(k,false) }
        for b in Array(buttons) { mouse(b,false) }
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
            post(CGEvent(mouseEventSource:nil,mouseType:buttons.isEmpty ? .mouseMoved : drag[Int(id)],
                         mouseCursorPosition:point,mouseButton:CGMouseButton(rawValue:id)!))
        case "pointerButton":
            if let b = ["left","right","middle"].firstIndex(of:data["button"] as? String ?? "") { mouse(UInt32(b),down) }
        case "wheel":
            func delta(_ k:String)->Int32 { Int32(clamping: -((data[k] as? Int ?? 0)/120)) }
            post(CGEvent(scrollWheelEvent2Source:nil,units:.line,wheelCount:2,wheel1:delta("dy"),wheel2:delta("dx"),wheel3:0))
        case "key":
            if let code = Self.codes[data["code"] as? String ?? ""] { key(code,down) }
        case "text":
            guard let text = data["text"] as? String, text.utf8.count <= 4096 else { return }
            for scalar in text.unicodeScalars {
                let chars = Array(String(scalar).utf16)
                for press in [true,false] {
                    let e = CGEvent(keyboardEventSource:nil,virtualKey:0,keyDown:press)
                    e?.keyboardSetUnicodeString(stringLength:chars.count,unicodeString:chars)
                    post(e)
                }
            }
        default: break
        }
    }
}
