import type { Api, MethodMap } from '@/rpc/bindings/client'

interface OwnerSetApi {
  whatsapp_owner_set(p: { owner: string }): Promise<{ owner: string }>
  signal_owner_set(p: { owner: string }): Promise<{ owner: string }>
}

// regenerate bindings after the engine half lands; then this cast can go
export const ownerSetApi = (api: Api): OwnerSetApi => api as unknown as OwnerSetApi
export const WHATSAPP_OWNER_SET = 'whatsapp_owner_set' as keyof MethodMap
export const SIGNAL_OWNER_SET = 'signal_owner_set' as keyof MethodMap
