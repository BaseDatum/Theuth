# companion-windows — the theuth companion for Windows (design 134)

C# on .NET 10 + WinUI 3, Windows App SDK (trimmed component set; runtime 2.5.1, versions pinned in `Directory.Build.props`), unpackaged and self-contained. The macOS
companion (`../companion`, SwiftPM) is the reference: `Rpc` ports `TheuthKit`, `Core` ports `CompanionCore` file for file
and test for test; the WinUI app is `src/Theuth.Companion`. Design: `docs/design/134-companion-windows.md`; what each wave
built: `docs/design/134-as-built-W<n>.md`.

| Path | What | Where it builds |
|---|---|---|
| `src/Theuth.Companion.Rpc` | engine discovery, JSON-RPC client (`ClientWebSocket`), wire models, codec | net10.0 — Mac + Windows |
| `src/Theuth.Companion.Core` | rail, panel, undo, key table, cards, notification policy, breakpoints, settings, Ask routing, receipts, dictation | net10.0 — Mac + Windows |
| `src/Theuth.Companion` | the WinUI app: tray, attention rail and panel, agents panel, answer and suggestion cards, Ask bar with dictation, point-and-say overlay, any-app typing/paste (`AnyApp`), toast notifications, settings, log window, crash reports, single-instance guard; headless `--probe` and `--register-smoke` | Windows only (build-B) |
| `tools/Theuth.Companion.Seed` | seeds (or clears) real attention items on a local engine for UI tests, run through `seed.ps1` | net10.0 |
| `tests/*` | xUnit; `Rpc.Tests` reads the Swift fixtures in `../companion/Tests/TheuthKitTests/Fixtures` | net10.0 — Mac + Windows |

- Mac: `just companion-windows-test` (or `./test.sh`) — `dotnet test` over `Theuth.Companion.Portable.slnf`; the SDK is
  taken from `~/.dotnet` when present.
- Windows: `pwsh -File build.ps1` publishes to `<repo>\target\release\companion-windows\`, checks the five runtime-MSIX
  files (`src/Theuth.Companion/RuntimeMsixPayload.targets`), the size and `AppNotificationManager.Register()`;
  `pwsh -File probe.ps1 -Seconds 15` runs the probe against the local engine and prints its log. Plain builds:
  `dotnet build src\Theuth.Companion -c Debug -p:Platform=x64`. Kill a running `Theuth.Companion.exe` first (it locks the output).
- Logs: `%LOCALAPPDATA%\theuth\companion\logs\` (`companion-<date>.log`, `probe.log`, `*.crash.json`).
- Gate helpers: `ask.ps1`, `seed.ps1` and the `w*-gate.ps1` scripts (plus `ort-webgpu-test.ps1`) drive the app on the Windows build machine, which runs them through its build service in the interactive desktop session (WinUI windows and WASAPI capture need one). They are per-wave test harnesses; each one's header says what it checks.
- The desktop shell supervises the companion from `crates/desktop/src/companion/windows.rs`.
