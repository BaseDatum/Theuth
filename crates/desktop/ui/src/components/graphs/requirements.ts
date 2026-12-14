import type { Requirements } from '@/rpc/discovery'

export const requirements = {
  methods: ['graphs.list', 'graphs.get', 'graphs.approve', 'graphs.discard'],
  topics: ['graphs.changed@1'],
} as const satisfies Requirements
