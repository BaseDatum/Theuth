// WebKit driver: a real NSWindow + WKWebView (1400x900 content), trusted NSEvent mouse/key input through
// NSWindow.sendEvent, JS read-back. Usage: wk <script-file> [--show]
//   script lines (# comments, blank ignored):
//     open URL                 load URL (waits for didFinish)
//     clear                    drop all website data (localStorage: the persisted layout) so a reload starts clean
//     wait JS [ms]             poll JS until truthy (default 20000 ms), else print TIMEOUT and exit 2
//     eval JS                  print the JS result (strings verbatim, else JSON)
//     move JS                  JS -> [x, y] in CSS px of the viewport; mouseMoved there
//     click JS [gapMs]         (re-keys the window first if another app took focus; prints REKEY) mouseMoved, leftMouseDown, gap (default 50 ms), leftMouseUp, clickCount 1
//     key return|space|down|up|escape|tab|right|left
//     sleep MS
//     snap PATH                WKWebView.takeSnapshot -> PNG
//     front                    makeKeyAndOrderFront + activate: re-assert the key window (another app may have taken focus between runs)
//     print TEXT
// Flags: --show (opaque window). The borderless window overrides canBecomeKey, so makeKeyAndOrderFront makes it key and the app
// frontmost (document.hasFocus() is true, as in qa's key-window runs); the previously frontmost app is re-activated on exit,
// so the user's focus is taken only for the run's duration (a run is a few seconds to ~1 min).
// The window is borderless, alpha 0.01, ignoresMouseEvents, so the user's own pointer never reaches it; it is ordered
// front and made key (the page sees a focused, visible window). `--show` makes it opaque for a visual look.
import Cocoa
import WebKit

let W: CGFloat = 1400, H: CGFloat = 900

final class KeyWindow: NSWindow {
  override var canBecomeKey: Bool { true }
  override var canBecomeMain: Bool { true }
}

final class Driver: NSObject, WKNavigationDelegate {
  let window: KeyWindow
  let web: WKWebView
  var loaded: CheckedContinuation<Void, Never>?
  var eventNo = 1
  let t0 = ProcessInfo.processInfo.systemUptime

  init(show: Bool) {
    let cfg = WKWebViewConfiguration()
    web = WKWebView(frame: NSRect(x: 0, y: 0, width: W, height: H), configuration: cfg)
    window = KeyWindow(contentRect: NSRect(x: 40, y: 40, width: W, height: H), styleMask: [.borderless], backing: .buffered, defer: false)
    super.init()
    web.navigationDelegate = self
    if #available(macOS 13.3, *) { web.isInspectable = true }
    window.contentView = web
    window.acceptsMouseMovedEvents = true
    window.isReleasedWhenClosed = false
    window.alphaValue = show ? 1 : 0.01
    window.ignoresMouseEvents = !show
    window.level = .normal
    window.makeKeyAndOrderFront(nil)
    window.makeFirstResponder(web)
  }

