// theuth: Microsoft 365 token capture (crates/desktop/src/m365/mod.rs). Injected at document start into the
// main frame of the `m365` (Outlook) and `m365-teams` (Teams) windows only. Never throws into the page: every hook falls through to the original.
//
// On every page: `window.close()` does nothing (Microsoft sign-in closes its window when MFA starts).
// On a page of the window's own site (`__PAGES__`) only:
// - `fetch` and `XMLHttpRequest` report the bearer token of a request addressed to a host of a resource the
//   site serves (`__TARGETS__`: Outlook, Graph, presence; or Substrate for Teams), once per distinct token, with the request's origin (never its path or query); and, once
//   per origin, a request there without an Authorization header (a probe, token ""). Rust checks both ends
//   again (`origins::Cloud::classify` against the webview's own URL); Tauri lets only these windows' own page
//   origins call `plugin:m365|capture`.
// - where `__BLOCK_SW__` (macOS, Linux: no request interception there), service workers are refused and any
//   registration removed, so the page's API calls come from the document, where they are seen. Windows keeps them:
//   WebView2 reports their requests to Rust directly.
;(function () {
  try {
    try { window.close = function () {} } catch (_) {}
    var PAGES = __PAGES__, TARGETS = __TARGETS__, BLOCK_SW = __BLOCK_SW__
    var on = function (host, hosts) {
      host = String(host).toLowerCase()
      for (var i = 0; i < hosts.length; i++) {
        var h = hosts[i]
        if (host === h || (host.length > h.length && host.slice(-h.length - 1) === '.' + h)) return true
      }
      return false
    }
    if (location.protocol !== 'https:' || !on(location.hostname, PAGES)) return
    if (BLOCK_SW && navigator.serviceWorker) {
      try {
        var C = Object.getPrototypeOf(navigator.serviceWorker)
        C.register = function () { return Promise.reject(new DOMException('Service workers are off in this window', 'SecurityError')) }
        navigator.serviceWorker.getRegistrations().then(function (rs) { rs.forEach(function (r) { r.unregister() }) }, function () {})
      } catch (_) {}
    }
    var sent = {}, probed = {}
    var send = function (origin, token, done) {
      var t = window.__TAURI_INTERNALS__
      if (!t || typeof t.invoke !== 'function') return false
      Promise.resolve(t.invoke('plugin:m365|capture', { origin: origin, token: token })).catch(done || function () {})
      return true
    }
    var report = function (url, auth) {
      try {
        var u = new URL(String(url), location.href)
        if (u.protocol !== 'https:') return
        var h = u.hostname
        var r = null
        for (var i = 0; i < TARGETS.length && !r; i++) if (on(h, TARGETS[i][1])) r = TARGETS[i][0]
        if (!r) return
        auth = auth ? String(auth) : ''
        if (!/^bearer\s+/i.test(auth)) {
          if (!probed[u.origin] && send(u.origin, '')) probed[u.origin] = true
          return
        }
        var token = auth.replace(/^bearer\s+/i, '').trim()
        if (!token || sent[r] === token) return
        if (send(u.origin, token, function () { if (sent[r] === token) delete sent[r] })) sent[r] = token
      } catch (_) {}
    }
    var authOf = function (h) {
      try {
        if (!h) return null
        if (typeof Headers !== 'undefined' && h instanceof Headers) return h.get('authorization')
        if (Array.isArray(h)) {
          for (var i = 0; i < h.length; i++) if (h[i] && String(h[i][0]).toLowerCase() === 'authorization') return h[i][1]
          return null
        }
        if (typeof h === 'object') for (var k in h) if (String(k).toLowerCase() === 'authorization') return h[k]
      } catch (_) {}
      return null
    }
    var nativeFetch = window.fetch
    if (typeof nativeFetch === 'function') {
      window.fetch = function (input, init) {
        try {
          var url = typeof input === 'string' ? input : input instanceof URL ? input.href : input && input.url
          var auth = authOf(init && init.headers)
          if (!auth && input && typeof input === 'object' && input.headers) auth = authOf(input.headers)
          if (url) report(url, auth)
        } catch (_) {}
        return nativeFetch.apply(this, arguments)
      }
    }
    var X = window.XMLHttpRequest && window.XMLHttpRequest.prototype
    if (X) {
      var key = typeof Symbol === 'function' ? Symbol('theuth-m365') : '__theuthM365'
      var open = X.open, setHeader = X.setRequestHeader, xsend = X.send
      X.open = function (method, url) {
        try { this[key] = { url: String(url), auth: null } } catch (_) {}
        return open.apply(this, arguments)
      }
      X.setRequestHeader = function (name, value) {
        try { if (this[key] && String(name).toLowerCase() === 'authorization') this[key].auth = value } catch (_) {}
        return setHeader.apply(this, arguments)
      }
      X.send = function () {
        try { var s = this[key]; if (s) report(s.url, s.auth) } catch (_) {}
        return xsend.apply(this, arguments)
      }
    }
  } catch (_) {}
})()
