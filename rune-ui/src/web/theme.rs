//! Theme CSS variable injection, HTML bootstrap splicing, and WebView initialization scripts.
//!
//! Ported faithfully from:
//! - `crates/desktop/ui/src/lib/page-theme.ts` (40 T3/theuth CSS custom properties + MCP App vars)
//! - `crates/desktop/ui/src/lib/page-bootstrap.ts` (`BASE_CSS`, inert-element scan, `<head>` splice,
//!   `ResizeObserver` height reporting, console forwarding, link interception, `host-context-changed`,
//!   `describe-point`)
//! - `crates/desktop/src/webview.rs` (`LINKS_SCRIPT` for `Browser` views)

use serde_json::{Map, Value, json};

use super::WebSandbox;

/// Maximum console messages forwarded per page load (matches `page-bootstrap.ts` `CONSOLE_MAX`).
pub const CONSOLE_MAX: usize = 20;
/// Maximum characters per forwarded console line (matches `page-bootstrap.ts` `CONSOLE_CHARS`).
pub const CONSOLE_CHARS: usize = 500;

const FONT_SANS: &str = "ui-sans-serif, system-ui, sans-serif";
const FONT_MONO: &str =
    "\"SF Mono\", \"SFMono-Regular\", Menlo, Consolas, \"Liberation Mono\", monospace";

/// The 40 T3/theuth page CSS custom properties in exact `page-theme.ts` order:
/// `(css_var_name, light_value, dark_value)`.
pub const PAGE_VARS: &[(&str, &str, &str)] = &[
    ("--background", "#e8dcc8", "#12100e"),
    ("--foreground", "#1a1612", "#e8dcc8"),
    ("--muted", "#d4c4a8", "#2a241c"),
    ("--muted-foreground", "#6b5e4f", "#c9b89a"),
    ("--card", "#f3eadf", "#1c1915"),
    ("--card-foreground", "#1a1612", "#e8dcc8"),
    ("--popover", "#f3eadf", "#1c1915"),
    ("--popover-foreground", "#1a1612", "#e8dcc8"),
    ("--secondary", "#d4c4a8", "#2a241c"),
    ("--secondary-foreground", "#1a1612", "#e8dcc8"),
    ("--border", "#d4c4a8", "#2a241c"),
    ("--input", "#d4c4a8", "#2a241c"),
    ("--ring", "#1d5f82", "#52a2cc"),
    ("--primary", "#1a1612", "#e8dcc8"),
    ("--primary-foreground", "#e8dcc8", "#12100e"),
    // T3's `--accent` is the brand accent (Egyptian blue), not shadcn's neutral hover wash.
    ("--accent", "#1d5f82", "#52a2cc"),
    ("--accent-foreground", "#e8dcc8", "#12100e"),
    ("--accent-surface", "#1d5f821f", "#52a2cc26"),
    ("--accent-surface-foreground", "#154863", "#408cb5"),
    ("--destructive", "#8f2f1f", "#d95038"),
    ("--destructive-foreground", "#e8dcc8", "#12100e"),
    ("--destructive-surface", "#8f2f1f1f", "#d9503826"),
    ("--warning", "#1d5f82", "#52a2cc"),
    ("--warning-foreground", "#e8dcc8", "#12100e"),
    ("--warning-surface", "#1d5f821f", "#52a2cc26"),
    ("--success", "#265c47", "#4f9c7c"),
    ("--success-foreground", "#e8dcc8", "#12100e"),
    ("--info", "#3d6b66", "#5b8f8a"),
    ("--info-foreground", "#e8dcc8", "#12100e"),
    ("--code-background", "#c9b48a", "#3a3228"),
    ("--code-foreground", "#1a1612", "#e8dcc8"),
    ("--chart-1", "#1d5f82", "#52a2cc"),
    ("--chart-2", "#3d6b66", "#5b8f8a"),
    ("--chart-3", "#265c47", "#4f9c7c"),
    ("--chart-4", "#3c5a86", "#6f8fc0"),
    ("--chart-5", "#8f2f1f", "#d95038"),
    ("--chart-6", "#7d3f5c", "#b0708f"),
    ("--radius", "0.75rem", "0.75rem"),
    ("--font-sans", FONT_SANS, FONT_SANS),
    ("--font-mono", FONT_MONO, FONT_MONO),
];

