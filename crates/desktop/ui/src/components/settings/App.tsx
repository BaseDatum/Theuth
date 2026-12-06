import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { getVersion } from '@tauri-apps/api/app'
import { listen } from '@tauri-apps/api/event'
import { disable, enable, isEnabled } from '@tauri-apps/plugin-autostart'
import { LoaderCircle, RefreshCw } from 'lucide-react'
import { useEffect, useState, useSyncExternalStore } from 'react'
import { notify } from '@/lib/notify'
import { Row, Section, errorText, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { Licences } from '@/components/settings/Licences'
import {
  formatArtifactStorageBreakdown,
  getArtifactStorageStats,
  supportsArtifactStorageStats,
} from '@/lib/artifactStorage'
import { fmtBytes } from '@/lib/files'
import { isDesktop } from '@/lib/platform'
import { queryKeys, useApi } from '@/lib/rpc'
import { checkUpdate, installUpdate, isTauri } from '@/lib/tauri'
import { useUpdate } from '@/lib/update'
import {
  UPDATE_SETTINGS_METHODS,
  type UpdateChannel,
  getUpdateSettings,
  setUpdateChannel,
} from '@/lib/updateChannel'
import { cn } from '@/lib/utils'
import { INITIAL, diagnostics } from '@/lib/link-status'
import { setTrace, subscribeTrace, traceOn, traceText } from '@/lib/trace'
import { LOCAL, useEngines } from '@/link/engines'
import { useConnection } from '@/store/connection'
import { useOnboardingHere } from '@/components/onboarding/OnboardingHost'
import { useOnboarding } from '@/lib/onboarding/state'

const AUTOSTART = ['autostart'] as const
const APP_VERSION = ['app-version'] as const
const UPDATE_SETTINGS = ['update-settings'] as const
const ARTIFACT_STORAGE = ['artifact-storage-stats'] as const
const UPDATE_CHANNEL_DESCRIPTION: Record<UpdateChannel, string> = {
  stable: 'Releases from GitHub CD.',
  dev: 'Local builds from latest-dev.json; newer stable releases still install.',
}

type CheckOutcome =
  | { kind: 'up-to-date'; version: string | null }
  | { kind: 'ready'; version: string }
  | { kind: 'error'; message: string }

function formatVersion(version: string): string {
  return `v${version.replace(/^v/i, '')}`
}

function formatDownloadStatus(version: string, done: number, total?: number | null): string {
  const base = `Downloading ${formatVersion(version)}…`
  if (total == null || total <= 0) return base
  const clamped = Math.min(Math.max(done, 0), total)
  const pct = Math.min(100, Math.round((clamped / total) * 100))
  const doneMb = Math.round(clamped / 1e6)
  const totalMb = Math.round(total / 1e6)
  return `${base} ${pct}% (${doneMb} / ${totalMb} MB)`
}

/** 188 A2: Settings › General › App — the desktop app, the node it talks to and the link to it. */
export function App() {
  const canQuery1 = useQuerySupport(["update_status"])
  const canQuery1_2 = useQuerySupport(["documents_status"])
  const canUpdateChannel = useQuerySupport(UPDATE_SETTINGS_METHODS)
  const api = useApi()
  const qc = useQueryClient()
  const info = useConnection((s) => s.info)
  const client = useConnection((s) => s.client)
  const canArtifactStorage = useConnection((s) => supportsArtifactStorageStats(s.discovery))
  const onboarding = useOnboardingHere()
  // Autostart and app updates belong to the desktop shell with its own daemon (31 §9).
  const desktop = useEngines((s) => s.active) === LOCAL && isDesktop()
  const autostart = useQuery({
    queryKey: AUTOSTART,
    queryFn: isEnabled,
    enabled: canQuery1 && (desktop),
  })
  // 39 §4.2: the bundle's version and the one that installs at quit.
  const pending = useUpdate((s) => s.pending)
  const checkState = useUpdate((s) => s.checkState)
  const [checkOutcome, setCheckOutcome] = useState<CheckOutcome | null>(null)
  const appVersion = useQuery({
    queryKey: APP_VERSION,
    queryFn: getVersion,
    enabled: canQuery1 && (desktop && isTauri()),
  })
  // 39 §4.3: the daemon's own updater; `theuth` on a terminal engine is not the bundled sidecar.
  const update = useQuery({
    queryKey: queryKeys.updateStatus,
    queryFn: () => api.update_status(),
    enabled: canQuery1 && (!!info),
  })
  const updateSettings = useQuery({
    queryKey: UPDATE_SETTINGS,
    queryFn: () => getUpdateSettings(api),
    enabled: canUpdateChannel && !!info,
    retry: false,
  })
  // 59 §3.2: a missing documents helper silently disables notes, knowledge editing and meeting notes — say so here.
  const documents = useQuery({ enabled: canQuery1_2, queryKey: ['documents-status'], queryFn: () => api.documents_status(), retry: false })
  const artifactStorage = useQuery({
    queryKey: ARTIFACT_STORAGE,
    queryFn: () => getArtifactStorageStats(api, client),
    enabled: canArtifactStorage && !!info,
    retry: false,
  })

  const setAutostart = useAction((on: boolean) => (on ? enable() : disable()), {
    onSuccess: (_, on) => qc.setQueryData(AUTOSTART, on),
  })
  const check = useAction(
    async (_prevPending: string | null) => {
      setCheckOutcome(null)
      try {
        return await checkUpdate()
      } finally {
        useUpdate.setState({ checkState: { phase: 'idle' } })
      }
    },
    {
      onSuccess: (version, prevPending) => {
        useUpdate.setState({ pending: version })
        if (!version) {
          const current = appVersion.data ?? null
          setCheckOutcome({ kind: 'up-to-date', version: current })
          notify.message(current ? `Up to date (${formatVersion(current)})` : 'Up to date')
        } else if (version === prevPending) {
          setCheckOutcome({ kind: 'up-to-date', version })
          notify.message(`Up to date (${formatVersion(version)})`)
        } else {
          setCheckOutcome({ kind: 'ready', version })
        }
      },
      onError: (e) => {
        const message = errorText(e)
        setCheckOutcome({ kind: 'error', message })
        notify.error(message)
      },
    },
  )
  const [pendingChannel, setPendingChannel] = useState<UpdateChannel | null>(null)
  const [channelError, setChannelError] = useState<string | null>(null)
  useEffect(() => {
    setPendingChannel(null)
    setChannelError(null)
  }, [api])
  const setChannel = useAction((channel: UpdateChannel) => setUpdateChannel(channel, api), {
    keys: [queryKeys.updateStatus],
    onSuccess: (result) => {
      setPendingChannel(null)
      setChannelError(null)
      qc.setQueryData(UPDATE_SETTINGS, result)
      if (desktop) check.mutate(useUpdate.getState().pending)
    },
    onError: (err) => {
      setPendingChannel(null)
      setChannelError(errorText(err))
    },
  })
  const install = useAction(installUpdate)
  const { reset: resetInstall } = install
  // Clear a prior check outcome when a new (possibly background) check begins.
  useEffect(() => {
    if (checkState.phase !== 'idle') setCheckOutcome(null)
  }, [checkState.phase])
  // `install_update` answers before the quit handshake runs; `isSuccess` holds until the process is gone.
  // Cancelling the pre-quit sheet emits `quit-cancel`, which resets the button back to "Install and restart".
  useEffect(() => {
    if (!desktop || !isTauri()) return
    let gone = false
    let off: (() => void) | undefined
    void listen('quit-cancel', () => resetInstall())
      .then((u) => {
        if (gone) u()
        else off = u
      })
      .catch(() => undefined)
    return () => {
      gone = true
      off?.()
    }
  }, [desktop, resetInstall])
  const restarting = install.isPending || install.isSuccess
  const checking = check.isPending || checkState.phase !== 'idle'
  const statusLine = checking ? (
    <div role="status" aria-live="polite" className="mt-1 flex items-center gap-1.5 text-xs text-fg-tertiary">
      <LoaderCircle className="size-3 shrink-0 animate-spin" />
      <span>
        {checkState.phase === 'downloading'
          ? formatDownloadStatus(checkState.version, checkState.done, checkState.total)
          : 'Checking for updates…'}
      </span>
    </div>
  ) : checkOutcome ? (
    <div
      role={checkOutcome.kind === 'error' ? 'alert' : 'status'}
      aria-live="polite"
      className={cn(
        'mt-1 text-xs',
        checkOutcome.kind === 'error'
          ? 'text-danger'
          : checkOutcome.kind === 'ready'
            ? 'text-fg-secondary'
            : 'text-fg-tertiary',
      )}
    >
      {checkOutcome.kind === 'error'
        ? checkOutcome.message
        : checkOutcome.kind === 'ready'
          ? `${formatVersion(checkOutcome.version)} ready to install`
          : checkOutcome.version
            ? `Up to date (${formatVersion(checkOutcome.version)})`
            : 'Up to date'}
    </div>
  ) : null

  return (
    <>
      {desktop && (
        <Section title="Desktop app">
          <Row label="Open at login" description={autostart.isError ? 'Unavailable outside the app.' : undefined}>
            <Switch checked={autostart.data ?? false} disabled={!autostart.isSuccess || setAutostart.isPending} onCheckedChange={(v) => setAutostart.mutate(v)} />
          </Row>
          <Row
            label="App"
            description={
              <>
                <div>{pending ? `theuth ${appVersion.data ?? ''} · ${pending} installs when you quit` : `theuth ${appVersion.data ?? ''}`}</div>
                {statusLine}
              </>
            }
          >
            {pending ? (
              <>
                <Button variant="outline" size="sm" disabled={checking || restarting} onClick={() => install.mutate(undefined)}>
                  {restarting && <LoaderCircle className="size-3.5 animate-spin" />}
                  {restarting ? 'Restarting…' : 'Install and restart'}
                </Button>
                <Button
                  variant="outline"
                  size="icon-sm"
                  aria-label="Check for a newer update"
                  title="Check for a newer update"
                  disabled={checking || restarting}
                  onClick={() => check.mutate(pending)}
                >
                  <RefreshCw className={cn('size-3.5', checking && 'animate-spin')} />
                </Button>
              </>
            ) : (
              <Button variant="outline" size="sm" disabled={checking || restarting} onClick={() => check.mutate(null)}>
                {checking && <LoaderCircle className="size-3.5 animate-spin" />}
                {checking ? 'Checking…' : 'Check for updates'}
              </Button>
            )}
          </Row>
          <Licences />
        </Section>
      )}
      {onboarding && (
        // 215: back to Welcome with the checklist, visits and tours reset; finishing or skipping sets the flag again.
        <Section title="Onboarding">
          <Row label="Welcome tour" description="Connect a model, pick a default and start a first chat again, then take the tour.">
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                useOnboarding.getState().reset()
                useOnboarding.getState().openWizard('welcome')
              }}
            >
              Restart the welcome tour
            </Button>
          </Row>
        </Section>
      )}
      {info && (
        // The removed Name row carried the node's version; it stays beside the title (188 A2).
        <Section title="Node" actions={<span className="text-[13px] text-fg-secondary">{`theuth ${info.version}`}</span>}>
          <Row label={`Data directory on ${info.name}`}>
            <code title={info.data_dir} className="max-w-96 truncate font-mono text-[13px] text-fg-tertiary">
              {info.data_dir}
            </code>
          </Row>
          {artifactStorage.data && (
            <Row
              label="Artifact storage"
              description={formatArtifactStorageBreakdown(artifactStorage.data)}
            >
              <span className="font-mono text-[13px] text-fg-tertiary">
                {fmtBytes(artifactStorage.data.total_bytes)}
              </span>
            </Row>
          )}
          {documents.data && (
            <Row
              label="Documents"
              description={
                documents.data.found
                  ? `Helper: theuth-documents ${documents.data.version}`
                  : `Helper missing at ${documents.data.path} — notes, knowledge editing and meeting notes are disabled. Reinstall the app (or run just install).`
              }
            >
              <span className={documents.data.found ? 'text-sm text-fg-tertiary' : 'text-sm text-danger'}>{documents.data.found ? 'ok' : 'missing'}</span>
            </Row>
          )}
          {updateSettings.data && (
            <Row
              label="Update channel"
              description={
                <>
                  {UPDATE_CHANNEL_DESCRIPTION[pendingChannel ?? updateSettings.data.channel]}
                  {channelError && (
                    <span role="alert" className="block text-destructive">
                      {channelError}
                    </span>
                  )}
                </>
              }
            >
              <ToggleGroup
                type="single"
                variant="outline"
                size="sm"
                aria-label="Update channel"
                value={pendingChannel ?? updateSettings.data.channel}
                disabled={setChannel.isPending}
                onValueChange={(value) => {
                  const current = pendingChannel ?? updateSettings.data?.channel
                  if ((value === 'stable' || value === 'dev') && value !== current) {
                    setPendingChannel(value)
                    setChannelError(null)
                    setChannel.mutate(value)
                  }
                }}
              >
                <ToggleGroupItem value="stable">Stable</ToggleGroupItem>
                <ToggleGroupItem value="dev">Dev</ToggleGroupItem>
              </ToggleGroup>
            </Row>
          )}
          {update.data && (
            <Row
              label="Update"
              description={`${update.data.version} ${update.data.applied ? 'ready · restarts with the daemon' : 'available · `t --update` on the node'}`}
            />
          )}
        </Section>
      )}
      <LinkDiagnostics />
      <InteractionTrace />
    </>
  )
}

