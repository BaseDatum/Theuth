import Foundation
import Tauri
import WebKit

/// Tauri 2 plugin entry point for `tauri-plugin-call`.
///
/// Instantiates `CallKitManager.shared` at app boot so CallKit delegate registration
/// is ready before the user taps Talk. Live audio and call control bypass `WKWebView`
/// completely via direct C-ABI calls from `crates/desktop/src/ios_call.rs`.
class CallPlugin: Plugin {
  override func load(webview: WKWebView) {
    _ = CallKitManager.shared
  }
}

@_cdecl("init_plugin_call")
public func initPlugin() -> Plugin {
  return CallPlugin()
}