/// Base stylesheet matching `page-bootstrap.ts` `BASE_CSS`.
pub fn base_css(transparent: bool) -> &'static str {
    if transparent {
        "html{background:transparent;color:var(--foreground);font-family:var(--font-sans);font-size:14px;line-height:1.5;-webkit-text-size-adjust:100%;scrollbar-width:none}\
         html::-webkit-scrollbar{display:none}body{margin:0;background:transparent}code,kbd,pre,samp{font-family:var(--font-mono)}"
    } else {
        "html{background:var(--background);color:var(--foreground);font-family:var(--font-sans);font-size:14px;line-height:1.5;-webkit-text-size-adjust:100%;scrollbar-width:none}\
         html::-webkit-scrollbar{display:none}body{margin:0}code,kbd,pre,samp{font-family:var(--font-mono)}"
    }
}

/// Format the CSS custom-property declarations for `dark` / `light`.
pub fn vars_css_block(dark: bool) -> String {
    let mut out = String::with_capacity(1400);
    for &(name, light_val, dark_val) in PAGE_VARS {
        out.push_str(name);
        out.push(':');
        out.push_str(if dark { dark_val } else { light_val });
        out.push(';');
    }
    out
}

/// Complete `<style id="theuth-theme">` stylesheet body for `dark` and `transparent`.
pub fn theme_stylesheet(dark: bool, transparent: bool) -> String {
    let scheme = if dark { "dark" } else { "light" };
    format!(
        ":root{{color-scheme:{scheme};{}}}{}",
        vars_css_block(dark),
        base_css(transparent),
    )
}

/// JSON-RPC `ui/notifications/host-context-changed` `params` payload matching `page-bootstrap.ts`.
pub fn host_context_params(dark: bool) -> Value {
    let mut vars = Map::with_capacity(PAGE_VARS.len());
    for &(name, light_val, dark_val) in PAGE_VARS {
        vars.insert(
            name.to_owned(),
            Value::String((if dark { dark_val } else { light_val }).to_owned()),
        );
    }
    json!({
        "theme": if dark { "dark" } else { "light" },
        "styles": { "variables": vars },
    })
}

/// Full JSON-RPC `ui/notifications/host-context-changed` notification message.
pub fn host_context_message(dark: bool) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "ui/notifications/host-context-changed",
        "params": host_context_params(dark),
    })
}

