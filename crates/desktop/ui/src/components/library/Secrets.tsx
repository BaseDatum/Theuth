import { SectionBand } from '@/components/nav/SectionBand'
import { VaultView } from '@/components/library/secrets/VaultView'

/**
 * `/vault` & `/secrets`: Keychain split view for local vault secrets, external managers
 * (Bitwarden, AWS Secrets Manager), and Bitwarden Sends.
 */
export function Secrets() {
  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="library" />
      <VaultView />
    </article>
  )
}
