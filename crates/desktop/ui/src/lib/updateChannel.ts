import type { Api, MethodMap } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'

export type UpdateChannel = 'stable' | 'dev'

export interface UpdateSettings {
  channel: UpdateChannel
  enabled: boolean
}

export const UPDATE_SETTINGS_METHODS: readonly (keyof MethodMap)[] = [
  'update_settings_get',
  'update_settings_set',
]

function resolveApi(api?: Api): Api {
  const resolved = api ?? useConnection.getState().api
  if (!resolved) throw new Error('Update settings unavailable before the connection opened')
  return resolved
}

/** Read the node's update settings (`update.channel` and `update.enabled`). */
export function getUpdateSettings(api?: Api): Promise<UpdateSettings> {
  return resolveApi(api).update_settings_get()
}

/** Persist `update.channel` to `config.yaml` and trigger an immediate update check on the daemon. */
export function setUpdateChannel(channel: UpdateChannel, api?: Api): Promise<UpdateSettings> {
  return resolveApi(api).update_settings_set(channel)
}