/** Settings › General › App › Connection (LINK-MSG): the active link engine's socket as text, with "Copy diagnostics". */
function LinkDiagnostics() {
  const engine = useEngines((s) => s.engines.find((h) => h.id === s.active))
  const link = useEngines((s) => s.link[s.active]) ?? INITIAL
  if (!engine) return null
  const text = diagnostics(link, Date.now(), engine)
  return (
    <Section
      title="Connection"
      actions={
        <Button variant="outline" size="sm" onClick={() => navigator.clipboard.writeText(text).then(() => notify.message('Copied'), () => notify.error('Copy failed'))}>
          Copy diagnostics
        </Button>
      }
    >
      <pre className="font-mono text-[13px] whitespace-pre-wrap break-all text-fg-secondary">{text}</pre>
    </Section>
  )
}

/**
 * Settings › General › App › Interaction trace (`lib/trace.ts`, qa steps in its header): an opt-in recorder of pointer, key and
 * focus events and of tab, menu and Open in CLI calls: ids, roles and booleans only, never text. The switch is
 * localStorage `theuth.trace`; while it is on the records also reach the engine log (`ui-trace` lines) and Copy trace puts the last
 * 500 on the clipboard for a bug report.
 */
function InteractionTrace() {
  const on = useSyncExternalStore(subscribeTrace, traceOn)
  return (
    <Section
      title="Diagnostics"
      actions={
        <Button variant="outline" size="sm" disabled={!on} onClick={() => navigator.clipboard.writeText(traceText()).then(() => notify.message('Copied'), () => notify.error('Copy failed'))}>
          Copy trace
        </Button>
      }
    >
      <Row label="Interaction trace" description="Record clicks, key presses and focus moves (ids and roles only, no text) for a bug report. Also written to the engine log while on.">
        <Switch checked={on} onCheckedChange={(v) => setTrace(v)} aria-label="Interaction trace" />
      </Row>
    </Section>
  )
}
