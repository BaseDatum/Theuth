// Dev visual check for 198-faithful CSS Liquid Glass: `bun run dev` then open `/src/dev/glass-fixture.html`.
// Toggle glass on/off, dark/light theme, collapsed sidebar rail, and simulated macOS desktop wallpaper vs opaque fallback.
// Composer fade checks: `?long=1&scroll=bottom&popups=off` puts the last message at the dock; `&drawer=on` adds the drawer's dash row
// (grabber pill + dashes) at the dock's top; `&live=1` wraps the transcript in the extra flex row LiveSession has beside its stream rail.
import '@/styles.css'
import { StrictMode, useLayoutEffect, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Inbox, PanelLeft, Search, Settings, Sparkles, SquarePen } from 'lucide-react'

const INITIAL_PARAMS = new URLSearchParams(window.location.search)
if (INITIAL_PARAMS.get('theme') === 'light') document.documentElement.classList.remove('dark')
else if (INITIAL_PARAMS.get('theme') === 'dark') document.documentElement.classList.add('dark')

const WALLPAPER =
  'radial-gradient(60% 70% at 18% 22%, #2b6f96 0%, transparent 60%), ' +
  'radial-gradient(55% 65% at 82% 28%, #a66238 0%, transparent 58%), ' +
  'radial-gradient(65% 65% at 52% 84%, #2d7a64 0%, transparent 62%), ' +
  'linear-gradient(135deg, #1b2430 0%, #2d231d 55%, #162624 100%)'

