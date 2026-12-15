export const TABS = ['overview', 'charter', 'runtime', 'profiles', 'memory', 'runs', 'tasks'] as const
export type Tab = (typeof TABS)[number]

export const TAB_LABEL: Record<Tab, string> = {
  overview: 'Overview',
  charter: 'Charter',
  runtime: 'Runtime & Access',
  profiles: 'Tools',
  memory: 'Memory',
  runs: 'Runs',
  tasks: 'Tasks',
}

/** Route aliases so `/agents/$name/tools` opens the Tools (`profiles`) tab while preserving `/profiles` links. */
export const TAB_ALIASES: Readonly<Record<string, Tab>> = { tools: 'profiles' }

/** Resolve a route tab param (canonical id or alias such as `tools`) to a `Tab`, or `null` if unknown. */
export function resolveTab(raw: string): Tab | null {
  if ((TABS as readonly string[]).includes(raw)) return raw as Tab
  return TAB_ALIASES[raw] ?? null
}
