//! macOS native behind-webview window backdrop for the CSS Liquid Glass spike.
//!
//! When enabled for a window via [`set_window_glass`], the `NSWindow` becomes non-opaque with a
//! clear background, its `WKWebView` clears `drawsBackground` and `underPageBackgroundColor`, and
//! a native blur surface (`NSGlassEffectView` on macOS 26+ when available, otherwise
//! `NSVisualEffectView` with `UnderWindowBackground` / `BehindWindow` / `Active`) is inserted
//! directly below the `WKWebView`. Disabling removes the blur view and restores opaque painting
//! for the current theme. Non-macOS targets treat the command as a no-op returning `Ok(())`.

use tauri::WebviewWindow;

/// Toggle the native macOS glass window backdrop for the calling window.
///
/// On non-macOS platforms this is a no-op returning `Ok(())`.
#[tauri::command]
pub fn set_window_glass(window: WebviewWindow, enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::set_window_glass(window, enabled)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, enabled);
        Ok(())
    }
}

/// Whether `label` currently owns transparent window glass (callers must skip opaque
/// page-background painting).
pub(crate) fn owns_background(label: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::owns_background(label)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = label;
        false
    }
}

/// Refresh the behind-webview glass surface when the system theme changes (macOS 26
/// `NSGlassEffectView` keeps the appearance it was first drawn with unless recreated).
pub(crate) fn on_theme_changed(label: &str) {
    #[cfg(target_os = "macos")]
    {
        macos::on_theme_changed(label);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = label;
    }
}

