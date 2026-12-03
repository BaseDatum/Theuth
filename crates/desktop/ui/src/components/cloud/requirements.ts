import type { Requirements } from '@/rpc/discovery'

export const nodeTerminalRequirements = {
  methods: ['engine_shell', 'shell_close', 'shell_input', 'shell_resize', 'subscribe_shell', 'unsubscribe_shell'],
  topics: [],
} as const satisfies Requirements
