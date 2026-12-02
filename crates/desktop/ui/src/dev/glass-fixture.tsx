// Dev visual check for Liquid Glass chrome: `bun run dev` then open `/src/dev/glass-fixture.html`.
// Toggle glass on/off, dark/light theme, collapsed sidebar rail, and simulated colourful macOS desktop wallpaper.
import '@/styles.css'
import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Inbox, PanelLeft, Search, Settings, Sparkles, SquarePen } from 'lucide-react'

const WALLPAPER =
  'radial-gradient(60% 70% at 18% 22%, #2b6f96 0%, transparent 60%), ' +
  'radial-gradient(55% 65% at 82% 28%, #d17a45 0%, transparent 58%), ' +
  'radial-gradient(65% 65% at 52% 84%, #2d7a64 0%, transparent 62%), ' +
  'radial-gradient(50% 50% at 88% 82%, #7d4a7a 0%, transparent 55%), ' +
  'linear-gradient(135deg, #1b2430 0%, #2d231d 55%, #162624 100%)'

function GlassFixture() {
  const [dark, setDark] = useState(true)
  const [glass, setGlass] = useState(true)
  const [wallpaper, setWallpaper] = useState(true)
  const [collapsed, setCollapsed] = useState(false)
  const [showSlash, setShowSlash] = useState(true)

  useEffect(() => {
    const root = document.documentElement
    root.classList.toggle('dark', dark)
    if (glass) root.setAttribute('data-glass', 'on')
    else root.removeAttribute('data-glass')
    if (glass && wallpaper) root.setAttribute('data-window-glass', 'on')
    else root.removeAttribute('data-window-glass')
  }, [dark, glass, wallpaper])

  return (
    <div
      className="relative h-dvh w-screen overflow-hidden"
      style={wallpaper && glass ? { backgroundImage: WALLPAPER } : undefined}
    >
      <div
        data-shell-root=""
        className="flex h-full flex-col [--statusbar-h:22px]"
      >
        <div
          data-slot="sidebar-wrapper"
          className="group/sidebar-wrapper flex min-h-0 flex-1 overflow-x-clip"
          style={{ '--sidebar-width': '256px', '--sidebar-width-icon': '3.5rem' } as React.CSSProperties}
        >
          {/* Sidebar (expanded floating panel or collapsed glass rail) */}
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
              className="fixed top-0 left-0 z-10 flex h-[calc(100dvh-22px)] w-(--sidebar-width) border-r"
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
                    <div data-sidebar="rail-header" data-tauri-drag-region="" className="h-[52px] w-full shrink-0" />
                    <div data-sidebar="rail-body" className="flex min-h-0 w-full flex-1 flex-col items-center gap-2 pb-3">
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
                      data-glass-bar="window"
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
                    <div data-sidebar="body" className="flex min-h-0 flex-1 flex-col">
                      <div className="flex flex-1 flex-col gap-1 overflow-y-auto px-2 pb-3 text-sm">
                        <div className="px-2.5 pt-2 pb-1 text-xs font-medium text-fg-tertiary">Active</div>
                        {['Liquid Glass CSS spike', 'Design review · Tahoe chrome', 'Tauri NSGlassEffectView bridge', 'Release notes v2.36'].map(
                          (title, idx) => (
                            <div
                              key={title}
                              className={`flex h-9 items-center gap-2 rounded-[10px] px-2.5 ${idx === 0 ? 'bg-sidebar-accent font-medium' : 'hover:bg-sidebar-accent'}`}
                            >
                              <Sparkles className="size-3.5 shrink-0 text-fg-accent" />
                              <span className="truncate">{title}</span>
                            </div>
                          ),
                        )}
                      </div>
                      <div data-sidebar="select-bar" className="flex items-center gap-1 border-t border-border-subtle bg-sidebar px-3 py-2 text-xs">
                        <span className="flex-1 text-fg-secondary">2 selected</span>
                        <span className="text-fg-tertiary">Archive</span>
                      </div>
                    </div>
                  </>
                )}
              </div>
            </div>
          </div>

          {/* Simulated macOS Overlay titlebar traffic lights so corner clearance can be eyeballed */}
          <div
            aria-hidden="true"
            className="pointer-events-none fixed top-[19px] left-[20px] z-30 flex items-center gap-2"
          >
            <span className="size-3 rounded-full bg-[#ff5f57] ring-1 ring-black/15" />
            <span className="size-3 rounded-full bg-[#febc2e] ring-1 ring-black/15" />
            <span className="size-3 rounded-full bg-[#28c840] ring-1 ring-black/15" />
          </div>

          {/* Main column */}
          <main data-slot="sidebar-inset" className="relative flex min-h-0 flex-1 flex-col bg-background">
            <header
              data-header-tier="full"
              data-glass-bar="window"
              data-tauri-drag-region=""
              className={`relative flex h-[52px] shrink-0 items-center justify-between px-4 ${collapsed ? 'pl-6' : ''}`}
            >
              <div className="flex items-center gap-2 text-sm font-medium">
                <span>Liquid Glass CSS spike</span>
                <span className="rounded-full bg-layer-2/60 px-2 py-0.5 text-xs text-fg-secondary">macOS 26</span>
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
                  Backdrop: {wallpaper ? 'Desktop wallpaper' : 'Opaque mesh'}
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

            {/* Transcript scroller mirroring LiveSession/Transcript DOM so content scrolls visibly blurred under the 52px glass bar */}
            <div className="relative min-h-0 flex-1">
              <div className="h-full overflow-x-hidden overflow-y-auto px-6">
                <div className="mx-auto flex w-full max-w-[740px] flex-col gap-5 py-6">
                  <div className="flex justify-end">
                    <div className="max-w-[75%] rounded-[22px] bg-layer-3 px-4 py-2.5 text-sm">
                      Give the desktop shell Apple’s macOS 26 Liquid Glass material — warm bone and soot tints, specular top rim, a continuous full-width top glass bar, floating inset sidebar, and a capsule composer.
                    </div>
                  </div>
                  <div className="space-y-2 text-sm leading-6 text-foreground">
                    <p>
                      Scroll this transcript to verify messages pass directly underneath the continuous 52 px glass top bar and blur smoothly through <code>backdrop-filter: blur(24px) saturate(1.7)</code> without clipping the first bubble at rest.
                    </p>
                  </div>

                  {/* Popover & Tooltip specimen row */}
                  <div className="flex flex-wrap items-start gap-4 pt-2">
                    <div
                      data-slot="popover-content"
                      className="w-64 rounded-md border bg-popover p-3 text-sm text-popover-foreground shadow-md"
                    >
                      <div className="mb-1.5 font-medium">Glass Popover</div>
                      <p className="text-xs text-fg-secondary">
                        16 px continuous radius, specular top highlight, deep ambient shadow, and high-saturation blur.
                      </p>
                    </div>

                    <div
                      data-slot="tooltip-content"
                      className="rounded-md bg-foreground px-3 py-1.5 text-xs text-background"
                    >
                      Small dark glass tooltip · ⌘K
                    </div>

                    <div className="tray-float flex items-center gap-2 rounded-xl border px-3 py-2 text-xs">
                      <span className="size-2 rounded-full bg-success" />
                      <span>Activity tray card (.tray-float)</span>
                    </div>
                  </div>

                  {/* Extra colourful turns so scrolling visibly exercises top-bar glass refraction */}
                  <div className="flex justify-end">
                    <div className="max-w-[75%] rounded-[22px] bg-layer-3 px-4 py-2.5 text-sm">
                      Check both expanded sidebar and collapsed rail — the 52 px toolbar should join seamlessly over the traffic lights with zero double-blur.
                    </div>
                  </div>
                  <div className="space-y-3 text-sm leading-6 text-foreground">
                    <p>
                      The sidebar header and collapsed rail cap share the exact same <code>--lg-surface-bar</code> fill, 1 px specular top bevel, and bottom hairline as the content header, while the floating sidebar capsule sits below the bar in its own 8 px gutter.
                    </p>
                    <div className="rounded-xl border border-border-subtle bg-layer-2/70 p-4 font-mono text-xs">
                      <div>html[data-glass=&quot;on&quot;] header[data-header-tier] {'{'}</div>
                      <div className="pl-4">backdrop-filter: blur(var(--lg-blur-bar)) saturate(var(--lg-sat));</div>
                      <div className="pl-4">margin-bottom: calc(var(--lg-topbar-h) * -1);</div>
                      <div>{'}'}</div>
                    </div>
                    <p>
                      Toggle between Dark/Light and Desktop wallpaper/Opaque mesh in the top bar above to check legibility across every combination.
                    </p>
                  </div>
                  <div className="flex justify-end">
                    <div className="max-w-[75%] rounded-[22px] bg-layer-3 px-4 py-2.5 text-sm">
                      Looks crisp. Scroll back up to verify the first message clears the bar cleanly at rest.
                    </div>
                  </div>
                </div>
              </div>
            </div>

            {/* Floating composer capsule + slash popover */}
            <div className="mx-auto w-full max-w-[740px] shrink-0 px-6 pb-5 pt-2">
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
          </main>
        </div>

        <footer
          data-status-bar=""
          className="flex h-[22px] shrink-0 items-center justify-between border-t border-border-subtle bg-sidebar px-3 text-[11px] text-fg-tertiary"
        >
          <span>Studio Mac · Connected</span>
          <span>Liquid Glass fixture</span>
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
