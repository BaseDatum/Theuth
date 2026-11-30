import { KeyRound, Lock, ShieldCheck } from 'lucide-react'
import { SecretsSettingsTab } from '@/components/library/secrets/SettingsTab'
import type { SettingsCategory } from '@/components/settings/types'
import { vaultRequirements } from '@/components/vault/api'
import { VaultSettings } from '@/components/vault/VaultSettings'

// 225: the sealed vault (each machine's unlock methods and master password) and 221 §8 external secret stores.
export const security: SettingsCategory = {
  id: 'security',
  label: 'Security',
  icon: ShieldCheck,
  tabs: [
    { required: vaultRequirements, id: 'vault', scope: 'machine', copyable: false, copyNote: 'Each machine has its own vault key and unlock methods.', label: 'Vault', icon: Lock, Component: VaultSettings },
    // 221 §8: id `external-secrets` because `/settings/secrets` already redirects to the `/secrets` page (moved.ts).
    { required: {"methods":["get_external_settings","set_external_setting"],"topics":[]}, id: 'external-secrets', scope: 'machine', copyable: false, copyNote: "Secret stores are set up per machine.", label: 'Secrets', icon: KeyRound, Component: SecretsSettingsTab },
  ],
}
