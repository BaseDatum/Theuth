//! macOS native behind-webview window backdrop for the CSS Liquid Glass spike.
//!
//! Matches Design 198's native behind-window glass (`crates/tauri-plugin-glass/src/macos/mod.rs`
//! and `contract.rs`): when enabled for a window via [`set_window_glass`], the `NSWindow` becomes
//! non-opaque with a clear background, its `WKWebView` clears `drawsBackground` and
//! `underPageBackgroundColor`, and a native blur surface is inserted directly below the
//! `WKWebView` bleeding 32 pt past every edge so no interior glass rim ever shows:
//! - macOS 26+: `NSGlassEffectView` (`Regular`) with theme `tintColor` (`--bg-page` at 0.65 dark /
//!   0.62 light) and explicit `NSAppearance`.
//! - macOS 15–25: `NSVisualEffectView` (`UnderWindowBackground` / `BehindWindow` /
//!   `FollowsWindowActiveState`) with a pass-through theme `TintView` wash (`--bg-page` at 0.48
//!   dark / 0.45 light) so desktop hues cannot bleed through.
//!
//! Disabling removes the blur view and restores opaque painting for the current theme. Non-macOS
//! targets treat the command as a no-op returning `Ok(())`.

use tauri::WebviewWindow;

/// Toggle the native macOS glass window backdrop for the calling window, optionally pinning the
/// backdrop's light/dark theme (`dark = Some(true | false)`) to match the in-app Appearance
/// setting instead of only the OS system appearance.
///
/// On non-macOS platforms this is a no-op returning `Ok(())`.
#[tauri::command]
pub fn set_window_glass(
    window: WebviewWindow,
    enabled: bool,
    dark: Option<bool>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::set_window_glass(window, enabled, dark)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, enabled, dark);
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
    use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol};
    use objc2::{
        ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
    };
    use objc2_app_kit::{
        NSAutoresizingMaskOptions, NSColor, NSCompositingOperation, NSGlassEffectView,
        NSGlassEffectViewStyle, NSRectFillUsingOperation, NSView, NSVisualEffectBlendingMode,
        NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode,
    };
    use objc2_foundation::{NSNumber, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, ns_string};
    use tauri::WebviewWindow;

    /// Bleed past every edge of the superview so `NSGlassEffectView`'s own rim is clipped outside
    /// the window bounds and never shows as an interior bezel (198 `contract::SIDEBAR_BLEED`).
    const BACKDROP_BLEED: f64 = 32.0;

    /// Native behind-window `NSGlassEffectView.tintColor` alpha on macOS 26+ (198 `contract.rs`):
    /// anchors Liquid Glass in theuth's warm soot / bone palette while blocking desktop hue bleed.
    const GLASS_TINT_ALPHA_DARK: f64 = 0.65;
    const GLASS_TINT_ALPHA_LIGHT: f64 = 0.62;

    /// Native behind-window tint wash alpha on macOS 15–25 `NSVisualEffectView` fallback (198
    /// `contract.rs`): lower because `NSVisualEffectView` already applies a frosted substrate.
    const VISUAL_TINT_ALPHA_DARK: f64 = 0.48;
    const VISUAL_TINT_ALPHA_LIGHT: f64 = 0.45;

    /// Thread-safe set of window labels whose background is currently owned by native glass.
    static OWNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

    thread_local! {
        static BACKDROPS: RefCell<HashMap<String, WindowBackdrop>> = RefCell::new(HashMap::new());
    }

    struct TintIvars {
        color: RefCell<Option<Retained<NSColor>>>,
    }

    define_class!(
        /// Theme tint wash inside the macOS 15–25 `NSVisualEffectView` fallback; passes all hits
        /// through (mirrors 198's `TheuthGlassTint`).
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[name = "TheuthWindowGlassTint"]
        #[ivars = TintIvars]
        struct TintView;

        impl TintView {
            #[unsafe(method(isOpaque))]
            fn is_opaque(&self) -> bool {
                false
            }

            #[unsafe(method_id(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
                None
            }

            #[unsafe(method(drawRect:))]
            fn draw_rect(&self, dirty: NSRect) {
                if let Some(color) = self.ivars().color.borrow().as_ref() {
                    color.setFill();
                    NSRectFillUsingOperation(dirty, NSCompositingOperation::SourceOver);
                }
            }
        }
    );

    impl TintView {
        fn new(mtm: MainThreadMarker, frame: NSRect, color: Retained<NSColor>) -> Retained<Self> {
            let this = TintView::alloc(mtm).set_ivars(TintIvars {
                color: RefCell::new(Some(color)),
            });
            // SAFETY: standard `NSView initWithFrame:` on a freshly allocated `TintView`.
            let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            view
        }

        fn set_color(&self, color: Retained<NSColor>) {
            *self.ivars().color.borrow_mut() = Some(color);
            self.setNeedsDisplay(true);
        }
    }

    enum BehindView {
        Glass(Retained<NSGlassEffectView>),
        Visual {
            effect: Retained<NSVisualEffectView>,
            tint: Retained<TintView>,
        },
    }

    impl BehindView {
        fn as_view(&self) -> &NSView {
            match self {
                BehindView::Glass(g) => g.as_super(),
                BehindView::Visual { effect, .. } => effect.as_super(),
            }
        }
    }

    struct WindowBackdrop {
        webview: Retained<NSView>,
        view: BehindView,
        dark: bool,
        explicit_dark: Option<bool>,
    }

    pub(super) fn behind_tint_alpha(dark: bool, liquid: bool) -> f64 {
        match (liquid, dark) {
            (true, true) => GLASS_TINT_ALPHA_DARK,
            (true, false) => GLASS_TINT_ALPHA_LIGHT,
            (false, true) => VISUAL_TINT_ALPHA_DARK,
            (false, false) => VISUAL_TINT_ALPHA_LIGHT,
        }
    }

    pub(super) fn tint_rgba(dark: bool, liquid: bool) -> (f64, f64, f64, f64) {
        let bg = crate::page_background(dark);
        (
            f64::from(bg.0) / 255.0,
            f64::from(bg.1) / 255.0,
            f64::from(bg.2) / 255.0,
            behind_tint_alpha(dark, liquid),
        )
    }

    fn backdrop_tint(dark: bool, liquid: bool) -> Retained<NSColor> {
        let (r, g, b, a) = tint_rgba(dark, liquid);
        NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)
    }

    fn named_appearance(dark: bool) -> Option<Retained<AnyObject>> {
        let cls = AnyClass::get(c"NSAppearance")?;
        let name = if dark {
            ns_string!("NSAppearanceNameDarkAqua")
        } else {
            ns_string!("NSAppearanceNameAqua")
        };
        // SAFETY: `+[NSAppearance appearanceNamed:]` takes an `NSAppearanceName` (`NSString *`)
        // and returns `NSAppearance * _Nullable`.
        unsafe { msg_send![cls, appearanceNamed: name] }
    }

    fn apply_appearance(view: &NSView, dark: bool) {
        if let Some(appearance) = named_appearance(dark) {
            // SAFETY: `NSView` conforms to `NSAppearanceCustomization` (`setAppearance:`).
            let (): () = unsafe { msg_send![view, setAppearance: &*appearance] };
        }
    }

    fn window_is_dark(webview: &NSView) -> bool {
        let Some(window) = webview.window() else {
            return false;
        };
        // SAFETY: `NSWindow.effectiveAppearance` returns an `NSAppearance *` whose `.name` is an
        // `NSString *`.
        let appearance: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*window, effectiveAppearance] };
        let Some(appearance) = appearance else {
            return false;
        };
        let name: Option<Retained<NSString>> = unsafe { msg_send![&*appearance, name] };
        name.is_some_and(|n| n.to_string().contains("Dark"))
    }

    pub(super) fn owns_background(label: &str) -> bool {
        OWNED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(label)
    }

    pub(super) fn set_window_glass(
        window: WebviewWindow,
        enabled: bool,
        explicit_dark: Option<bool>,
    ) -> Result<(), String> {
        let label = window.label().to_owned();
        if enabled {
            let dark = explicit_dark
                .unwrap_or_else(|| window.theme().is_ok_and(|t| t == tauri::Theme::Dark));
            let newly_owned = OWNED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(label.clone());
            let label_for_cb = label.clone();
            if let Err(e) = window.with_webview(move |wv| {
                enable_on_main(&label_for_cb, wv.inner(), dark, explicit_dark);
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
            let dark = explicit_dark
                .unwrap_or_else(|| window.theme().is_ok_and(|t| t == tauri::Theme::Dark));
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

    fn refresh_entry_theme(mtm: MainThreadMarker, entry: &mut WindowBackdrop, dark: bool) {
        entry.dark = dark;
        match &entry.view {
            BehindView::Glass(old) => {
                let Some(parent) = (unsafe { old.superview() }) else {
                    return;
                };
                let glass = NSGlassEffectView::new(mtm);
                glass.setStyle(NSGlassEffectViewStyle::Regular);
                apply_appearance(glass.as_super(), dark);
                glass.setTintColor(Some(&backdrop_tint(dark, true)));
                glass.setFrame(old.frame());
                glass.setAutoresizingMask(old.autoresizingMask());
                glass.setHidden(old.isHidden());
                parent.addSubview_positioned_relativeTo(
                    &glass,
                    NSWindowOrderingMode::Below,
                    Some(&entry.webview),
                );
                old.removeFromSuperview();
                entry.view = BehindView::Glass(glass);
            }
            BehindView::Visual { effect, tint } => {
                apply_appearance(effect.as_super(), dark);
                tint.set_color(backdrop_tint(dark, false));
            }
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
            let dark = entry
                .explicit_dark
                .unwrap_or_else(|| window_is_dark(&entry.webview));
            refresh_entry_theme(mtm, entry, dark);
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

    fn make_behind_view(mtm: MainThreadMarker, dark: bool) -> BehindView {
        let behind = if glass_available() {
            let glass = NSGlassEffectView::new(mtm);
            glass.setStyle(NSGlassEffectViewStyle::Regular);
            glass.setTintColor(Some(&backdrop_tint(dark, true)));
            BehindView::Glass(glass)
        } else {
            let effect = NSVisualEffectView::new(mtm);
            effect.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
            effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            effect.setState(NSVisualEffectState::FollowsWindowActiveState);
            let tint = TintView::new(mtm, effect.bounds(), backdrop_tint(dark, false));
            effect.addSubview(&tint);
            BehindView::Visual { effect, tint }
        };
        let view = behind.as_view();
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        apply_appearance(view, dark);
        behind
    }

    fn enable_on_main(
        label: &str,
        webview_ptr: *mut c_void,
        dark: bool,
        explicit_dark: Option<bool>,
    ) {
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
            let existed = map.contains_key(label);
            let entry = map.entry(label.to_owned()).or_insert_with(|| {
                let view = make_behind_view(mtm, dark);
                parent.addSubview_positioned_relativeTo(
                    view.as_view(),
                    NSWindowOrderingMode::Below,
                    Some(&webview),
                );
                WindowBackdrop {
                    webview: webview.clone(),
                    view,
                    dark,
                    explicit_dark,
                }
            });
            if explicit_dark.is_some() {
                entry.explicit_dark = explicit_dark;
            }
            if existed && entry.dark != dark {
                refresh_entry_theme(mtm, entry, dark);
            }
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
            let r = backdrop_rect(NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(1200.0, 800.0),
            ));
            assert_eq!(r.origin.x, -BACKDROP_BLEED);
            assert_eq!(r.origin.y, -BACKDROP_BLEED);
            assert_eq!(r.size.width, 1200.0 + 2.0 * BACKDROP_BLEED);
            assert_eq!(r.size.height, 800.0 + 2.0 * BACKDROP_BLEED);
        }

        #[test]
        fn backdrop_rect_clamps_negative_size() {
            let r = backdrop_rect(NSRect::new(
                NSPoint::new(10.0, 20.0),
                NSSize::new(-5.0, -1.0),
            ));
            assert_eq!(r.origin.x, 10.0 - BACKDROP_BLEED);
            assert_eq!(r.origin.y, 20.0 - BACKDROP_BLEED);
            assert_eq!(r.size.width, 2.0 * BACKDROP_BLEED);
            assert_eq!(r.size.height, 2.0 * BACKDROP_BLEED);
        }

        #[test]
        fn behind_tint_alpha_matches_198() {
            assert_eq!(behind_tint_alpha(true, true), 0.65);
            assert_eq!(behind_tint_alpha(false, true), 0.62);
            assert_eq!(behind_tint_alpha(true, false), 0.48);
            assert_eq!(behind_tint_alpha(false, false), 0.45);
        }

        #[test]
        fn tint_rgba_uses_theme_page_colors() {
            let (r, g, b, a) = tint_rgba(true, true);
            assert!((r - 0x12 as f64 / 255.0).abs() < 1e-6);
            assert!((g - 0x10 as f64 / 255.0).abs() < 1e-6);
            assert!((b - 0x0e as f64 / 255.0).abs() < 1e-6);
            assert_eq!(a, 0.65);

            let (r, g, b, a) = tint_rgba(false, true);
            assert!((r - 0xe8 as f64 / 255.0).abs() < 1e-6);
            assert!((g - 0xdc as f64 / 255.0).abs() < 1e-6);
            assert!((b - 0xc8 as f64 / 255.0).abs() < 1e-6);
            assert_eq!(a, 0.62);
        }
    }
}
