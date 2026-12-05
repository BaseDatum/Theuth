import { KeyRound, Layers, Lock, ShieldCheck } from 'lucide-react'
import { environmentsRequirements } from '@/components/environments/requirements'
import { EnvironmentsSettings } from '@/components/environments/EnvironmentsSettings'
import { SecretsSettingsTab } from '@/components/library/secrets/SettingsTab'
import type { SettingsCategory } from '@/components/settings/types'
import { vaultRequirements } from '@/components/vault/api'
import { VaultSettings } from '@/components/vault/VaultSettings'

// 225: the sealed vault (each machine's unlock methods and master password), 221 §8 external secret stores, and 232 environments.
export const security: SettingsCategory = {
  id: 'security',
  label: 'Security',
  icon: ShieldCheck,
  tabs: [
    { get required() { return vaultRequirements }, id: 'vault', scope: 'machine', copyable: false, copyNote: 'Each machine has its own vault key and unlock methods.', label: 'Vault', icon: Lock, Component: VaultSettings },
    // 221 §8: id `external-secrets` because `/settings/secrets` already redirects to the `/secrets` page (moved.ts).
    { required: {"methods":["get_external_settings","set_external_setting"],"topics":[]}, id: 'external-secrets', scope: 'machine', copyable: false, copyNote: "Secret stores are set up per machine.", label: 'Secrets', icon: KeyRound, Component: SecretsSettingsTab },
    // 232 §25: id `environment-settings` because `/settings/environments` redirects to `/vault/environments` (moved.ts).
    { get required() { return environmentsRequirements }, id: 'environment-settings', scope: 'machine', copyable: false, copyNote: 'Environments belong to one machine.', label: 'Environments', icon: Layers, Component: EnvironmentsSettings },
  ],
}
