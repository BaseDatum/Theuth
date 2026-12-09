import type { Requirements } from '@/rpc/discovery'

/** The chat header's loadout chip and its popover: the frozen loadout of one session (`session_loadout`). */
export const loadoutRequirements = { methods: ['session_loadout'] } as const satisfies Requirements

/** The "Restart with profiles…" action: the profile list to pick from and the restart itself. */
export const restartRequirements = { methods: ['profiles_list', 'session_restart_with_profiles'] } as const satisfies Requirements
