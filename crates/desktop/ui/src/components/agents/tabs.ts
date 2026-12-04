export const TABS = ['overview', 'charter', 'runtime', 'memory', 'runs', 'tasks'] as const
export type Tab = (typeof TABS)[number]
