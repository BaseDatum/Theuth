/** Settings tabs that became sidebar pages — Skills under Library, and Secrets / Environments under Vault; `/settings/<tab>` redirects here. */
export const MOVED_TABS = { skills: '/skills', secrets: '/secrets', environments: '/vault/environments' } as const

export type LibraryRoute = (typeof MOVED_TABS)[keyof typeof MOVED_TABS]

export function movedTab(tab: string): LibraryRoute | null {
  return Object.hasOwn(MOVED_TABS, tab) ? MOVED_TABS[tab as keyof typeof MOVED_TABS] : null
}
