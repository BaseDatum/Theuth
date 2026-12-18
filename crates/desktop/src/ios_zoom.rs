//! Disable whole-interface pinch/zoom on the main iOS `WKWebView`.
//!
//! Individual zoomable panes (images, PDFs, diagrams, whiteboards) handle pinch-to-zoom inside the
//! web UI (`PinchZoom` / `[data-pinch-zoom]`). WebKit on iOS can still zoom the entire `WKWebView`
//! through its `UIScrollView` despite viewport/JS guards, so we lock the main webview's scroll view
//! at 1×, disable zoom bounce and its native pinch recognizer, and return `nil` from
//! `viewForZoomingInScrollView:` for the main scroll view only (leaving child `web-*` tiles intact).

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{ffi, msg_send, sel};

type ViewForZooming =
    unsafe extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> *mut AnyObject;

static MAIN_SCROLL_VIEW: AtomicUsize = AtomicUsize::new(0);
static ORIG_VIEW_FOR_ZOOMING: OnceLock<Option<ViewForZooming>> = OnceLock::new();

/// Lock the main `WKWebView`'s `UIScrollView` against native page zooming. Main thread only.
pub fn lock(webview: *mut c_void) {
    // SAFETY: Tauri hands out the live `WKWebView` pointer for the duration of `with_webview`.
    let Some(webview) = (unsafe { webview.cast::<AnyObject>().as_ref() }) else {
        return;
    };
    // SAFETY: `scrollView` is a standard UIKit property on `WKWebView`.
    let scroll: *mut AnyObject = unsafe { msg_send![webview, scrollView] };
    let Some(scroll_ref) = (unsafe { scroll.as_ref() }) else {
        return;
    };
    MAIN_SCROLL_VIEW.store(scroll as usize, Ordering::SeqCst);

    // SAFETY: plain `UIScrollView` / `UIGestureRecognizer` property setters on the main thread.
    unsafe {
        let _: () = msg_send![scroll_ref, setMinimumZoomScale: 1.0_f64];
        let _: () = msg_send![scroll_ref, setMaximumZoomScale: 1.0_f64];
        let _: () = msg_send![scroll_ref, setBouncesZoom: Bool::new(false)];
        // The web view must fill the screen: with the default `.automatic` WebKit insets the layout by the safe
        // area (idle `innerHeight` 763 on an 844 pt iPhone), so `env(safe-area-inset-*)` reads 0 and the shell
        // stops short. `viewport-fit=cover` is already set; `.never` (2) lets the page span the screen and
        // carry the insets in `env()`.
        let _: () = msg_send![scroll_ref, setContentInsetAdjustmentBehavior: 2_isize];
        let pinch: *mut AnyObject = msg_send![scroll_ref, pinchGestureRecognizer];
        if let Some(pinch) = pinch.as_ref() {
            let _: () = msg_send![pinch, setEnabled: Bool::new(false)];
        }
    }

    // SAFETY: `delegate` is a nullable `id<UIScrollViewDelegate>` property on `UIScrollView`.
    let delegate: *mut AnyObject = unsafe { msg_send![scroll_ref, delegate] };
    let Some(delegate) = (unsafe { delegate.as_ref() }) else {
        return;
    };
    let cls = delegate.class();
    let cls_mut = (cls as *const AnyClass).cast_mut();
    let _ = ORIG_VIEW_FOR_ZOOMING.get_or_init(|| {
        let inherited = cls
            .instance_method(sel!(viewForZoomingInScrollView:))
            .map(|m| m.implementation());
        // SAFETY: `view_for_zooming` matches the `@@:@` ObjC encoding (id return, self, _cmd, scrollView).
        let previous = unsafe {
            ffi::class_replaceMethod(
                cls_mut,
                sel!(viewForZoomingInScrollView:),
                transmute::<ViewForZooming, Imp>(view_for_zooming),
                c"@@:@".as_ptr(),
            )
        };
        previous
            .or(inherited)
            .map(|imp| unsafe { transmute::<Imp, ViewForZooming>(imp) })
    });
}

unsafe extern "C-unwind" fn view_for_zooming(
    this: &AnyObject,
    cmd: Sel,
    scroll_view: *mut AnyObject,
) -> *mut AnyObject {
    if !scroll_view.is_null() && scroll_view as usize == MAIN_SCROLL_VIEW.load(Ordering::SeqCst) {
        return null_mut();
    }
    if let Some(orig) = ORIG_VIEW_FOR_ZOOMING.get().copied().flatten() {
        // SAFETY: forwarding to the original delegate implementation for a non-main scroll view.
        return unsafe { orig(this, cmd, scroll_view) };
    }
    // If the delegate was a forwarding proxy (`WKScrollViewDelegateForwarder`) without a direct IMP,
    // ask the scroll view's owning `WKWebView` (`superview`) so child `web-*` tiles keep zooming.
    if let Some(sv) = unsafe { scroll_view.as_ref() } {
        let owner: *mut AnyObject = unsafe { msg_send![sv, superview] };
        if let Some(owner) = unsafe { owner.as_ref() } {
            let responds: Bool =
                unsafe { msg_send![owner, respondsToSelector: sel!(viewForZoomingInScrollView:)] };
            if responds.as_bool() {
                let view: *mut AnyObject =
                    unsafe { msg_send![owner, viewForZoomingInScrollView: scroll_view] };
                return view;
            }
        }
    }
    null_mut()
}
