import { useEffect, useState } from 'react'
import { Chip, Dot, Row, Section, errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'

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

export interface NetcapSectionProps {
  invokeOverride?: <T>(cmd: string) => Promise<T>
}

export const DBIP_ATTRIBUTION = 'IP geolocation by DB-IP.com'

const NON_TAURI_DETAIL = 'Packet capture helper is managed in the desktop app.'

const NON_TAURI_STATUS: NetcapHelperStatus = {
  state: 'unavailable',
  os: 'web',
  can_install: false,
  detail: NON_TAURI_DETAIL,
  attribution: DBIP_ATTRIBUTION,
}

function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

async function invokeTauri<T>(cmd: string): Promise<T> {
  const { invoke } = await import('@tauri-apps/api/core')
  return invoke<T>(cmd)
}

function chipProps(state: NetcapHelperState): { tone: 'ok' | 'warn' | 'plain'; on: boolean; label: string } {
  switch (state) {
    case 'running':
      return { tone: 'ok', on: true, label: 'Running' }
    case 'enabled':
      return { tone: 'ok', on: true, label: 'Enabled' }
    case 'requires_approval':
      return { tone: 'warn', on: false, label: 'Approval required' }
    case 'outdated':
      return { tone: 'warn', on: false, label: 'Update required' }
    case 'not_installed':
      return { tone: 'plain', on: false, label: 'Not installed' }
    case 'unavailable':
      return { tone: 'plain', on: false, label: 'Unavailable' }
  }
}

export function NetcapSection({ invokeOverride }: NetcapSectionProps = {}) {
  const canInvoke = Boolean(invokeOverride) || isTauriRuntime()
  const [status, setStatus] = useState<NetcapHelperStatus | null>(() => (canInvoke ? null : NON_TAURI_STATUS))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (!canInvoke) {
      setStatus(NON_TAURI_STATUS)
      return
    }
    let cancelled = false
    const call = invokeOverride ?? invokeTauri
    void call<NetcapHelperStatus>('netcap_helper_status')
      .then((res) => {
        if (!cancelled) {
          setStatus(res)
          setError(null)
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setStatus(NON_TAURI_STATUS)
          setError(errorText(err))
        }
      })
    return () => {
      cancelled = true
    }
  }, [canInvoke, invokeOverride])

  const callCommand = async (cmd: 'netcap_helper_install' | 'netcap_helper_uninstall' | 'netcap_open_login_items') => {
    if (!canInvoke) return
    const call = invokeOverride ?? invokeTauri
    setBusy(true)
    setError(null)
    try {
      if (cmd === 'netcap_open_login_items') {
        await call<void>(cmd)
      } else {
        const next = await call<NetcapHelperStatus>(cmd)
        setStatus(next)
      }
    } catch (err: unknown) {
      setError(errorText(err))
    } finally {
      setBusy(false)
    }
  }

  const current = status
  const state = current?.state ?? 'unavailable'
  const chip = current ? chipProps(current.state) : null
  const showInstall = current?.state === 'not_installed' && current.can_install
  const showApproval = current?.state === 'requires_approval'
  const showRemove = state === 'enabled' || state === 'running' || state === 'outdated'

  return (
    <Section title="Network capture">
      <Row label="Packet capture helper" description={current ? current.detail : 'Checking packet capture helper status…'}>
        {chip && (
          <Chip tone={chip.tone}>
            <Dot on={chip.on} />
            {chip.label}
          </Chip>
        )}
        {showInstall && (
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void callCommand('netcap_helper_install')}>
            Enable packet capture
          </Button>
        )}
        {showApproval && (
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void callCommand('netcap_open_login_items')}>
            Open Login Items
          </Button>
        )}
        {showRemove && (
          <Button variant="outline" size="sm" disabled={busy} onClick={() => void callCommand('netcap_helper_uninstall')}>
            Remove helper
          </Button>
        )}
      </Row>
      {error && (
        <p role="alert" className="pt-2 text-xs text-danger">
          {error}
        </p>
      )}
      <p className="pt-2 text-xs text-fg-tertiary">{current?.attribution || DBIP_ATTRIBUTION}</p>
    </Section>
  )
}
