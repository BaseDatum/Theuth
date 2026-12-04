import type { Requirements } from '@/rpc/discovery'

/** Kept out of `api.ts` so `lib/view-catalog` (imported by `lib/popout`) does not pull the environments
 * API and, through it, `lib/panes` — that cycle left `POPOUT` in its TDZ at app start. */
export const environmentsRequirements: Requirements = {
  methods: ['list_environments'],
  topics: [],
}
