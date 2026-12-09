export const TABS = ['overview', 'charter', 'runtime', 'profiles', 'memory', 'runs', 'tasks'] as const
export type Tab = (typeof TABS)[number]
