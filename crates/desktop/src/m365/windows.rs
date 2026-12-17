//! Windows: read the `Authorization` header of OWA's requests from WebView2 itself, as the companion
//! does. `AddWebResourceRequestedFilterWithRequestSourceKinds(…, ALL)` (WebView2 runtime with
//! `ICoreWebView2_22`) also reports requests of dedicated, shared and service workers, which the page
//! script cannot see; older runtimes fall back to the document-only filter. The filters are anchored to
//! the cloud's hosts ([`Cloud::capture_filters`]), so no other request is ever offered to the handler.
//! The handler only reads headers: it never sets a response, so the request goes on unchanged.

use tauri::{Manager as _, Runtime, Url, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER,
    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER, ICoreWebView2, ICoreWebView2_22,
    ICoreWebView2WebResourceRequestedEventArgs, ICoreWebView2WebResourceRequestedEventArgs2,
};
use webview2_com::{WebResourceRequestedEventHandler, take_pwstr};
use windows_core::{BOOL, HSTRING, Interface, PWSTR, w};

use super::origins::Cloud;
use super::{Site, Source, on_token};

/// Register the filters and the handler on `window`'s WebView2 (on the main thread, via `with_webview`).
pub(super) fn install<R: Runtime>(window: &WebviewWindow<R>, cloud: &'static Cloud, site: Site) {
    let app = window.app_handle().clone();
    let result = window.with_webview(move |platform| {
        // SAFETY: WebView2 COM calls on the thread `with_webview` runs us on (the webview's UI thread).
        let installed = unsafe { register(&platform.controller(), cloud, site, app) };
        match installed {
            Ok(kinds) => tracing::info!(?site, source_kinds = kinds, "m365: WebView2 request capture installed"),
            Err(e) => tracing::warn!(?site, error = %e, "m365: WebView2 request capture unavailable; the page script still captures"),
        }
    });
    if let Err(e) = result {
        tracing::warn!(error = %e, "m365: with_webview failed; the page script still captures");
    }
}

unsafe fn register<R: Runtime>(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    cloud: &'static Cloud,
    site: Site,
    app: tauri::AppHandle<R>,
) -> windows_core::Result<&'static str> {
    unsafe {
        let core: ICoreWebView2 = controller.CoreWebView2()?;
        let with_kinds = core.cast::<ICoreWebView2_22>().ok();
        for filter in cloud.capture_filters(site) {
            let filter = HSTRING::from(filter);
            match &with_kinds {
                Some(core22) => core22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &filter,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?,
                None => core.AddWebResourceRequestedFilter(
                    &filter,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                )?,
            }
        }
        let mut token = 0i64;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
                if let (Some(sender), Some(args)) = (sender, args) {
                    // Errors here are a header we could not read: never fail the request over them.
                    if let Err(e) = on_request(&app, site, &sender, &args) {
                        tracing::debug!(error = %e, "m365: could not read a WebView2 request");
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        Ok(if with_kinds.is_some() {
            "all (document, workers, service workers)"
        } else {
            "document only (old WebView2 runtime)"
        })
    }
}

unsafe fn on_request<R: Runtime>(
    app: &tauri::AppHandle<R>,
    site: Site,
    sender: &ICoreWebView2,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
) -> windows_core::Result<()> {
    unsafe {
        let request = args.Request()?;
        let headers = request.Headers()?;
        let mut has = BOOL::default();
        headers.Contains(w!("Authorization"), &mut has)?;
        // No header: reported as a probe (empty token), so the log tells "no traffic" from "no token".
        let bearer = if has.as_bool() {
            let mut value = PWSTR::null();
            headers.GetHeader(w!("Authorization"), &mut value)?;
            take_pwstr(value)
        } else {
            String::new()
        };
        let mut uri = PWSTR::null();
        request.Uri(&mut uri)?;
        let uri = take_pwstr(uri);
        let mut source = PWSTR::null();
        sender.Source(&mut source)?;
        let page = take_pwstr(source);
        let (Ok(request_url), Ok(page_url)) = (Url::parse(&uri), Url::parse(&page)) else {
            return Ok(());
        };
        let kind = args
            .cast::<ICoreWebView2WebResourceRequestedEventArgs2>()
            .ok()
            .and_then(|a2| {
                let mut k = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS::default();
                a2.RequestedSourceKind(&mut k).ok().map(|()| kind_name(k))
            })
            .unwrap_or("unknown");
        on_token(
            app,
            site,
            &request_url,
            &page_url,
            &bearer,
            Source::WebView2(kind),
        );
        Ok(())
    }
}

fn kind_name(k: COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS) -> &'static str {
    if k == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT {
        "document"
    } else if k == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER {
        "shared worker"
    } else if k == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER {
        "service worker"
    } else {
        "other"
    }
}
