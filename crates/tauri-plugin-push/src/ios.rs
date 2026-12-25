//! iOS APNs push registration via pure Rust `objc2` (design 42 §6.4 / §7.2).
//!
//! - Idempotently adds `application:didRegisterForRemoteNotificationsWithDeviceToken:` and
//!   `application:didFailToRegisterForRemoteNotificationsWithError:` to tao's `UIApplicationDelegate`
//!   class via `class_addMethod`.
//! - Installs a `UNUserNotificationCenterDelegate` that implements **only**
//!   `userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:` (emitting
//!   `push-tapped` for push taps and forwarding local notification taps to any prior delegate).
//!   `willPresentNotification` is intentionally **not** implemented so foreground remote pushes
//!   remain silent per design 42 §0.5.
//! - Compiles and runs cleanly without `aps-environment` in `desktop_iOS.entitlements`: APNs
//!   reports failure through `didFailToRegisterForRemoteNotificationsWithError:`, which logs a
//!   warning and resolves `register` with `None` (`null`).

use std::cell::RefCell;
use std::mem::transmute;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, ffi, msg_send, sel,
};
use objc2_foundation::{
    NSArray, NSBundle, NSData, NSDictionary, NSError, NSJSONSerialization, NSJSONWritingOptions,
    NSObject, NSObjectProtocol, NSSet, NSString,
};
use objc2_ui_kit::{UIApplication, UIApplicationDelegate};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNNotificationAction, UNNotificationActionIcon,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier,
    UNNotificationResponse, UNNotificationSettings, UNPushNotificationTrigger,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::oneshot;

use crate::events::EventBuffer;
use crate::models::{
    ACTION_CALL_ME, ACTION_DEFAULT, ACTION_READ_ALOUD, CATEGORY_NEEDS_YOU, CATEGORY_RESPONSE_READY,
    CATEGORY_TURN_FAILED, FAMILY_APNS, PushPermission, PushStatusPayload, PushTapPayload,
    PushTokenPayload, encode_apns_token, is_theuth_category, parse_push_tap_payload,
};

/// Timeout waiting for `didRegisterForRemoteNotificationsWithDeviceToken:` or `didFailToRegister…`.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(10);

/// `NSCocoaErrorDomain` code 3000: no valid `aps-environment` entitlement string found for the app.
const APNS_NO_ENTITLEMENT_ERROR_CODE: isize = 3000;

type DidRegisterImp = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, *mut NSData);
type DidFailImp = unsafe extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, *mut NSError);
type TokenEmitter = Arc<dyn Fn(PushTokenPayload) + Send + Sync>;
type TapEmitter = Arc<dyn Fn(PushTapPayload) + Send + Sync>;

#[derive(Default)]
struct IosState {
    emit_token: Option<TokenEmitter>,
    emit_tapped: Option<TapEmitter>,
    cached: Option<PushTokenPayload>,
    unavailable: bool,
    pending: Vec<oneshot::Sender<Option<PushTokenPayload>>>,
}

static STATE: OnceLock<Mutex<IosState>> = OnceLock::new();
static APP_DELEGATE_INSTALLED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Strong reference keeping our `UNUserNotificationCenterDelegate` alive while
    /// `UNUserNotificationCenter.delegate` holds a weak reference to it.
    static CENTER_DELEGATE: RefCell<Option<Retained<PushCenterDelegate>>> =
        const { RefCell::new(None) };

    /// Strong reference keeping `UIApplication.delegate` alive when the fallback path must toggle
    /// `setDelegate(None)` -> `setDelegate(Some(&delegate))` after `UIApplicationMain`.
    /// `UIApplication.delegate` is `@property(assign)`: `UIApplicationMain` owns the delegate it
    /// creates only until `setDelegate:` clears it, after which `setDelegate(Some(..))` stores an
    /// unretained pointer.
    static APP_DELEGATE: RefCell<Option<Retained<ProtocolObject<dyn UIApplicationDelegate>>>> =
        const { RefCell::new(None) };
}

