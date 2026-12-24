// Frozen contract (design 251 Part C FC3): lane L3-netcapd-helper owns this file.
import { Section } from '@/components/settings/shared'

export type NetcapHelperState =
  | 'not_installed'
  | 'requires_approval'
  | 'enabled'
  | 'running'
  | 'outdated'
  | 'unavailable'

export interface NetcapHelperStatus {
  state: NetcapHelperState
  os: string
  can_install: boolean
  detail: string
  attribution: string
}

export const DBIP_ATTRIBUTION = 'IP geolocation by DB-IP.com'

export function NetcapSection() {
  return (
    <Section title="Network capture">
      <div className="px-4 py-3 text-xs text-fg-tertiary">{DBIP_ATTRIBUTION}</div>
    </Section>
  )
}