/// Clean up per-window glass state when a window is destroyed.
pub(crate) fn forget(label: &str) {
    #[cfg(target_os = "macos")]
    {
        macos::forget(label);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = label;
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::sync::{LazyLock, Mutex};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, NSObjectProtocol};
    use objc2::{ClassType, MainThreadMarker, msg_send, sel};
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSColor, NSGlassEffectView, NSGlassEffectViewStyle, NSView,
        NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSVisualEffectView, NSWindowOrderingMode,
    };
    use objc2_foundation::{NSNumber, NSPoint, NSProcessInfo, NSRect, NSSize, ns_string};
    use tauri::WebviewWindow;

    /// Bleed past every edge of the superview so `NSGlassEffectView`'s own rim is clipped outside
    /// the window bounds and never shows as an interior bezel.
    const BACKDROP_BLEED: f64 = 32.0;

    /// Thread-safe set of window labels whose background is currently owned by native glass.
    static OWNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

    thread_local! {
        static BACKDROPS: RefCell<HashMap<String, WindowBackdrop>> = RefCell::new(HashMap::new());
    }

    enum BehindView {
        Glass(Retained<NSGlassEffectView>),
        Visual(Retained<NSVisualEffectView>),
    }

    impl BehindView {
        fn as_view(&self) -> &NSView {
            match self {
                BehindView::Glass(g) => g.as_super(),
                BehindView::Visual(v) => v.as_super(),
            }
        }
    }

    struct WindowBackdrop {
        webview: Retained<NSView>,
        view: BehindView,
    }

    pub(super) fn owns_background(label: &str) -> bool {
        OWNED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(label)
    }

    pub(super) fn set_window_glass(window: WebviewWindow, enabled: bool) -> Result<(), String> {
        let label = window.label().to_owned();
        if enabled {
            let newly_owned = OWNED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(label.clone());
            let label_for_cb = label.clone();
            if let Err(e) = window.with_webview(move |wv| {
                enable_on_main(&label_for_cb, wv.inner());
            }) {
                if newly_owned {
                    OWNED
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&label);
                }
                return Err(e.to_string());
            }
            Ok(())
        } else {
            let was_owned = OWNED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&label);
            if !was_owned {
                return Ok(());
            }
            let dark = window.theme().is_ok_and(|t| t == tauri::Theme::Dark);
            let bg = crate::page_background(dark);
            let label_for_cb = label.clone();
            window
                .with_webview(move |wv| {
                    disable_on_main(&label_for_cb, wv.inner(), bg);
                })
                .map_err(|e| e.to_string())?;
            crate::desktop::paint_page_background(&window);
            Ok(())
        }
    }

    pub(super) fn on_theme_changed(label: &str) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        BACKDROPS.with_borrow_mut(|map| {
            let Some(entry) = map.get_mut(label) else {
                return;
            };
            let BehindView::Glass(old) = &entry.view else {
                return;
            };
            let Some(parent) = (unsafe { old.superview() }) else {
                return;
            };
            let glass = NSGlassEffectView::new(mtm);
            glass.setStyle(NSGlassEffectViewStyle::Regular);
            glass.setFrame(old.frame());
            glass.setAutoresizingMask(old.autoresizingMask());
            parent.addSubview_positioned_relativeTo(
                &glass,
                NSWindowOrderingMode::Below,
                Some(&entry.webview),
            );
            old.removeFromSuperview();
            entry.view = BehindView::Glass(glass);
        });
    }

    pub(super) fn forget(label: &str) {
        OWNED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(label);
        if MainThreadMarker::new().is_some() {
            BACKDROPS.with_borrow_mut(|map| {
                if let Some(entry) = map.remove(label) {
                    entry.view.as_view().removeFromSuperview();
                }
            });
        }
    }

    fn glass_available() -> bool {
        NSProcessInfo::processInfo()
            .operatingSystemVersion()
            .majorVersion
            >= 26
            && AnyClass::get(c"NSGlassEffectView").is_some()
    }

    pub(super) fn backdrop_rect(bounds: NSRect) -> NSRect {
        NSRect::new(
            NSPoint::new(
                bounds.origin.x - BACKDROP_BLEED,
                bounds.origin.y - BACKDROP_BLEED,
            ),
            NSSize::new(
                bounds.size.width.max(0.0) + 2.0 * BACKDROP_BLEED,
                bounds.size.height.max(0.0) + 2.0 * BACKDROP_BLEED,
            ),
        )
    }

    fn make_behind_view(mtm: MainThreadMarker) -> BehindView {
        let behind = if glass_available() {
            let glass = NSGlassEffectView::new(mtm);
            glass.setStyle(NSGlassEffectViewStyle::Regular);
            BehindView::Glass(glass)
        } else {
            let effect = NSVisualEffectView::new(mtm);
            effect.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
            effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            effect.setState(NSVisualEffectState::Active);
            BehindView::Visual(effect)
        };
        behind.as_view().setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        behind
    }

    fn enable_on_main(label: &str, webview_ptr: *mut c_void) {
        if !owns_background(label) {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: `with_webview` runs on the main thread and hands a live `WKWebView` (`NSView`).
        let Some(webview) = (unsafe { Retained::<NSView>::retain(webview_ptr.cast()) }) else {
            return;
        };
        let Some(parent) = (unsafe { webview.superview() }) else {
            tracing::warn!("window_glass: no webview superview in {label}");
            return;
        };

        let frame = backdrop_rect(parent.bounds());
        BACKDROPS.with_borrow_mut(|map| {
            let entry = map.entry(label.to_owned()).or_insert_with(|| {
                let view = make_behind_view(mtm);
                parent.addSubview_positioned_relativeTo(
                    view.as_view(),
                    NSWindowOrderingMode::Below,
                    Some(&webview),
                );
                WindowBackdrop {
                    webview: webview.clone(),
                    view,
                }
            });
            let view = entry.view.as_view();
            if unsafe { view.superview() }.is_none() {
                parent.addSubview_positioned_relativeTo(
                    view,
                    NSWindowOrderingMode::Below,
                    Some(&webview),
                );
            }
            view.setFrame(frame);
            view.setHidden(false);
        });

        make_clear(&webview);
    }

    fn disable_on_main(label: &str, webview_ptr: *mut c_void, bg: tauri::window::Color) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        BACKDROPS.with_borrow_mut(|map| {
            if let Some(entry) = map.remove(label) {
                entry.view.as_view().removeFromSuperview();
            }
        });
        // SAFETY: `with_webview` runs on the main thread and hands a live `WKWebView` (`NSView`).
        let Some(webview) = (unsafe { Retained::<NSView>::retain(webview_ptr.cast()) }) else {
            return;
        };
        restore_opaque(&webview, bg);
    }

    fn make_clear(webview: &NSView) {
        let Some(window) = webview.window() else {
            return;
        };
        let clear = NSColor::clearColor();
        window.setOpaque(false);
        window.setBackgroundColor(Some(&clear));
        let no = NSNumber::numberWithBool(false);
        // SAFETY: `WKWebView` accepts KVC `"drawsBackground"` (NSNumber bool) on macOS.
        let (): () =
            unsafe { msg_send![webview, setValue: &*no, forKey: ns_string!("drawsBackground")] };
        if webview.respondsToSelector(sel!(setUnderPageBackgroundColor:)) {
            // SAFETY: selector checked above; takes `NSColor *`.
            let (): () = unsafe { msg_send![webview, setUnderPageBackgroundColor: &*clear] };
        }
    }

    fn restore_opaque(webview: &NSView, bg: tauri::window::Color) {
        let Some(window) = webview.window() else {
            return;
        };
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(
            f64::from(bg.0) / 255.0,
            f64::from(bg.1) / 255.0,
            f64::from(bg.2) / 255.0,
            f64::from(bg.3) / 255.0,
        );
        window.setOpaque(true);
        window.setBackgroundColor(Some(&color));
        let yes = NSNumber::numberWithBool(true);
        // SAFETY: `WKWebView` accepts KVC `"drawsBackground"` (NSNumber bool) on macOS.
        let (): () =
            unsafe { msg_send![webview, setValue: &*yes, forKey: ns_string!("drawsBackground")] };
        if webview.respondsToSelector(sel!(setUnderPageBackgroundColor:)) {
            // SAFETY: selector checked above; takes `NSColor *`.
            let (): () = unsafe { msg_send![webview, setUnderPageBackgroundColor: &*color] };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn backdrop_rect_bleeds_all_edges() {
            let r = backdrop_rect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1200.0, 800.0)));
            assert_eq!(r.origin.x, -BACKDROP_BLEED);
            assert_eq!(r.origin.y, -BACKDROP_BLEED);
            assert_eq!(r.size.width, 1200.0 + 2.0 * BACKDROP_BLEED);
            assert_eq!(r.size.height, 800.0 + 2.0 * BACKDROP_BLEED);
        }

        #[test]
        fn backdrop_rect_clamps_negative_size() {
            let r = backdrop_rect(NSRect::new(NSPoint::new(10.0, 20.0), NSSize::new(-5.0, -1.0)));
            assert_eq!(r.origin.x, 10.0 - BACKDROP_BLEED);
            assert_eq!(r.origin.y, 20.0 - BACKDROP_BLEED);
            assert_eq!(r.size.width, 2.0 * BACKDROP_BLEED);
            assert_eq!(r.size.height, 2.0 * BACKDROP_BLEED);
        }
    }
}