fn state() -> &'static Mutex<IosState> {
    STATE.get_or_init(|| Mutex::new(IosState::default()))
}

/// Wire Tauri event emitters and install notification delegates on the main thread.
pub(crate) fn init<R: Runtime>(app: &AppHandle<R>) {
    let token_app = app.clone();
    let tap_app = app.clone();
    {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.emit_token = Some(Arc::new(move |payload: PushTokenPayload| {
            token_app
                .state::<EventBuffer>()
                .on_token(&token_app, payload);
        }));
        st.emit_tapped = Some(Arc::new(move |payload: PushTapPayload| {
            tap_app.state::<EventBuffer>().on_tap(&tap_app, payload);
        }));
    }

    // Plugin `setup` runs inside `Builder::build()` after `tao::EventLoop::new()` has registered
    // the `AppDelegate` class, but BEFORE `app.run()` enters `UIApplicationMain`: there is no
    // `UIApplication` yet, so nothing here may touch `sharedApplication` (2.35.0 aborted on every
    // launch doing exactly that).
    // - Install the `UNUserNotificationCenterDelegate` now so cold-launch push taps reach it.
    // - Attach the APNs methods directly to tao's `AppDelegate` class before `UIApplicationMain`
    //   instantiates it, so UIKit caches them on first `setDelegate:` without ever needing a
    //   post-launch `setDelegate(None)` toggle. `register()` still checks the live delegate class
    //   as a fallback.
    if let Some(mtm) = MainThreadMarker::new() {
        install_center_delegate(mtm);
        install_app_delegate_methods_on_registered_class();
    } else {
        let _ = app.run_on_main_thread(|| {
            if let Some(mtm) = MainThreadMarker::new() {
                install_center_delegate(mtm);
                install_app_delegate_methods_on_registered_class();
            }
        });
    }
}

/// Request notification authorization (when undecided), register with APNs, and resolve with the
/// device token payload (or `None` when denied, unentitled, or timed out).
pub(crate) async fn register<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<PushTokenPayload>, String> {
    let auth = get_authorization_status().await;
    match auth {
        UNAuthorizationStatus::Denied => return Ok(None),
        UNAuthorizationStatus::NotDetermined => {
            if !request_authorization().await {
                return Ok(None);
            }
        }
        UNAuthorizationStatus::Authorized
        | UNAuthorizationStatus::Provisional
        | UNAuthorizationStatus::Ephemeral => {}
        _ => {}
    }

    let (tx, rx) = oneshot::channel();
    {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.pending.push(tx);
    }

    let dispatch = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!("push: register callback did not execute on main thread");
            resolve_pending(None);
            return;
        };
        install_center_delegate(mtm);
        if !install_app_delegate_methods(mtm) {
            resolve_pending(None);
            return;
        }
        let Some(ui_app) = shared_application(mtm) else {
            resolve_pending(None);
            return;
        };
        ui_app.registerForRemoteNotifications();
    });

    if let Err(err) = dispatch {
        tracing::warn!("push: failed to dispatch APNs registration onto main thread: {err}");
        resolve_pending(None);
        return Ok(None);
    }

    match tokio::time::timeout(REGISTER_TIMEOUT, rx).await {
        Ok(Ok(token)) => Ok(token),
        Ok(Err(_)) => Ok(None),
        Err(_) => {
            tracing::warn!("push: APNs registration timed out after 10s");
            let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
            st.pending.retain(|tx| !tx.is_closed());
            Ok(st.cached.clone())
        }
    }
}

/// Unregister from APNs and clear the cached device token.
pub(crate) async fn unregister<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.cached = None;
    }

    let (tx, rx) = oneshot::channel::<()>();
    let dispatch = app.run_on_main_thread(move || {
        if let Some(mtm) = MainThreadMarker::new()
            && let Some(ui_app) = shared_application(mtm)
        {
            ui_app.unregisterForRemoteNotifications();
        }
        let _ = tx.send(());
    });
    if let Err(err) = dispatch {
        tracing::warn!("push: failed to dispatch APNs unregister onto main thread: {err}");
        return Ok(());
    }
    let _ = rx.await;
    Ok(())
}