  func webView(_ w: WKWebView, didFinish n: WKNavigation!) { loaded?.resume(); loaded = nil }
  func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) { print("NAV-FAIL \(e)"); loaded?.resume(); loaded = nil }
  func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { print("NAV-FAIL-PROV \(e)"); loaded?.resume(); loaded = nil }

  func js(_ s: String) async -> Any? {
    await withCheckedContinuation { c in
      web.evaluateJavaScript(s) { v, e in
        if let e = e { c.resume(returning: "JS-ERROR \(e.localizedDescription)") } else { c.resume(returning: v) }
      }
    }
  }
  func str(_ v: Any?) -> String {
    switch v {
    case nil: return "null"
    case let s as String: return s
    case let o as NSObject where JSONSerialization.isValidJSONObject(o):
      return String(data: try! JSONSerialization.data(withJSONObject: o, options: [.sortedKeys]), encoding: .utf8)!
    default: return "\(v!)"
    }
  }
  func truthy(_ v: Any?) -> Bool {
    switch v {
    case nil: return false
    case let b as Bool: return b
    case let n as NSNumber: return n.doubleValue != 0
    case let s as String: return !s.isEmpty && !s.hasPrefix("JS-ERROR")
    default: return true
    }
  }
  func point(_ expr: String) async -> NSPoint? {
    guard let a = await js(expr) as? [Any], a.count == 2, let x = (a[0] as? NSNumber)?.doubleValue, let y = (a[1] as? NSNumber)?.doubleValue else {
      print("BAD-POINT \(expr)"); return nil
    }
    return NSPoint(x: x, y: Double(H) - y)  // contentView is flipped in CSS terms; window origin is bottom-left
  }
  func mouse(_ type: NSEvent.EventType, _ p: NSPoint, clicks: Int) {
    let ts = ProcessInfo.processInfo.systemUptime
    guard let e = NSEvent.mouseEvent(with: type, location: p, modifierFlags: [], timestamp: ts, windowNumber: window.windowNumber, context: nil, eventNumber: eventNo, clickCount: clicks, pressure: type == .leftMouseUp || type == .mouseMoved ? 0 : 1) else { print("NSEvent nil"); return }
    eventNo += 1
    window.sendEvent(e)
  }
  func key(_ name: String) {
    let table: [String: (UInt16, String)] = ["return": (36, "\r"), "space": (49, " "), "down": (125, String(UnicodeScalar(NSDownArrowFunctionKey)!)), "up": (126, String(UnicodeScalar(NSUpArrowFunctionKey)!)), "escape": (53, "\u{1b}"), "tab": (48, "\t"), "right": (124, String(UnicodeScalar(NSRightArrowFunctionKey)!)), "left": (123, String(UnicodeScalar(NSLeftArrowFunctionKey)!))]
    guard let (code, ch) = table[name] else { print("BAD-KEY \(name)"); return }
    for type in [NSEvent.EventType.keyDown, .keyUp] {
      if let e = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil, characters: ch, charactersIgnoringModifiers: ch, isARepeat: false, keyCode: code) { window.sendEvent(e) }
    }
  }
  func snap(_ path: String) async {
    await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
      web.takeSnapshot(with: nil) { img, err in
        if let img = img, let tiff = img.tiffRepresentation, let rep = NSBitmapImageRep(data: tiff), let png = rep.representation(using: .png, properties: [:]) {
          try? png.write(to: URL(fileURLWithPath: path)); print("SNAP \(path)")
        } else { print("SNAP-FAIL \(String(describing: err))") }
        c.resume()
      }
    }
  }

  func run(_ lines: [String]) async {
    for raw in lines {
      let line = raw.trimmingCharacters(in: .whitespaces)
      if line.isEmpty || line.hasPrefix("#") { continue }
      let sp = line.firstIndex(of: " ")
      let cmd = sp.map { String(line[..<$0]) } ?? line
      let arg = sp.map { String(line[line.index(after: $0)...]) } ?? ""
      switch cmd {
      case "open":
        await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in loaded = c; web.load(URLRequest(url: URL(string: arg)!)) }
      case "clear":
        await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
          WKWebsiteDataStore.default().removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(), modifiedSince: Date(timeIntervalSince1970: 0)) { c.resume() }
        }
      case "wait":
        var expr = arg, ms = 20000.0
        if let r = arg.lastIndex(of: " "), let n = Double(arg[arg.index(after: r)...]) { expr = String(arg[..<r]); ms = n }
        let end = ProcessInfo.processInfo.systemUptime + ms / 1000
        while !truthy(await js(expr)) {
          if ProcessInfo.processInfo.systemUptime > end { print("TIMEOUT wait \(expr)"); finish(2) }
          try? await Task.sleep(nanoseconds: 100_000_000)
        }
      case "eval": print(str(await js(arg)))
      case "move":
        if let p = await point(arg) { mouse(.mouseMoved, p, clicks: 0) }
      case "click":
        var expr = arg, gap = 50.0
        if let r = arg.lastIndex(of: " "), let n = Double(arg[arg.index(after: r)...]) { expr = String(arg[..<r]); gap = n }
        guard let p = await point(expr) else { break }
        if !window.isKeyWindow || !NSApp.isActive {
          NSApp.activate(); window.makeKeyAndOrderFront(nil); window.makeFirstResponder(web)
          try? await Task.sleep(nanoseconds: 300_000_000)
          print("REKEY key=\(window.isKeyWindow)")
        }
        mouse(.mouseMoved, p, clicks: 0)
        try? await Task.sleep(nanoseconds: 20_000_000)
        mouse(.leftMouseDown, p, clicks: 1)
        try? await Task.sleep(nanoseconds: UInt64(gap * 1_000_000))
        mouse(.leftMouseUp, p, clicks: 1)
      case "key": key(arg)
      case "sleep": try? await Task.sleep(nanoseconds: UInt64((Double(arg) ?? 0) * 1_000_000))
      case "snap": await snap(arg)
      case "front": NSApp.activate(); window.makeKeyAndOrderFront(nil); window.makeFirstResponder(web); try? await Task.sleep(nanoseconds: 200_000_000)
      case "print": print(arg)
      default: print("BAD-CMD \(line)")
      }
    }
  }
}

var previousApp: NSRunningApplication? = NSWorkspace.shared.frontmostApplication
func finish(_ code: Int32) -> Never {
  print("frontmost before=\(previousApp?.localizedName ?? "-") after=\(NSWorkspace.shared.frontmostApplication?.localizedName ?? "-") appActive=\(NSApp.isActive)")
  previousApp?.activate(options: [])
  usleep(150_000)
  exit(code)
}
setvbuf(stdout, nil, _IOLBF, 0)
let args = CommandLine.arguments
guard args.count >= 2, let text = try? String(contentsOfFile: args[1], encoding: .utf8) else { print("usage: wk <script> [--show]"); exit(1) }
let app = NSApplication.shared
app.setActivationPolicy(args.contains("--regular") ? .regular : .accessory)
let driver = Driver(show: args.contains("--show"))
Task { @MainActor in
  // The window is key only while the app is active; ask for it without stealing focus, report what the page saw.
  await driver.run(text.components(separatedBy: "\n"))
  finish(0)
}
DispatchQueue.main.asyncAfter(deadline: .now() + 600) { print("WATCHDOG"); finish(3) }
app.run()