/// SEP-1865 `McpUiStyleVariables` (`light-dark(...)` pairs), matching `page-theme.ts`
/// `mcpAppStyleVariables()`.
#[allow(dead_code)]
pub fn mcp_app_style_variables() -> Value {
    let entries: &[(&str, &str)] = &[
        ("--color-background-primary", "light-dark(#e8dcc8, #12100e)"),
        ("--color-background-secondary", "light-dark(#f3eadf, #1c1915)"),
        ("--color-background-tertiary", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-background-inverse", "light-dark(#1a1612, #e8dcc8)"),
        ("--color-background-ghost", "transparent"),
        ("--color-background-info", "light-dark(#1d5f821f, #52a2cc26)"),
        ("--color-background-danger", "light-dark(#8f2f1f1f, #d9503826)"),
        ("--color-background-success", "light-dark(#265c47, #4f9c7c)"),
        ("--color-background-warning", "light-dark(#1d5f821f, #52a2cc26)"),
        ("--color-background-disabled", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-text-primary", "light-dark(#1a1612, #e8dcc8)"),
        ("--color-text-secondary", "light-dark(#6b5e4f, #c9b89a)"),
        ("--color-text-tertiary", "light-dark(#6b5e4f, #c9b89a)"),
        ("--color-text-inverse", "light-dark(#e8dcc8, #12100e)"),
        ("--color-text-info", "light-dark(#3d6b66, #5b8f8a)"),
        ("--color-text-danger", "light-dark(#8f2f1f, #d95038)"),
        ("--color-text-success", "light-dark(#265c47, #4f9c7c)"),
        ("--color-text-warning", "light-dark(#1d5f82, #52a2cc)"),
        ("--color-text-disabled", "light-dark(#6b5e4f, #c9b89a)"),
        ("--color-text-ghost", "light-dark(#6b5e4f, #c9b89a)"),
        ("--color-border-primary", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-border-secondary", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-border-tertiary", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-border-inverse", "light-dark(#1a1612, #e8dcc8)"),
        ("--color-border-info", "light-dark(#3d6b66, #5b8f8a)"),
        ("--color-border-danger", "light-dark(#8f2f1f, #d95038)"),
        ("--color-border-success", "light-dark(#265c47, #4f9c7c)"),
        ("--color-border-warning", "light-dark(#1d5f82, #52a2cc)"),
        ("--color-border-disabled", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-border-ghost", "transparent"),
        ("--color-ring-primary", "light-dark(#1d5f82, #52a2cc)"),
        ("--color-ring-secondary", "light-dark(#d4c4a8, #2a241c)"),
        ("--color-ring-inverse", "light-dark(#e8dcc8, #12100e)"),
        ("--color-ring-info", "light-dark(#3d6b66, #5b8f8a)"),
        ("--color-ring-danger", "light-dark(#8f2f1f, #d95038)"),
        ("--color-ring-success", "light-dark(#265c47, #4f9c7c)"),
        ("--color-ring-warning", "light-dark(#1d5f82, #52a2cc)"),
        ("--font-sans", FONT_SANS),
        ("--font-mono", FONT_MONO),
        ("--border-radius-xs", "0.25rem"),
        ("--border-radius-sm", "0.5rem"),
        ("--border-radius-md", "0.75rem"),
        ("--border-radius-lg", "1rem"),
        ("--border-radius-xl", "1.25rem"),
        ("--border-radius-full", "9999px"),
        ("--shadow-hairline", "0 1px 0 0 rgba(0, 0, 0, 0.06)"),
        ("--shadow-sm", "0 1px 2px 0 rgba(0, 0, 0, 0.08)"),
        ("--shadow-md", "0 4px 12px -2px rgba(0, 0, 0, 0.14)"),
        ("--shadow-lg", "0 10px 24px -4px rgba(0, 0, 0, 0.22)"),
    ];
    let mut map = serde_json::Map::with_capacity(entries.len());
    for &(k, v) in entries {
        map.insert(k.to_owned(), Value::String(v.to_owned()));
    }
    Value::Object(map)
}

/// Escape JSON for safe embedding inside `<script>` or `evaluate_script` JS expressions.
pub fn json_for_js(val: &Value) -> String {
    let raw = serde_json::to_string(val).unwrap_or_else(|_| "null".to_owned());
    raw.replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Escape an HTML attribute value (`"`, `&`, `<`, `>`).
fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// JS snippet executed via `evaluate_script` when the app's light/dark theme flips live.
pub fn theme_update_script(dark: bool, transparent: bool) -> String {
    let ctx = json_for_js(&host_context_params(dark));
    let msg = json_for_js(&host_context_message(dark));
    let base = serde_json::to_string(base_css(transparent)).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        "(function(){{\
         if(typeof window.__theuthApplyTheme==='function'){{window.__theuthApplyTheme({ctx},{base});}}\
         if(typeof window.__theuthHostMessage==='function'){{window.__theuthHostMessage({msg});}}\
         }})();"
    )
}

/// JS snippet executed via `evaluate_script` to deliver a host -> page message (`web_post`).
pub fn host_message_script(message: &Value) -> String {
    let payload = json_for_js(message);
    format!(
        "(function(){{\
         if(typeof window.__theuthHostMessage==='function'){{window.__theuthHostMessage({payload});}}\
         else{{window.dispatchEvent(new MessageEvent('message',{{data:{payload},origin:window.location.origin||'null',source:window}}));}}\
         }})();"
    )
}

/// Build the `wry::WebViewBuilder::with_initialization_script` JS payload for a web view.
///
/// Runs at document start (`AtDocumentStart`) before any page script executes.
pub fn init_script(
    sandbox: WebSandbox,
    themed: bool,
    transparent: bool,
    dark: bool,
    is_snapshot: bool,
) -> String {
    match sandbox {
        WebSandbox::Browser if !is_snapshot => browser_init_script(themed, transparent, dark),
        _ => sandboxed_init_script(sandbox, themed, transparent, dark, is_snapshot),
    }
}

/// Init script for `WebSandbox::Browser`: preserves normal web browsing, adds `LINKS_SCRIPT`-style
/// `target="_blank"` / ctrl+click / shift+click capture (matching `crates/desktop/src/webview.rs`),
/// and optionally injects theme variables if `themed == true`.
fn browser_init_script(themed: bool, transparent: bool, dark: bool) -> String {
    let mut js = String::with_capacity(2048);
    js.push_str("(function(){");
    // Host -> page message helper (in case caller uses web_post on a Browser view).
    js.push_str(
        "window.__theuthHostMessage=function(payload){\
         try{window.dispatchEvent(new MessageEvent('message',{data:payload,origin:window.location.origin||'null',source:window}));}catch(e){}\
         };",
    );
    // Capture target="_blank" / ctrl+click / shift+click http(s) links -> window.open so wry's
    // new_window_req_handler can route them cleanly.
    js.push_str(
        "window.addEventListener('click',function(e){\
         if(e.defaultPrevented||e.button!==0||e.metaKey||e.altKey)return;\
         var path=typeof e.composedPath==='function'?e.composedPath():[];\
         var a=null;\
         for(var i=0;i<path.length;i++){var n=path[i];if(n&&n.nodeName&&String(n.nodeName).toUpperCase()==='A'){a=n;break;}}\
         if(!a&&e.target&&e.target.closest)a=e.target.closest('a[href]');\
         if(!a||!a.href||(a.target!=='_blank'&&!e.ctrlKey&&!e.shiftKey))return;\
         var p;try{p=new URL(a.href).protocol;}catch(_){return;}\
         if(p!=='http:'&&p!=='https:')return;\
         e.stopImmediatePropagation();e.preventDefault();window.open(a.href);\
         },true);",
    );
    if themed {
        let initial_ctx = json_for_js(&host_context_params(dark));
        let base =
            serde_json::to_string(base_css(transparent)).unwrap_or_else(|_| "\"\"".to_owned());
        js.push_str(&theme_apply_js(&initial_ctx, &base));
    }
    js.push_str("})();");
    js
}

/// Shared JS snippet defining `window.__theuthApplyTheme(ctx, baseOverride)` and applying the
/// initial theme as soon as `<head>` or `<html>` exists.
fn theme_apply_js(initial_ctx_js: &str, base_css_js: &str) -> String {
    format!(
        "var __NAME=/^--[a-z0-9-]+$/,__STRIP=/[;{{}}<>]/g,__BASE={base_css_js};\
         var __ensureStyle=function(){{\
           var el=document.getElementById('theuth-theme');\
           if(el)return el;\
           var parent=document.head||document.documentElement;\
           if(!parent)return null;\
           el=document.createElement('style');\
           el.id='theuth-theme';\
           if(parent.firstChild)parent.insertBefore(el,parent.firstChild);\
           else parent.appendChild(el);\
           return el;\
         }};\
         var __applyTheme=function(ctx,baseOverride){{\
           if(!ctx||typeof ctx!=='object')return;\
           if(typeof baseOverride==='string')__BASE=baseOverride;\
           var vars=ctx.styles&&ctx.styles.variables,k,v,css='';\
           if(vars&&typeof vars==='object'){{\
             for(k in vars){{\
               v=vars[k];\
               if(!__NAME.test(k)||(typeof v!=='string'&&typeof v!=='number'))continue;\
               v=String(v).replace(__STRIP,'').trim();\
               if(v)css+=k+':'+v+';';\
             }}\
           }}\
           var el=__ensureStyle();\
           if(!el)return;\
           el.textContent=':root{{color-scheme:'+(ctx.theme==='light'?'light':'dark')+';'+css+'}}'+__BASE;\
         }};\
         window.__theuthApplyTheme=__applyTheme;\
         var __initCtx={initial_ctx_js};\
         if(document.head||document.documentElement){{__applyTheme(__initCtx);}}\
         else{{document.addEventListener('DOMContentLoaded',function(){{__applyTheme(__initCtx);}},{{once:true}});}}"
    )
}

/// Init script for `WebSandbox::Artifact`, `WebSandbox::McpApp`, and offscreen `web_snapshot`.
fn sandboxed_init_script(
    sandbox: WebSandbox,
    themed: bool,
    transparent: bool,
    dark: bool,
    is_snapshot: bool,
) -> String {
    let initial_ctx = json_for_js(&host_context_params(dark));
    let base = serde_json::to_string(base_css(transparent)).unwrap_or_else(|_| "\"\"".to_owned());
    let is_mcp = matches!(sandbox, WebSandbox::McpApp);
    let intercept_links = matches!(sandbox, WebSandbox::Artifact | WebSandbox::McpApp) && !is_snapshot;

    let mut js = String::with_capacity(6144);
    js.push_str("(function(){");

    // 1. Safe IPC sender to Rust host via wry's `window.ipc.postMessage`.
    js.push_str(
        "var __sendIpc=function(obj){\
           try{\
             if(window.ipc&&typeof window.ipc.postMessage==='function'){\
               window.ipc.postMessage(JSON.stringify(obj));\
             }\
           }catch(_){}\
         };",
    );

    // 2. Theme stylesheet management (if themed).
    if themed {
        js.push_str(&theme_apply_js(&initial_ctx, &base));
    }

    // 3. Host -> page message delivery: dispatches a synthetic MessageEvent with `source: window`
    //    so `ev.source === window.parent` is true (matching React's iframe bridge & deck/MCP apps).
    js.push_str(
        "window.__theuthHostMessage=function(payload){\
           try{\
             if(payload&&typeof payload==='object'&&payload.jsonrpc==='2.0'&&payload.method==='ui/notifications/host-context-changed'){\
               if(typeof window.__theuthApplyTheme==='function')window.__theuthApplyTheme(payload.params);\
             }\
             window.dispatchEvent(new MessageEvent('message',{data:payload,origin:window.location.origin||'null',source:window}));\
           }catch(_){}\
         };",
    );

    // 4. Page -> host postMessage bridge: in a top-level child WKWebView, `window.parent === window`.
    //    Wrap `window.postMessage` so `window.parent.postMessage(msg, '*')` forwards to Rust via IPC
    //    without echoing back to the page's own `message` listeners, while preserving internal
    //    string polyfills like `setImmediate$...`.
    if !is_snapshot {
        let forward_all_objects = if is_mcp { "true" } else { "false" };
        js.push_str(&format!(
            "var __nativePostMessage=typeof window.postMessage==='function'?window.postMessage.bind(window):null;\
             var __bridgedPostMessage=function(msg,targetOrigin,transfer){{\
               if(typeof msg==='string'&&(msg.indexOf('setImmediate')===0||msg.indexOf('react-devtools')===0||msg.indexOf('webpackHotUpdate')===0)){{\
                 if(__nativePostMessage)return __nativePostMessage(msg,targetOrigin||'*',transfer);\
                 return;\
               }}\
               var isRpc=msg&&typeof msg==='object'&&msg.jsonrpc==='2.0';\
               if(isRpc||{forward_all_objects}||(msg&&typeof msg==='object')){{\
                 __sendIpc({{__theuth:'ipc',kind:'message',data:msg}});\
                 return;\
               }}\
               if(__nativePostMessage)return __nativePostMessage(msg,targetOrigin||'*',transfer);\
             }};\
             try{{Object.defineProperty(window,'postMessage',{{value:__bridgedPostMessage,writable:true,configurable:true}});}}\
             catch(_){{try{{window.postMessage=__bridgedPostMessage;}}catch(__){{}}}}",
        ));
    }

    // 5. ResizeObserver content-height reporting (exact formula from `page-bootstrap.ts`).
    js.push_str(
        "var __lastHeight=0;\
         var __measureHeight=function(){\
           var root=document.documentElement;\
           if(!root)return 0;\
           var body=document.body;\
           var sh=root.scrollHeight;\
           if(body&&body.scrollHeight>sh)sh=body.scrollHeight;\
           var ch=root.clientHeight;\
           var rectH=root.getBoundingClientRect?root.getBoundingClientRect().height:0;\
           var h=sh>ch?sh:rectH;\
           h=Math.ceil(h);\
           if(h>0&&h!==__lastHeight){\
             __lastHeight=h;\
             __sendIpc({__theuth:'ipc',kind:'height',height:h});\
           }\
           return h;\
         };\
         var __startObserve=function(){\
           if(typeof window.ResizeObserver==='function'){\
             try{\
               var ro=new window.ResizeObserver(function(){__measureHeight();});\
               if(document.documentElement)ro.observe(document.documentElement);\
               if(document.body)ro.observe(document.body);\
             }catch(_){}\
           }\
           __measureHeight();\
           if(document.fonts&&document.fonts.ready&&typeof document.fonts.ready.then==='function'){\
             document.fonts.ready.then(function(){__measureHeight();},function(){});\
           }\
         };\
         if(document.readyState==='loading'){document.addEventListener('DOMContentLoaded',__startObserve);}\
         else{__startObserve();}\
         window.addEventListener('load',function(){__measureHeight();});",
    );

    // 6. Link click interception (matches `page-bootstrap.ts`: trusted primary click on a[href],
    //    ignore `#anchor`, validate `http(s):`).
    if intercept_links {
        js.push_str(
            "document.addEventListener('click',function(ev){\
               if(!ev.isTrusted||ev.defaultPrevented||ev.button)return;\
               var a=ev.target&&ev.target.closest?ev.target.closest('a[href]'):null;\
               if(!a)return;\
               var href=a.getAttribute('href')||'';\
               if(!href||href.charAt(0)==='#')return;\
               ev.preventDefault();\
               var url;\
               try{url=new window.URL(href,document.baseURI).href;}catch(_){return;}\
               if(!/^https?:/i.test(url))return;\
               __sendIpc({__theuth:'ipc',kind:'link',url:url});\
             },true);",
        );
    }

    // 7. Console & uncaught error forwarding (matches `page-bootstrap.ts`: 20 x 500 + omitted summary).
    if !is_snapshot {
        js.push_str(&format!(
            "var __cSent=0,__cOmitted=0,__cTimer=0,__CMAX={CONSOLE_MAX},__CCHARS={CONSOLE_CHARS};\
             var __fmtArgs=function(args){{\
               var out=[],i,a;\
               for(i=0;i<args.length;i++){{\
                 a=args[i];\
                 if(a&&typeof a==='object'&&!(a instanceof Error)){{try{{a=JSON.stringify(a);}}catch(_){{a=String(a);}}}}\
                 else if(a instanceof Error){{a=a.stack||String(a);}}\
                 out.push(String(a));\
               }}\
               var s=out.join(' ');\
               return s.length>__CCHARS?s.slice(0,__CCHARS):s;\
             }};\
             var __emitConsole=function(level,args){{\
               if(__cSent>=__CMAX){{\
                 __cOmitted+=1;\
                 window.clearTimeout(__cTimer);\
                 __cTimer=window.setTimeout(function(){{\
                   __sendIpc({{__theuth:'ipc',kind:'console',level:'warning',text:'\\u2026 '+__cOmitted+' more console messages omitted'}});\
                 }},250);\
                 return;\
               }}\
               __cSent+=1;\
               __sendIpc({{__theuth:'ipc',kind:'console',level:level,text:__fmtArgs(args)}});\
             }};\
             var __wrapConsole=function(name,level){{\
               var orig=console[name];\
               console[name]=function(){{\
                 __emitConsole(level,arguments);\
                 if(typeof orig==='function'){{try{{orig.apply(console,arguments);}}catch(_){{}}}}\
               }};\
             }};\
             __wrapConsole('log','log');\
             __wrapConsole('info','info');\
             __wrapConsole('warn','warning');\
             __wrapConsole('error','error');\
             window.addEventListener('error',function(ev){{\
               __emitConsole('error',[ev.error&&ev.error.stack?ev.error.stack:ev.message||'Uncaught error']);\
             }});\
             window.addEventListener('unhandledrejection',function(ev){{\
               var r=ev.reason;\
               __emitConsole('error',['Unhandled rejection: '+(r&&r.stack?r.stack:String(r))]);\
             }});",
        ));
    }

    // 8. Snapshot readiness probe: wait for `load`, `document.fonts.ready`, and 2 animation frames
    //    so layout, web fonts, SVG, and canvas settle before reporting final content height.
    if is_snapshot {
        js.push_str(
            "var __snapSent=false;\
             var __signalSnap=function(){\
               if(__snapSent)return;\
               __snapSent=true;\
               var finish=function(){\
                 var h=__measureHeight();\
                 if(!(h>0)){\
                   var r=document.documentElement;\
                   h=Math.ceil(Math.max(r?r.scrollHeight:0,document.body?document.body.scrollHeight:0,1));\
                 }\
                 __sendIpc({__theuth:'ipc',kind:'snapshot_ready',height:h});\
               };\
               var afterFonts=function(){\
                 if(typeof window.requestAnimationFrame==='function'){\
                   window.requestAnimationFrame(function(){window.requestAnimationFrame(finish);});\
                 }else{window.setTimeout(finish,32);}\
               };\
               if(document.fonts&&document.fonts.ready&&typeof document.fonts.ready.then==='function'){\
                 var timer=window.setTimeout(afterFonts,1500);\
                 document.fonts.ready.then(function(){window.clearTimeout(timer);afterFonts();},function(){window.clearTimeout(timer);afterFonts();});\
               }else{afterFonts();}\
             };\
             if(document.readyState==='complete'){__signalSnap();}\
             else{window.addEventListener('load',__signalSnap,{once:true});}",
        );
    }

    js.push_str("})();");
    js
}

/// Splice `<meta charset>`, `<meta viewport>`, optional `<base href>`, and `<style id="theuth-theme">`
/// at the start of `<head>` (or synthesized `<head>`) of an HTML document so first paint is already
/// themed with zero flash.
///
/// Mirrors `page-bootstrap.ts` `injectBootstrap`: comments and raw-text elements (`script`, `style`,
/// `textarea`, `title`, `xmp`, `iframe`, `noembed`, `noframes`, `noscript`, `plaintext`, `template`)
/// are blanked in a scan copy so `<head>` / `<html>` / `<!doctype>` tags inside them are ignored.
pub fn inject_html_head(
    html: &str,
    base_url: Option<&str>,
    dark: bool,
    transparent: bool,
    themed: bool,
) -> String {
    let scan = blank_inert_regions(html);
    let scan_lower = scan.to_ascii_lowercase();
    let mut head_end = scan_lower.len().min(4096);
    while head_end > 0 && !scan_lower.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let head_window = &scan_lower[..head_end];

    let mut markup = String::with_capacity(2048);
    if !has_meta_charset(head_window) {
        markup.push_str("<meta charset=\"utf-8\">");
    }
    if !has_meta_viewport(&scan_lower) {
        markup.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    }
    if let Some(base) = base_url
        && !base.trim().is_empty()
        && !has_base_tag(&scan_lower)
    {
        markup.push_str("<base href=\"");
        markup.push_str(&escape_attr(base.trim()));
        markup.push_str("\">");
    }
    if themed {
        markup.push_str("<style id=\"theuth-theme\">");
        markup.push_str(&theme_stylesheet(dark, transparent));
        markup.push_str("</style>");
    }

    if markup.is_empty() {
        return html.to_owned();
    }

    if let Some(end) = find_open_tag_end(&scan_lower, "head") {
        let mut out = String::with_capacity(html.len() + markup.len());
        out.push_str(&html[..end]);
        out.push_str(&markup);
        out.push_str(&html[end..]);
        return out;
    }

    if let Some(end) = find_open_tag_end(&scan_lower, "html")
        .or_else(|| find_open_tag_end(&scan_lower, "!doctype"))
    {
        let mut out = String::with_capacity(html.len() + markup.len() + 13);
        out.push_str(&html[..end]);
        out.push_str("<head>");
        out.push_str(&markup);
        out.push_str("</head>");
        out.push_str(&html[end..]);
        return out;
    }

    let mut out = String::with_capacity(html.len() + markup.len() + 28);
    out.push_str("<!doctype html><head>");
    out.push_str(&markup);
    out.push_str("</head>");
    out.push_str(html);
    out
}

/// Blank HTML comments and raw-text/template element contents to ASCII spaces of the exact same
/// byte length so byte offsets into the original HTML remain valid.
fn blank_inert_regions(html: &str) -> String {
    const RAW_TAGS: &[&str] = &[
        "script",
        "style",
        "textarea",
        "title",
        "xmp",
        "iframe",
        "noembed",
        "noframes",
        "noscript",
        "plaintext",
        "template",
    ];

    let bytes = html.as_bytes();
    let mut out = bytes.to_vec();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // HTML comment: <!-- ... -->
        if i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
            let start = i;
            i += 4;
            while i + 3 <= len && &bytes[i..i + 3] != b"-->" {
                i += 1;
            }
            let end = if i + 3 <= len { i + 3 } else { len };
            out[start..end].fill(b' ');
            i = end;
            continue;
        }
        // Check for raw-text opening tag.
        let mut matched_tag: Option<&str> = None;
        for &tag in RAW_TAGS {
            let tlen = tag.len();
            if i + 1 + tlen <= len
                && bytes[i + 1..i + 1 + tlen].eq_ignore_ascii_case(tag.as_bytes())
            {
                let next = bytes.get(i + 1 + tlen).copied();
                if next.is_none_or(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
                    matched_tag = Some(tag);
                    break;
                }
            }
        }
        if let Some(tag) = matched_tag {
            let start = i;
            // Advance past the opening tag's `>`.
            i += 1 + tag.len();
            while i < len && bytes[i] != b'>' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            // Scan for closing `</tag ...>`.
            let tlen = tag.len();
            let mut end = len;
            while i < len {
                if bytes[i] == b'<'
                    && i + 2 + tlen <= len
                    && bytes[i + 1] == b'/'
                    && bytes[i + 2..i + 2 + tlen].eq_ignore_ascii_case(tag.as_bytes())
                {
                    let mut j = i + 2 + tlen;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && bytes[j] == b'>' {
                        end = j + 1;
                        break;
                    }
                }
                i += 1;
            }
            out[start..end].fill(b' ');
            i = end;
            continue;
        }
        i += 1;
    }

    // SAFETY-free: we only overwrote ASCII/byte slices inside valid UTF-8 boundaries; any replaced
    // span starts at `<` (ASCII) and ends at `>` (ASCII) or EOF, so the remaining bytes are valid UTF-8.
    String::from_utf8(out).unwrap_or_else(|_| html.to_owned())
}

fn find_open_tag_end(lower: &str, tag: &str) -> Option<usize> {
    let bytes = lower.as_bytes();
    let needle = format!("<{tag}");
    let nbytes = needle.as_bytes();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&needle) {
        let idx = pos + rel;
        let after = idx + nbytes.len();
        let boundary = bytes
            .get(after)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
        if boundary {
            if let Some(gt_rel) = lower[after..].find('>') {
                return Some(after + gt_rel + 1);
            }
            return None;
        }
        pos = after;
    }
    None
}

fn has_meta_charset(lower: &str) -> bool {
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<meta") {
        let idx = pos + rel + 5;
        if let Some(gt) = lower[idx..].find('>') {
            let tag = &lower[idx..idx + gt];
            if tag.contains("charset") {
                return true;
            }
            pos = idx + gt + 1;
        } else {
            break;
        }
    }
    false
}

fn has_meta_viewport(lower: &str) -> bool {
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<meta") {
        let idx = pos + rel + 5;
        if let Some(gt) = lower[idx..].find('>') {
            let tag = &lower[idx..idx + gt];
            if tag.contains("name=\"viewport\"")
                || tag.contains("name='viewport'")
                || tag.contains("name=viewport")
            {
                return true;
            }
            pos = idx + gt + 1;
        } else {
            break;
        }
    }
    false
}

fn has_base_tag(lower: &str) -> bool {
    find_open_tag_end(lower, "base").is_some()
}