/// Read current `UNUserNotificationCenter` authorization status and cached APNs token.
pub(crate) async fn status<R: Runtime>(_app: AppHandle<R>) -> Result<PushStatusPayload, String> {
    let auth = get_authorization_status().await;
    let permission = match auth {
        UNAuthorizationStatus::Authorized
        | UNAuthorizationStatus::Provisional
        | UNAuthorizationStatus::Ephemeral => PushPermission::Granted,
        UNAuthorizationStatus::Denied => PushPermission::Denied,
        UNAuthorizationStatus::NotDetermined => PushPermission::Prompt,
        _ => PushPermission::Unknown,
    };

    let (token, unavailable) = {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        (st.cached.clone(), st.unavailable)
    };

    Ok(PushStatusPayload {
        supported: !unavailable,
        permission,
        registered: token.is_some(),
        token,
    })
}

async fn get_authorization_status() -> UNAuthorizationStatus {
    let (tx, rx) = oneshot::channel();
    {
        let tx = Arc::new(Mutex::new(Some(tx)));
        let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: Apple passes a valid `UNNotificationSettings` object to the completion handler.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            if let Some(tx) = tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(status);
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .getNotificationSettingsWithCompletionHandler(&block);
    }

    rx.await.unwrap_or(UNAuthorizationStatus::NotDetermined)
}

async fn request_authorization() -> bool {
    let (tx, rx) = oneshot::channel();
    {
        let tx = Arc::new(Mutex::new(Some(tx)));
        let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: Apple passes either a valid `NSError*` or null to the completion handler.
            if let Some(err) = unsafe { error.as_ref() } {
                tracing::warn!(
                    "push: notification authorization request failed: {}",
                    err.localizedDescription()
                );
            }
            if let Some(tx) = tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(granted.as_bool());
            }
        });
        let options = UNAuthorizationOptions::Alert
            | UNAuthorizationOptions::Sound
            | UNAuthorizationOptions::Badge;
        UNUserNotificationCenter::currentNotificationCenter()
            .requestAuthorizationWithOptions_completionHandler(options, &block);
    }

    rx.await.unwrap_or(false)
}

/// `UIApplication.sharedApplication`, or `None` before `UIApplicationMain` has created it.
/// objc2-ui-kit's binding returns a non-null `Retained` and panics on nil, which aborts the app
/// when called from plugin `setup` (it runs before the event loop starts).
fn shared_application(_mtm: MainThreadMarker) -> Option<Retained<UIApplication>> {
    // SAFETY: `+[UIApplication sharedApplication]` takes no arguments and returns the singleton or nil.
    unsafe { msg_send![UIApplication::class(), sharedApplication] }
}

/// Idempotently add APNs delegate IMPs to `cls`. Returns `(added_register, added_fail)`.
fn add_apns_methods_to_class(cls: &AnyClass) -> (bool, bool) {
    if std::ptr::eq(cls, NSObject::class()) {
        tracing::warn!("push: refusing to attach APNs delegate methods to NSObject");
        return (false, false);
    }
    let cls_mut = (cls as *const AnyClass).cast_mut();
    // SAFETY: both callbacks match the ObjC `v@:@@` encoding (void return, self, _cmd,
    // `UIApplication*`, `NSData*` / `NSError*`). `class_addMethod` is idempotent and returns
    // `YES` only when the method was added to `cls` on this call.
    unsafe {
        let added_register = ffi::class_addMethod(
            cls_mut,
            sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:),
            transmute::<DidRegisterImp, Imp>(did_register_for_remote_notifications),
            c"v@:@@".as_ptr(),
        )
        .as_bool();
        let added_fail = ffi::class_addMethod(
            cls_mut,
            sel!(application:didFailToRegisterForRemoteNotificationsWithError:),
            transmute::<DidFailImp, Imp>(did_fail_to_register_for_remote_notifications),
            c"v@:@@".as_ptr(),
        )
        .as_bool();
        (added_register, added_fail)
    }
}

