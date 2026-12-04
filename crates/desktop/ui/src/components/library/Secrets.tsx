import { useNavigate } from '@tanstack/react-router'
import { SectionBand } from '@/components/nav/SectionBand'
import { VaultView, type VaultTab } from '@/components/library/secrets/VaultView'

/**
 * `/vault`, `/secrets`, & `/vault/environments`: Vault shell with top-level Secrets and Environments tabs.
 */
export function Secrets({ tab = 'secrets' }: { tab?: VaultTab }) {
  const navigate = useNavigate()
  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="library" />
      <VaultView
        tab={tab}
        onTabChange={(next) => {
          void navigate({ to: next === 'environments' ? '/vault/environments' : '/vault' })
        }}
      />
    </article>
  )
}
