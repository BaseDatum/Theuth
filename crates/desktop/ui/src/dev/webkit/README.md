# WebKit driver for the dev fixtures

`wk.swift` opens a borderless 1400x900 `NSWindow` holding a real `WKWebView` (macOS WebKit, the engine Tauri uses), makes it the key
window, and drives it with **trusted** `NSEvent` mouse and key events sent through `NSWindow.sendEvent`
(`mouseMoved`, `leftMouseDown`, ~50 ms, `leftMouseUp`, `clickCount` 1). JS is read back with `evaluateJavaScript`.
No Xcode project, no installs, no network beyond the local vite server.

The fixtures boot the real app (`real-app.tsx`: the real `routeTree`, `MainShell`, `Panes`, `LiveSession`/`SessionMenu`, view tiles
running the real xterm `Terminal`) on a fake engine. Nothing under `crates/desktop/src` is involved.

```sh
cd crates/desktop/ui
bunx vite --port 5791 --strictPort --host 127.0.0.1 &        # restart it after editing sources: it can miss edits made mid-run
mkdir -p /tmp/c7fae-wk && swiftc -O src/dev/webkit/wk.swift -o /tmp/c7fae-wk/wk   # the driver binary (not committed)

# scenario scripts: A = single click on an inactive tab's ×, B = ⋯ then Open in CLI once; N runs per combination
bash src/dev/webkit/run-a.sh http://127.0.0.1:5791 10 /tmp/c7fae-wk/out-a
bash src/dev/webkit/run-b.sh http://127.0.0.1:5791 10 /tmp/c7fae-wk/out-b

# or by hand: one script file, one process
printf '%s\n' 'clear' 'open http://127.0.0.1:5791/src/dev/tab-close-fixture.html' 'wait window.__ready===true' \
  'eval JSON.stringify(window.__events)' 'snap /tmp/x.png' > /tmp/x.txt
/tmp/c7fae-wk/wk /tmp/x.txt          # --show makes the window opaque
```

Script commands: see the header of `wk.swift` (`open`, `clear`, `wait`, `eval`, `move`, `click`, `key`, `front`, `sleep`, `snap`, `print`).
`move`/`click` take a JS expression that returns `[x, y]` in CSS pixels of the viewport.

Fixtures: `tab-close-fixture.html` (`?blur` blurs the selected terminal's xterm, `?ends` opens the tiles the way Open in CLI does),
`session-menu-child-fixture.html` (`?parent`, `?both`), `trace-settings-fixture.html` (`?on`); `?light` for the light theme. Add
`?theuth.trace=1` to any of them to record the interaction trace (`lib/trace.ts`; `window.__theuthTrace`).

Machine notes: the run makes its window key, which makes the harness app frontmost for the length of a run; `finish` re-activates the app
that was in front. Another app taking focus mid-run (`window-blur`, `REKEY` in the output) is re-keyed before the next click and counted.
`clear` empties WKWebView's website data so the persisted layout from the previous page load does not leak into the next run.
