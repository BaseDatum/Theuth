import { Building2, Cable } from 'lucide-react'
import { Microsoft365 } from '@/components/settings/Microsoft365'
import type { SettingsCategory } from '@/components/settings/types'

// 255 §8 / §11.1.6: services the agents' tools sign in to. Microsoft 365 shows on every client: its direct sign-in runs in
// the engine; only the browser sign-in's buttons are the desktop app's.
export const integrations: SettingsCategory = {
  id: 'integrations',
  label: 'Integrations',
  icon: Cable,
  tabs: [
    { required: {"methods":["m365_always_ask_sends_set","m365_backend_set","m365_direct_signin","m365_direct_signout","m365_status","m365_writes_set"],"topics":[]}, id: 'microsoft-365', scope: 'machine', copyable: false, copyNote: "Its sign-in is this machine's.", label: 'Microsoft 365', icon: Building2, Component: Microsoft365 },
  ],
}
