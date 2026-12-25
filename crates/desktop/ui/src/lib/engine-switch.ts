// The gate between `useEngines.active` and the engine whose Shell is on screen (48 §5). A switch unmounts the
// engine left at once, navigates to the destination engine's last chat (else `/`), and lets the new Shell mount
// only once the router holds that location: a `/c/<session>` of the engine left never renders under the new
// engine's provider, so none of its session RPCs reach an engine that answers "no such session".

type Location = { pathname: string; href: string }

/** `navigate` resolves once the router holds `href` (matches committed), even with no RouterProvider mounted. */
export class EngineSwitch {
  /** The engine whose Shell is mounted; `null` while a switch is in flight (before the first `activate` nothing gates). */
  shown: string | null = null
  #started = false
  #token = 0
  /** The chat each engine was showing when the user switched away, restored on the way back. */
  readonly lastChat = new Map<string, string>()
  /** One-shot target override for the next `activate(engine)` (e.g. from a push notification tap). */
  readonly #pendingTarget = new Map<string, string>()
  readonly #listeners = new Set<() => void>()

  constructor(private readonly navigate: (href: string, opts?: { replace?: boolean }) => Promise<void>) {}

  /** Whether the first `activate` call has run. */
  get started(): boolean {
    return this.#started
  }

  /** `useSyncExternalStore` seam. */
  subscribe = (fn: () => void): (() => void) => {
    this.#listeners.add(fn)
    return () => void this.#listeners.delete(fn)
  }

  /**
   * Queue a one-shot route override for `engine` so the next `activate(engine)` lands directly on
   * `href` instead of `initialHref` (persisted last route) or `lastChat.get(engine) ?? '/'`.
   */
  setNextTarget(engine: string, href: string): void {
    this.#pendingTarget.set(engine, href)
  }

  /**
   * Supersede an in-flight navigation for `engine` (e.g. cold-launch `initialHref`) and land on
   * `href` before revealing `engine`'s Shell.
   */
  navigateTarget(engine: string, href: string): Promise<void> {
    this.#pendingTarget.delete(engine)
    this.#started = true
    const replace = this.shown === null
    const token = ++this.#token
    const land = () => {
      if (token === this.#token) this.#show(engine)
    }
    return this.navigate(href, { replace }).then(land, land)
  }

  /** Resolve once `this.shown === engine` (or `false` on timeout). */
  waitForShown(engine: string, timeoutMs = 5_000): Promise<boolean> {
    if (this.shown === engine) return Promise.resolve(true)
    return new Promise((resolve) => {
      let done = false
      const finish = (ok: boolean) => {
        if (done) return
        done = true
        clearTimeout(timer)
        off()
        resolve(ok)
      }
      const off = this.subscribe(() => {
        if (this.shown === engine) finish(true)
      })
      const timer = setTimeout(() => finish(this.shown === engine), timeoutMs)
    })
  }

  /** The engine whose Shell may render now: `active`, or `null` while a switch is in flight. */
  visible(active: string): string | null {
    if (!this.#started) return active
    return this.shown === active ? active : null
  }

  /**
   * `active` changed (or hydration read it). The first call shows at once, deep link kept — or navigates to
   * a queued target override / `initialHref` (the persisted last route on cold launch) before revealing the Shell.
   * A later one records the chat left (`loc` names it only while that engine's tree is on screen), navigates to
   * a queued target override or the destination's last chat, and shows it when the navigation has landed — unless
   * a newer switch superseded it. Resolves when settled.
   */
  activate(active: string, loc: Location, initialHref?: string): Promise<void> {
    const override = this.#pendingTarget.get(active)
    if (override !== undefined) this.#pendingTarget.delete(active)

    if (!this.#started) {
      this.#started = true
      const target = override ?? initialHref
      if (target && target !== loc.href) {
        const token = ++this.#token
        const land = () => {
          if (token === this.#token) this.#show(active)
        }
        return this.navigate(target, { replace: true }).then(land, land)
      }
      this.#show(active)
      return Promise.resolve()
    }
    if (this.shown === active && override === undefined) return Promise.resolve()
    if (this.shown !== null && this.shown !== active) {
      if (loc.pathname.startsWith('/c/')) this.lastChat.set(this.shown, loc.href)
      else this.lastChat.delete(this.shown)
      this.#show(null)
    }
    const token = ++this.#token
    const land = () => {
      if (token === this.#token) this.#show(active)
    }
    return this.navigate(override ?? this.lastChat.get(active) ?? '/').then(land, land)
  }

  #show(engine: string | null): void {
    if (this.shown === engine) return
    this.shown = engine
    for (const fn of this.#listeners) fn()
  }
}