function GlassFixture() {
  const params = INITIAL_PARAMS
  const [dark, setDark] = useState(() => params.get('theme') !== 'light')
  const [glass, setGlass] = useState(() => params.get('glass') !== 'off')
  const [wallpaper, setWallpaper] = useState(() => params.get('backdrop') !== 'opaque')
  const [collapsed, setCollapsed] = useState(false)
  const [showSlash, setShowSlash] = useState(() => params.get('popups') !== 'off')
  const scrollerRef = useRef<HTMLDivElement>(null)
  const drawer = params.get('drawer') === 'on'
  const live = params.get('live') === '1'

  useLayoutEffect(() => {
    const root = document.documentElement
    root.classList.toggle('dark', dark)
    if (glass) root.setAttribute('data-glass', 'on')
    else root.removeAttribute('data-glass')
    if (glass && wallpaper) root.setAttribute('data-window-glass', 'on')
    else root.removeAttribute('data-window-glass')
  }, [dark, glass, wallpaper])

  useLayoutEffect(() => {
    if (params.get('scroll') === 'bottom' && scrollerRef.current) {
      scrollerRef.current.scrollTop = scrollerRef.current.scrollHeight
    }
  }, [params])

  // Simulate macOS native behind-window NSGlassEffectView tint (`window_glass.rs`: 65% dark / 62% light).
  const simulatedNativeTint = dark ? 'rgba(18, 16, 14, 0.65)' : 'rgba(232, 220, 200, 0.62)'

  return (
    <div
      className="relative h-dvh w-screen overflow-hidden"
      style={wallpaper && glass ? { backgroundImage: WALLPAPER } : undefined}
    >
      {wallpaper && glass && (
        <div
          aria-hidden="true"
          className="pointer-events-none fixed inset-0 z-0"
          style={{
            backgroundColor: simulatedNativeTint,
            WebkitBackdropFilter: 'blur(42px) saturate(1.4)',
            backdropFilter: 'blur(42px) saturate(1.4)',
          }}
        />
      )}
      <div
        data-shell-root=""
        className="relative z-10 flex h-full flex-col [--statusbar-h:22px]"
      >
        <div data-glass-header="" data-tauri-drag-region="" className="hidden" />
        <div
          data-slot="sidebar-wrapper"
          className="group/sidebar-wrapper flex min-h-0 flex-1 overflow-x-clip"
          style={{ '--sidebar-width': '256px', '--sidebar-width-icon': '3.5rem' } as React.CSSProperties}
        >
          {/* Flush full-height sidebar (expanded or collapsed icon rail) */}
          <div
            data-slot="sidebar"
            data-state={collapsed ? 'collapsed' : 'expanded'}
            data-side="left"
            className="group peer hidden text-sidebar-foreground md:block"
          >
            <div
              data-slot="sidebar-gap"
              className="relative bg-transparent"
              style={{ width: collapsed ? '3.5rem' : '256px' }}
            />
            <div
              data-slot="sidebar-container"
              className="fixed top-0 left-0 z-10 flex h-dvh max-h-[calc(100dvh-22px)] w-(--sidebar-width) border-r"
              style={collapsed ? { transform: 'translateX(calc(3.5rem - 256px))' } : undefined}
            >
              <div
                data-sidebar="sidebar"
                data-slot="sidebar-inner"
                className="relative flex h-full w-full flex-col bg-sidebar"
              >
                {collapsed ? (
                  <div
                    data-sidebar="rail-surface"
                    className="absolute inset-y-0 right-0 z-10 flex w-(--sidebar-width-icon) flex-col items-center bg-sidebar"
                  >
                    <div data-tauri-drag-region="" className="h-[52px] w-full shrink-0" />
                    <div className="flex min-h-0 w-full flex-1 flex-col items-center gap-1 pb-2">
                      <button
                        type="button"
                        onClick={() => setCollapsed(false)}
                        className="flex size-9 items-center justify-center rounded-lg hover:bg-sidebar-accent"
                        title="Expand sidebar"
                      >
                        <PanelLeft className="size-4" />
                      </button>
                      <button type="button" className="flex size-9 items-center justify-center rounded-lg hover:bg-sidebar-accent">
                        <Search className="size-4" />
                      </button>
                      <button type="button" className="flex size-9 items-center justify-center rounded-lg bg-sidebar-accent">
                        <Inbox className="size-4" />
                      </button>
                      <button type="button" className="flex size-9 items-center justify-center rounded-lg hover:bg-sidebar-accent">
                        <SquarePen className="size-4" />
                      </button>
                      <div className="mt-auto">
                        <button type="button" className="flex size-9 items-center justify-center rounded-lg hover:bg-sidebar-accent">
                          <Settings className="size-4" />
                        </button>
                      </div>
                    </div>
                  </div>
                ) : (
                  <>
                    <div
                      data-slot="sidebar-header"
                      data-sidebar="header"
                      data-tauri-drag-region=""
                      className="flex h-[52px] shrink-0 items-center justify-between pr-3 pl-20"
                    >
                      <span className="text-sm font-semibold tracking-tight">theuth</span>
                      <button
                        type="button"
                        onClick={() => setCollapsed(true)}
                        className="flex size-7 items-center justify-center rounded-lg text-fg-secondary hover:bg-sidebar-accent"
                        title="Collapse sidebar"
                      >
                        <PanelLeft className="size-4" />
                      </button>
                    </div>
                    <div className="flex flex-1 flex-col gap-1 overflow-y-auto px-2 pb-3 text-sm">
                      <div className="px-2.5 pt-1 pb-1 text-xs font-medium text-fg-tertiary">Agents</div>
                      <div className="grid grid-cols-4 gap-1 px-1 pb-2">
                        {['T', 'A', 'R', 'M'].map((letter, i) => (
                          <button
                            key={letter}
                            type="button"
                            data-slot="sidebar-menu-button"
                            data-active={i === 0 ? 'true' : undefined}
                            className="relative flex h-9 items-center justify-center rounded-[10px] bg-sidebar-accent/50 text-[13px] font-semibold shadow-[inset_0_0_0_1px_var(--sidebar-border)]"
                          >
                            {letter}
                          </button>
                        ))}
                      </div>
                      <div className="px-2.5 pt-1 pb-1 text-xs font-medium text-fg-tertiary">Active</div>
                      {['198 parity CSS glass', 'Window backdrop tint', 'Trellis transparent stage', 'Release notes v2.36'].map(
                        (title, idx) => (
                          <button
                            key={title}
                            type="button"
                            data-slot="sidebar-menu-button"
                            data-active={idx === 0 ? 'true' : undefined}
                            className={`flex h-9 w-full items-center gap-2 rounded-[10px] px-2.5 text-left ${idx === 0 ? 'bg-sidebar-accent font-medium' : 'hover:bg-sidebar-accent'}`}
                          >
                            <Sparkles className="size-3.5 shrink-0 text-fg-accent" />
                            <span className="truncate">{title}</span>
                          </button>
                        ),
                      )}
                    </div>
                    <div data-sidebar="select-bar" className="flex items-center gap-1 border-t border-border-subtle bg-sidebar px-3 py-2 text-xs">
                      <span className="flex-1 text-fg-secondary">2 selected</span>
                      <span className="text-fg-tertiary">Archive</span>
                    </div>
                  </>
                )}
              </div>
            </div>
          </div>

          {/* Simulated macOS Overlay titlebar traffic lights (vertically centred in the 32 px top strip when glass is on) */}
          <div
            aria-hidden="true"
            className={`pointer-events-none fixed z-30 flex items-center gap-2 ${glass ? 'top-[10px] left-[12px]' : 'top-[19px] left-[20px]'}`}
          >
            <span className="size-3 rounded-full bg-[#ff5f57] ring-1 ring-black/15" />
            <span className="size-3 rounded-full bg-[#febc2e] ring-1 ring-black/15" />
            <span className="size-3 rounded-full bg-[#28c840] ring-1 ring-black/15" />
          </div>

          {/* Near-opaque content column (90% single tint plane, normal flow) */}
          <main data-slot="sidebar-inset" className="relative flex min-h-0 flex-1 flex-col bg-background">
            <header
              data-header-tier="full"
              data-tauri-drag-region=""
              className={`relative flex h-[52px] shrink-0 items-center justify-between px-3 ${collapsed ? 'pl-6' : ''}`}
            >
              <div className="flex items-center gap-2 text-sm font-medium">
                <span>198 parity CSS glass</span>
                <span className="rounded-full bg-layer-2/60 px-2 py-0.5 text-xs text-fg-secondary">90% tint</span>
              </div>
              <div className="flex items-center gap-2 text-xs">
                <button
                  type="button"
                  onClick={() => setGlass((v) => !v)}
                  className="rounded-full border border-border-subtle px-2.5 py-1 hover:bg-accent"
                >
                  Glass: {glass ? 'On' : 'Off'}
                </button>
                <button
                  type="button"
                  onClick={() => setDark((v) => !v)}
                  className="rounded-full border border-border-subtle px-2.5 py-1 hover:bg-accent"
                >
                  Theme: {dark ? 'Dark' : 'Light'}
                </button>
                <button
                  type="button"
                  onClick={() => setWallpaper((v) => !v)}
                  className="rounded-full border border-border-subtle px-2.5 py-1 hover:bg-accent"
                >
                  Backdrop: {wallpaper ? 'Native window glass' : 'Opaque fallback'}
                </button>
                <button
                  type="button"
                  onClick={() => setShowSlash((v) => !v)}
                  className="rounded-full border border-border-subtle px-2.5 py-1 hover:bg-accent"
                >
                  Popups: {showSlash ? 'Shown' : 'Hidden'}
                </button>
              </div>
            </header>

            <div data-composer-above="" className={live ? 'flex min-h-0 min-w-0 flex-1' : 'contents'}>
            <div className="relative min-h-0 flex-1">
              <div ref={scrollerRef} className="h-full overflow-x-hidden overflow-y-auto px-6">
                <div className="mx-auto flex w-full max-w-[740px] flex-col gap-5 py-6">
                  <div className="flex justify-end">
                    <div className="max-w-[75%] rounded-[22px] bg-layer-3 px-4 py-2.5 text-sm">
                      Make it look just like 198 without native glass capsules — flush sidebar, same warm colour family separated by transparency, quiet header and composer.
                    </div>
                  </div>
                  <div className="space-y-2 text-sm leading-6 text-foreground">
                    <p>
                      Sidebar and content share the warm <code>--lg-base</code> family (<code>#12100e</code> dark, <code>#e8dcc8</code> light). The flush sidebar sits at 65% / 62% opacity over the blurred desktop while content stays calm and near-opaque at 90% with zero blur or effects on messages.
                    </p>
                  </div>

                  {/* Floating popover, tooltip & activity tray specimens */}
                  <div className="flex flex-wrap items-start gap-4 pt-2">
                    <div
                      data-slot="popover-content"
                      className="w-64 rounded-md border bg-popover p-3 text-sm text-popover-foreground shadow-md"
                    >
                      <div className="mb-1.5 font-medium">Floating Popover</div>
                      <p className="text-xs text-fg-secondary">
                        Calm translucent tint, thin 20 px blur, 1 px low-alpha border, no specular bevel.
                      </p>
                    </div>

                    <div
                      data-slot="tooltip-content"
                      className="rounded-md bg-foreground px-3 py-1.5 text-xs text-background"
                    >
                      Quiet tooltip · ⌘K
                    </div>

                    <div className="tray-float flex items-center gap-2 rounded-xl border px-3 py-2 text-xs">
                      <span className="size-2 rounded-full bg-success" />
                      <span>Activity tray (.tray-float)</span>
                    </div>
                  </div>

                  <div className="flex justify-end">
                    <div className="max-w-[75%] rounded-[22px] bg-layer-3 px-4 py-2.5 text-sm">
                      User bubbles stay untouched — identical to main.
                    </div>
                  </div>
                  {params.get('long') === '1' && (
                    <div className="space-y-3 text-sm leading-6 text-foreground">
                      {Array.from({ length: 6 }, (_, i) => (
                        <p key={i}>
                          Earlier line {i + 1}: the transcript keeps going above so the scroller overflows and the last message rests at the composer dock, the way a long chat does.
                        </p>
                      ))}
                      <p>
                        Messages scrolling past the bottom of the transcript dissolve smoothly into the composer dock backdrop instead of clipping along a hard horizontal line.
                      </p>
                      <p>
                        The gradient uses a multi-stop eased curve driven by theme tokens with zero backdrop-filter blur, zero JavaScript, and zero animation cost.
                      </p>
                      <p>
                        When scrolled all the way to the bottom, the last message rests clearly above the fade so every line remains crisp and fully readable.
                      </p>
                    </div>
                  )}
                </div>
              </div>
            </div>
            </div>

            {/* Quiet floating composer (16px radius, 1px hairline border) + slash popover */}
            <div data-composer-dock="" className="relative flex w-full shrink-0 flex-col">
              {drawer && (
                // BackgroundArea's dash row verbatim (classes included): 24px tall, the 5px pill centred in the grabber button.
                <div data-dash-row="" className="mx-auto grid min-h-6 w-full max-w-[768px] shrink-0 select-none grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-end px-4 text-xs text-fg-tertiary">
                  <div className="pointer-events-none -mr-3 flex min-w-0 items-end justify-end gap-1.5">
                    <div className="tray-dash-side tray-dash-left pointer-events-none relative z-10 flex min-w-0 items-end justify-end gap-[7px] py-1">
                      <span className="h-4 w-6 rounded-full bg-fg-tertiary/50" />
                      <span className="h-4 w-6 rounded-full bg-fg-tertiary/50" />
                    </div>
                  </div>
                  <button type="button" aria-label="Show background activity" className="group relative flex h-6 w-20 shrink-0 cursor-pointer touch-manipulation select-none items-center justify-center rounded-md outline-none after:absolute after:-inset-y-2.5 after:-inset-x-1">
                    <span className="tray-grabber-pill h-[5px] w-12 rounded-full bg-fg-tertiary/40 group-hover:bg-fg-secondary group-active:bg-fg-secondary" />
                  </button>
                  <div className="tray-dash-side tray-dash-right pointer-events-none relative z-10 -ml-3 flex min-w-0 items-end gap-3">
                    <div className="flex min-w-0 flex-wrap-reverse items-end justify-start gap-x-[7px] py-1">
                      <span className="h-4 w-6 rounded-full bg-fg-tertiary/50" />
                      <span className="h-4 w-6 rounded-full bg-fg-tertiary/50" />
                    </div>
                  </div>
                </div>
              )}
              {/* The real composer wrapper: `mx-auto w-full max-w-[768px] px-4 pb-2`, no top padding, so its top edge is the dock's. */}
              <div className="mx-auto w-full max-w-[740px] shrink-0 px-6 pb-5">
                <div
                  data-composer=""
                  className="relative rounded-2xl border border-border-subtle bg-elevated px-4 pt-3 pb-2.5 shadow-sm"
                >
                  {showSlash && (
                    <div className="absolute bottom-full left-0 mb-2 w-full rounded-xl border bg-popover p-1 text-sm shadow-md">
                      <div className="flex items-baseline gap-2 rounded-lg bg-accent px-3 py-2">
                        <span className="font-mono">/glass</span>
                        <span className="ml-auto text-fg-secondary">Toggle Liquid Glass chrome</span>
                      </div>
                      <div className="flex items-baseline gap-2 rounded-lg px-3 py-2">
                        <span className="font-mono">/theme</span>
                        <span className="ml-auto text-fg-secondary">Switch bone light / soot dark</span>
                      </div>
                    </div>
                  )}
                  <textarea
                    rows={2}
                    readOnly
                    value="Ask anything about this workspace…"
                    className="w-full resize-none bg-transparent text-sm text-foreground outline-none"
                  />
                  <div className="mt-1 flex items-center justify-between text-xs text-fg-tertiary">
                    <span>+ Attach · Tools · Model</span>
                    <span className="rounded-full bg-foreground px-3 py-1 text-background">Send</span>
                  </div>
                </div>
              </div>
            </div>
          </main>
        </div>

        <footer
          data-status-bar=""
          className="flex h-[22px] shrink-0 items-center justify-between border-t border-border-subtle bg-sidebar px-3 text-[11px] text-fg-tertiary"
        >
          <span>Studio Mac · Connected</span>
          <span>198-parity CSS Glass fixture</span>
        </footer>
      </div>
    </div>
  )
}

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <GlassFixture />
  </StrictMode>,
)