/// Attach APNs delegate IMPs to tao's `AppDelegate` class before `UIApplicationMain` instantiates
/// it, so UIKit inspects them on initial `setDelegate:` without needing a `setDelegate(None)`
/// refresh later.
fn install_app_delegate_methods_on_registered_class() {
    if let Some(cls) = AnyClass::get(c"AppDelegate") {
        let _ = add_apns_methods_to_class(cls);
    }
}

/// Idempotently add APNs delegate IMPs to `UIApplication.sharedApplication.delegate`'s class.
fn install_app_delegate_methods(mtm: MainThreadMarker) -> bool {
    if APP_DELEGATE_INSTALLED.load(Ordering::Acquire) {
        return true;
    }

    let Some(app) = shared_application(mtm) else {
        tracing::debug!("push: UIApplication not created yet; APNs delegate methods deferred");
        return false;
    };
    // SAFETY: called on the main thread; `delegate()` returns tao's live `AppDelegate`.
    let Some(delegate) = (unsafe { app.delegate() }) else {
        tracing::warn!("push: UIApplication.delegate is nil; cannot install APNs delegate methods");
        return false;
    };

    let delegate_ptr: *const AnyObject = Retained::as_ptr(&delegate).cast();
    // SAFETY: `ProtocolObject<dyn UIApplicationDelegate>` is layout-compatible with `AnyObject`
    // and `delegate` is retained for the duration of this call.
    let cls: &AnyClass = unsafe { (*delegate_ptr).class() };
    if std::ptr::eq(cls, NSObject::class()) {
        tracing::warn!(
            "push: UIApplication.delegate is raw NSObject; skipping APNs delegate install"
        );
        return false;
    }

    let (added_register, added_fail) = add_apns_methods_to_class(cls);

    if added_register || added_fail {
        // UIKit caches `respondsToSelector:` results when `setDelegate:` is called; toggling
        // `None` -> `Some(&same_delegate)` on the main thread forces UIKit to re-read the newly
        // attached APNs delegate methods.
        //
        // `UIApplication.delegate` is `@property(assign)`. `UIApplicationMain` owns the delegate
        // it instantiates only until `setDelegate(None)` releases it; `setDelegate(Some(..))` does
        // NOT retain it. Store a strong ref in `APP_DELEGATE` before toggling so the delegate
        // stays alive for the lifetime of the app instead of dangling once `delegate` drops.
        APP_DELEGATE.with_borrow_mut(|slot| {
            *slot = Some(delegate.clone());
        });
        // SAFETY: `delegate` is strongly retained both locally and in `APP_DELEGATE`.
        unsafe {
            app.setDelegate(None);
            app.setDelegate(Some(&delegate));
        }
    }

    APP_DELEGATE_INSTALLED.store(true, Ordering::Release);
    true
}

unsafe extern "C-unwind" fn did_register_for_remote_notifications(
    _this: &AnyObject,
    _cmd: Sel,
    _application: &AnyObject,
    device_token: *mut NSData,
) {
    // SAFETY: UIKit passes a valid `NSData*` for the duration of this delegate callback.
    let Some(data) = (unsafe { device_token.as_ref() }) else {
        resolve_pending(None);
        return;
    };
    let bytes = data.to_vec();
    let Some(token) = encode_apns_token(&bytes) else {
        resolve_pending(None);
        return;
    };
    let payload = PushTokenPayload {
        family: FAMILY_APNS,
        token,
        app: bundle_identifier(),
        sandbox: cfg!(debug_assertions),
    };
    on_token_received(payload);
}

unsafe extern "C-unwind" fn did_fail_to_register_for_remote_notifications(
    _this: &AnyObject,
    _cmd: Sel,
    _application: &AnyObject,
    error: *mut NSError,
) {
    // SAFETY: UIKit passes a valid `NSError*` (or nil) for the duration of this callback.
    let err_ref = unsafe { error.as_ref() };
    let code = err_ref.map(|e| e.code());
    let desc = err_ref
        .map(|e| e.localizedDescription().to_string())
        .unwrap_or_else(|| "unknown error".to_owned());
    tracing::warn!(code, "push: APNs registration failed: {desc}");
    if code == Some(APNS_NO_ENTITLEMENT_ERROR_CODE) {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.unavailable = true;
    }
    resolve_pending(None);
}

