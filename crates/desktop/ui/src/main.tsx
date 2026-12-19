import './lib/webcrypto-fallback'
import './openui-devtools-off'
/* OpenUI's typography (design 46): Inter with the full variable `wght` axis, bundled — no runtime font fetch; the
   app renderer is set in it through `font-variation-settings` (`components/apps/openui-theme.tsx`). */
import '@fontsource-variable/inter'
import '@/styles.css'
import { type ReactNode, StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { isGuest } from '@/link/guest'
import { notify } from '@/lib/notify'
import { installIosZoomGuard } from '@/lib/ios-zoom-guard'
import { installMacStrayKeyGuard } from '@/lib/mac-stray-key-text'
import { installBackspaceGuard } from '@/lib/backspace-guard'
import { initHardwareKeyboard } from '@/lib/mobile'
import { container, isDesktop, isIos, markContainer } from '@/lib/platform'
import { connection, isOverlay, isTauri } from '@/lib/tauri'
import { initAnimations } from '@/lib/animations'
import { initLiquidGlass } from '@/lib/liquid-glass'
import { initTheme } from '@/lib/theme'
import { installTrace } from '@/lib/trace'
import { markStartup } from '@/lib/startup-marks'
import { readBootSnapshot } from '@/lib/boot-snapshot'
import { trackViewport } from '@/lib/viewport'

initTheme()
installTrace()
initAnimations()
initLiquidGlass()
trackViewport()
markContainer()
initHardwareKeyboard()
installMacStrayKeyGuard()
// WebKit's default for Backspace on a non-editable target is history back (= a route back): cancel it app-wide.
installBackspaceGuard()
installIosZoomGuard()
// The webview has no popup handler, so `window.open` (Streamdown's link-safety modal, etc.) is a silent no-op: route it
// through the link router, so an http(s) address follows "Open links in theuth's browser" and the rest is the system's.
// 254 P4: loaded beside the App chunk, not in the entry: `open-link` reaches the generated RPC bindings (1.5 MB of
// source) through `link-settings` → `rpc/discovery`, and nothing calls `window.open` before the App has mounted.
if (container() !== 'web') {
  void import('@/lib/open-link').then(({ installWindowOpen }) => installWindowOpen(window, (err) => notify.error(String(err))))
}

const root = document.getElementById('root')
if (!root) throw new Error('#root missing')

/** 254 §7: `theuth:first-frame` once the first commit has painted (a frame after the effect, so the paint happened). */
function FirstFrame() {
  useEffect(() => {
    const id = requestAnimationFrame(() => markStartup('first-frame'))
    return () => cancelAnimationFrame(id)
  }, [])
  return null
}

const mount = (element: ReactNode) => {
  delete document.documentElement.dataset.popoutBoot
  createRoot(root).render(
    <StrictMode>
      {element}
      <FirstFrame />
    </StrictMode>,
  )
}

const handleBootError = (err: unknown) => {
  const boot = root.querySelector('.popout-boot')
  if (!boot || !document.documentElement.dataset.popoutBoot) {
    console.error('Failed to load application', err)
    return
  }
  const subject = document.documentElement.dataset.popoutSubject || 'window'
  boot.classList.add('popout-boot-failed')
  const titleEl = document.getElementById('popout-boot-title')
  if (titleEl) titleEl.textContent = `Could not open ${subject}`
  const detailEl = boot.querySelector('.popout-boot-step-detail')
  if (detailEl) detailEl.textContent = err instanceof Error ? err.message : String(err)
  const actionsEl = boot.querySelector('.popout-boot-actions')
  if (actionsEl) {
    const btn = document.createElement('button')
    btn.type = 'button'
    btn.className = 'popout-boot-btn'
    btn.textContent = 'Retry'
    btn.addEventListener('click', () => location.reload())
    actionsEl.replaceChildren(btn)
  }
}

// 59 §8.2: the relay serves this bundle at `/d` too; a share link boots the guest container instead of the app.
if (isGuest()) {
  void import('@/components/share/GuestApp').then(({ GuestApp }) => mount(<GuestApp />), handleBootError)
} else {
  // Overlap Tauri's `connection` IPC with loading/evaluating the App bundle on desktop and iOS.
  const initialConnection =
    isTauri() && !isOverlay() && (isDesktop() || isIos()) ? connection() : undefined
  // Prevent unhandled-rejection noise if the App import itself fails before consuming the promise.
  void initialConnection?.catch(() => undefined)
  // 254 P3: the desktop's boot snapshot (the last session) is read beside the App chunk's import, so the first frame
  // can show it without a read of its own; `null` elsewhere and when there is none.
  const snapshot = isTauri() && !isOverlay() && isDesktop() ? readBootSnapshot('local') : Promise.resolve(null)
  void Promise.all([import('@/App'), snapshot]).then(
    ([{ App }, snap]) => mount(<App initialConnection={initialConnection} snapshot={snap} />),
    handleBootError,
  )
}