fn bundle_identifier() -> String {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "io.theuth.ios".to_owned())
}

fn on_token_received(payload: PushTokenPayload) {
    let emitter = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.unavailable = false;
        st.cached = Some(payload.clone());
        for tx in st.pending.drain(..) {
            let _ = tx.send(Some(payload.clone()));
        }
        st.emit_token.clone()
    };
    if let Some(emit) = emitter {
        emit(payload);
    }
}

fn resolve_pending(value: Option<PushTokenPayload>) {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    for tx in st.pending.drain(..) {
        let _ = tx.send(value.clone());
    }
}

fn emit_tapped(payload: PushTapPayload) {
    let emitter = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .emit_tapped
        .clone();
    if let Some(emit) = emitter {
        emit(payload);
    }
}

/// Extract the `userInfo["theuth"]` dictionary (or JSON string) as a `serde_json::Value`.
fn extract_theuth_metadata(user_info: &NSDictionary) -> Option<serde_json::Value> {
    let key = NSString::from_str("theuth");
    // SAFETY: `objectForKey:` is a standard `NSDictionary` lookup taking any ObjC object key.
    let obj: Option<Retained<AnyObject>> = unsafe { msg_send![user_info, objectForKey: &*key] };
    let obj = obj?;
    // SAFETY: `isValidJSONObject:` checks whether `obj` can be serialized without throwing an ObjC exception.
    let valid = unsafe { NSJSONSerialization::isValidJSONObject(&obj) };
    if valid {
        // SAFETY: `obj` was verified by `isValidJSONObject:`.
        let data = unsafe {
            NSJSONSerialization::dataWithJSONObject_options_error(
                &obj,
                NSJSONWritingOptions::empty(),
            )
        }
        .ok()?;
        let bytes = data.to_vec();
        return serde_json::from_slice(&bytes).ok();
    }
    if let Ok(ns_str) = obj.downcast::<NSString>() {
        return serde_json::from_str(&ns_str.to_string()).ok();
    }
    None
}

/// Register theuth's interactive APNs notification categories on `UNUserNotificationCenter`:
/// - `theuth.response_ready`: "Read aloud" (`theuth.read_aloud`, `.foreground` so AVAudioSession
///   playback and engine RPC run reliably even after cold-start / suspension).
/// - `theuth.needs_you`: "Call me" (`theuth.call_me`, `.foreground`) + default tap to open chat.
/// - `theuth.turn_failed`: no custom actions.
fn register_notification_categories(center: &UNUserNotificationCenter) {
    let read_aloud_icon = UNNotificationActionIcon::iconWithSystemImageName(&NSString::from_str(
        "speaker.wave.2.fill",
    ));
    let read_aloud = UNNotificationAction::actionWithIdentifier_title_options_icon(
        &NSString::from_str(ACTION_READ_ALOUD),
        &NSString::from_str("Read aloud"),
        UNNotificationActionOptions::Foreground,
        Some(&read_aloud_icon),
    );

    let call_me_icon =
        UNNotificationActionIcon::iconWithSystemImageName(&NSString::from_str("phone.fill"));
    let call_me = UNNotificationAction::actionWithIdentifier_title_options_icon(
        &NSString::from_str(ACTION_CALL_ME),
        &NSString::from_str("Call me"),
        UNNotificationActionOptions::Foreground,
        Some(&call_me_icon),
    );

    let empty_intents: Retained<NSArray<NSString>> = NSArray::from_retained_slice(&[]);
    let empty_actions: Retained<NSArray<UNNotificationAction>> = NSArray::from_retained_slice(&[]);

    let cat_response_ready =
        UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
            &NSString::from_str(CATEGORY_RESPONSE_READY),
            &NSArray::from_retained_slice(&[read_aloud]),
            &empty_intents,
            UNNotificationCategoryOptions::empty(),
        );
    let cat_needs_you =
        UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
            &NSString::from_str(CATEGORY_NEEDS_YOU),
            &NSArray::from_retained_slice(&[call_me]),
            &empty_intents,
            UNNotificationCategoryOptions::empty(),
        );
    let cat_turn_failed =
        UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
            &NSString::from_str(CATEGORY_TURN_FAILED),
            &empty_actions,
            &empty_intents,
            UNNotificationCategoryOptions::empty(),
        );

    let categories =
        NSSet::from_retained_slice(&[cat_response_ready, cat_needs_you, cat_turn_failed]);
    center.setNotificationCategories(&categories);
}

struct PushCenterDelegateIvars {
    previous: Option<Retained<ProtocolObject<dyn UNUserNotificationCenterDelegate>>>,
}

define_class!(
    /// `UNUserNotificationCenterDelegate` that handles push notification taps via
    /// `didReceiveNotificationResponse` and intentionally omits `willPresentNotification` so
    /// foreground remote pushes remain silent (design 42 §0.5 / §6.4).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PushCenterDelegateIvars]
    struct PushCenterDelegate;

    unsafe impl NSObjectProtocol for PushCenterDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for PushCenterDelegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        #[allow(non_snake_case)]
        fn userNotificationCenter_didReceiveNotificationResponse_withCompletionHandler(
            &self,
            center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let request = response.notification().request();
            let content = request.content();
            let category_str = content.categoryIdentifier().to_string();
            let user_info = content.userInfo();
            let theuth_meta = extract_theuth_metadata(&user_info);
            let is_push = request
                .trigger()
                .is_some_and(|t| t.isKindOfClass(UNPushNotificationTrigger::class()));
            if is_push || is_theuth_category(&category_str) || theuth_meta.is_some() {
                // SAFETY: `UNNotificationDismissActionIdentifier` and `UNNotificationDefaultActionIdentifier`
                // are immutable framework constants.
                let dismiss_id = unsafe { UNNotificationDismissActionIdentifier };
                let action_ns = response.actionIdentifier();
                if &*action_ns != dismiss_id {
                    let default_id = unsafe { UNNotificationDefaultActionIdentifier };
                    let action_str = if &*action_ns == default_id {
                        ACTION_DEFAULT.to_owned()
                    } else {
                        action_ns.to_string()
                    };
                    let payload = parse_push_tap_payload(
                        Some(&action_str),
                        if category_str.is_empty() {
                            None
                        } else {
                            Some(&category_str)
                        },
                        theuth_meta.as_ref(),
                    );
                    tracing::info!(
                        action = ?payload.action,
                        category = ?payload.category,
                        has_session = payload.session.is_some(),
                        has_attention = payload.attention.is_some(),
                        has_engine = payload.engine.is_some(),
                        "push: iOS notification tap received"
                    );
                    emit_tapped(payload);
                }
                completion_handler.call(());
                return;
            }
            if let Some(prev) = &self.ivars().previous {
                let responds = prev.respondsToSelector(sel!(
                    userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:
                ));
                if responds {
                    prev.userNotificationCenter_didReceiveNotificationResponse_withCompletionHandler(
                        center,
                        response,
                        completion_handler,
                    );
                    return;
                }
            }
            completion_handler.call(());
        }
    }
);

impl PushCenterDelegate {
    fn new(
        mtm: MainThreadMarker,
        previous: Option<Retained<ProtocolObject<dyn UNUserNotificationCenterDelegate>>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PushCenterDelegateIvars { previous });
        // SAFETY: `NSObject`'s `init` on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// Idempotently install [`PushCenterDelegate`] on `UNUserNotificationCenter.currentNotificationCenter`.
fn install_center_delegate(mtm: MainThreadMarker) {
    CENTER_DELEGATE.with_borrow_mut(|slot| {
        if slot.is_some() {
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        register_notification_categories(&center);
        let previous = center.delegate();
        let delegate = PushCenterDelegate::new(mtm, previous);
        let proto = ProtocolObject::from_ref(&*delegate);
        center.setDelegate(Some(proto));
        *slot = Some(delegate);
    });
}
