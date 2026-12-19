// Typed wrappers for the Tauri commands and events of `crates/desktop/src/commands.rs`
// and `main.rs`. Outside Tauri (`bun run dev` in a browser) the connection comes
// from `VITE_THEUTH_URL` / `VITE_THEUTH_TOKEN` instead, so the UI can be worked on
// against a terminal `t --serve` without the shell.

import { invoke } from '@tauri-apps/api/core'
import { type UnlistenFn, emitTo, listen } from '@tauri-apps/api/event'
import { Window, getCurrentWindow } from '@tauri-apps/api/window'
import { isDesktop, isIos } from './platform'

/** `launch::Connection`: what the webview needs to open the WebSocket. */
export type Connection = {
  url: string
  token: string
  data_dir: string
  owned: boolean
}

export const isTauri = () => '__TAURI_INTERNALS__' in window

/** The island webview (53 decision 8, 03 §0.1): the same bundle routed by window label; `/island` in a plain browser (the fixture). */
export const isIsland = (): boolean =>
  isTauri() ? getCurrentWindow().label === 'island' : location.pathname === '/island'
/** 96 §4.5: an overlay webview (`overlay-<n>`, one per display) — the trail canvas; `/overlay` in a plain browser. */
export const isOverlay = (): boolean =>
  isTauri() ? getCurrentWindow().label.startsWith('overlay-') : location.pathname === '/overlay'

const devConnection = (): Connection => {
  const url = import.meta.env.VITE_THEUTH_URL
  const token = import.meta.env.VITE_THEUTH_TOKEN
  if (typeof url !== 'string' || typeof token !== 'string') {
    throw new Error(
      'Not running in the app; set VITE_THEUTH_URL and VITE_THEUTH_TOKEN to connect to a daemon',
    )
  }
  return { url, token, data_dir: '', owned: false }
}

/** Probe, else spawn the daemon on a pty and wait for its port; cached after the first success. */
export const connection = (): Promise<Connection> =>
  isTauri() ? invoke<Connection>('connection') : Promise.resolve(devConnection())

/** Emitted by the embedded iOS engine whenever its loopback RPC listener is verified or rebound after resume. */
export const onIosEngineReady = (cb: (conn: Connection) => void) =>
  isIos() ? on<Connection>('ios-engine-ready', cb) : Promise.resolve(() => {})

/** The pty transcript so far; `onLaunchLog` carries the increments. Desktop-only. */
export const launchLog = (): Promise<string> =>
  isDesktop() ? invoke<string>('launch_log') : Promise.resolve('')

/**
 * Stop the daemon we own (if any) and connect again. 222: a non-forced relaunch of an engine still making progress
 * rejects with `starting: <label>` and leaves it running; `force` stops it anyway. On iOS, re-reads `connection`.
 */
export const relaunch = (force = false): Promise<Connection> =>
  isDesktop()
    ? invoke<Connection>('relaunch', { force })
    : isIos()
      ? invoke<Connection>('connection')
      : Promise.resolve(devConnection())

/** 222: the engine's `<data_dir>/startup.json`; readers tolerate unknown states, phases and fields. */
export type StartupStatus = {
  v: number
  pid: number
  started_ms: number
  /** Bumped on a phase or step change only (progress). */
  seq: number
  /** Bumped every second while `running` (liveness). */
  hb_ms: number
  /** When the current phase began (epoch ms); absent from engines before the 222 amendment. */
  phase_ms?: number | null
  state: 'running' | 'ready' | 'failed' | (string & {})
  /** `lock`, `config`, `runtime-init`, `plugin:<name>`, `migrate:<db>`, `rpc-listen`, `ready`, … */
  phase: string
  label: string
  step?: { n: number; of: number } | null
  /** Finished phases in order, with their duration. */
  done: { phase: string; label: string; ms: number }[]
  error?: string | null
}
/** 222: the shell's tailer of `startup.json`; `status` is `null` while there is none for this engine (an older one). */
export type StartupProgress = { status: StartupStatus | null; alive: boolean; stalled: boolean; waited_ms: number }

/** The last `startup-progress` payload, for a screen mounted after the start began; `null` off desktop Tauri. */
export const startupStatus = (): Promise<StartupProgress | null> =>
  isDesktop() ? invoke<StartupProgress>('startup_status') : Promise.resolve(null)

/** The webview finished its part of the quit sequence; the shell's quit worker takes it from here (163). Desktop-only. */
export const quitAck = (): Promise<void> =>
  isDesktop() ? invoke<void>('quit_ack') : Promise.resolve()

const on = <T>(event: string, cb: (payload: T) => void): Promise<UnlistenFn> =>
  isTauri() ? listen<T>(event, (e) => cb(e.payload)) : Promise.resolve(() => {})

export const onLaunchLog = (cb: (chunk: string) => void) => on<string>('launch-log', cb)
/** 222: the shell's `startup.json` tailer, every change (250 ms poll). */
export const onStartupProgress = (cb: (p: StartupProgress) => void) => on<StartupProgress>('startup-progress', cb)
/** Tray menu / app menu: show the window and go to `path` (`/`, `/knowledge`, `/settings/appearance`). */
export const onNavigate = (cb: (path: string) => void) => on<string>('navigate', cb)
/** Native macOS Edit-menu actions (`crates/desktop/src/menu_edit.rs`) routed to the focused window. */
export type MenuEditAction = 'undo' | 'redo' | 'find' | 'find-replace' | 'find-next' | 'find-prev' | 'paste-plain'
export const onMenuEdit = (cb: (action: MenuEditAction) => void) => on<MenuEditAction>('menu:edit', cb)
/** Native macOS Window-menu "Close Tile" (⌥⌘W, `crates/desktop/src/menu_tile.rs`) sent to the focused window. */
export const onMenuCloseTile = (cb: () => void) => on<null>('menu:close-tile', () => cb())
/** A popout window closed (`WindowEvent::Destroyed` in `crates/desktop/src/lib.rs`); payload is its window label. */
export const onPopoutClosed = (cb: (label: string) => void) => on<string>('popout-closed', cb)
/** 210 §7.4 item 2: the tray's "Stop public sharing (N)" item, shown while `live > 0` (`commands::share_tray`). */
export const shareTray = (live: number): Promise<void> =>
  isTauri() ? invoke<void>('share_tray', { live }) : Promise.resolve()
/** Tray menu indicator item "Stop desktop viewing (N)", shown while this host's screen is being viewed. */
export const desktopViewingTray = (active: number): Promise<void> =>
  isDesktop() ? invoke<void>('desktop_viewing_tray', { active }) : Promise.resolve()
/** Tray click on "Stop desktop viewing": asks the webview to invoke `desktop_stop_viewing`. */
export const onDesktopViewingStop = (cb: () => void) => on<null>('desktop-viewing-stop', () => cb())
/** The tray's "Stop public sharing" ran in the shell (`crates/desktop/src/share.rs`): its `share_stop("all")` result. */
export const onShareStoppedAll = (cb: (stopped: { stopped: number; edge_pending: string | null }) => void) =>
  on<{ stopped: number; edge_pending: string | null }>('share-stopped-all', cb)
/** Settings › Integrations › Microsoft 365, browser sign-in (`crates/desktop/src/m365`): the shell's Outlook on the web sign-in that
 * the agents' Microsoft 365 tools take their tokens from. Never carries a token. */
export type M365Status = {
  /** The signed-in account (`upn` / `preferred_username` of the last token), when one was read since the app started. */
  user: string | null
  tenant: string | null
  /** Resources with a usable token now. */
  resources: ('graph' | 'outlook' | 'presence' | 'teams')[]
  /** The sign-in window is on screen. */
  signing_in: boolean
  /** The Outlook on the web origin in use. */
  outlook: string
  /** Fix plan F7: why the last sign-in failed (the block reason). */
  error: string | null
  /** Fix plan F7: token requests are refused until the user presses Sign in (Settings shows a red dot). */
  blocked_until_sign_in: boolean
}
export const m365Status = (): Promise<M365Status | null> => (isDesktop() ? invoke<M365Status>('m365_status') : Promise.resolve(null))
export const m365SignIn = (): Promise<void> => (isDesktop() ? invoke<void>('m365_sign_in') : Promise.resolve())
export const m365SwitchAccount = (): Promise<void> => (isDesktop() ? invoke<void>('m365_switch_account') : Promise.resolve())
export const m365SignOut = (): Promise<void> => (isDesktop() ? invoke<void>('m365_sign_out') : Promise.resolve())
export const onM365Status = (cb: (s: M365Status) => void) => on<M365Status>('m365-status', cb)
/** 210 §7.4 item 6: the island's LIVE badge Stop — the tray's native Stop all (`share::stop_all`), same outcome. */
export const shareStopAll = (): Promise<void> => (isTauri() ? invoke<void>('share_stop_all') : Promise.resolve())
/** Whether the main window is shown (`isVisible`; closing it only hides it → `false`). Off Tauri: `true`. */
export async function mainWindowVisible(): Promise<boolean> {
  if (!isTauri()) return true
  const main = await Window.getByLabel('main')
  return main ? main.isVisible() : false
}
/** `quit::Requested`: `restart` on Settings › Install and restart. */
export type QuitRequested = { restart: boolean }
/** `quit::Progress`: one per quit-worker step (163 D4); a second `engine` with `forced` when the daemon was killed. */
export type QuitProgress = { step: 'companion' | 'engine' | 'closing'; forced?: boolean }
/** ⌘Q / tray Quit / `theuth://quit` / Install and restart: show the overlay, RPC `shutdown` if we own the daemon, then `quitAck`. */
export const onQuitRequested = (cb: (p: QuitRequested) => void) => on<QuitRequested>('quit-requested', cb)
export const onQuitProgress = (cb: (p: QuitProgress) => void) => on<QuitProgress>('quit-progress', cb)
/** 39 §3.3: the app downloaded and verified a newer bundle; it installs at quit. */
export const onUpdateReady = (cb: (p: { version: string }) => void) =>
  on<{ version: string }>('update-ready', cb)
/** `crates/desktop/src/update.rs`: progress of an in-flight desktop update check. */
export type UpdateCheckState =
  | { phase: 'checking' }
  | { phase: 'downloading'; version: string; done: number; total?: number | null }
  | { phase: 'idle' }
export const onUpdateCheckState = (cb: (p: UpdateCheckState) => void) =>
  on<UpdateCheckState>('update-check-state', cb)
/** Settings › General › App: check now; the parked version, or `null` when current. */
export const checkUpdate = (): Promise<string | null> =>
  isTauri() ? invoke<string | null>('check_update') : Promise.resolve(null)
/** Settings › General › App: run the quit handshake and relaunch into the parked bundle. */
export const installUpdate = (): Promise<void> =>
  isTauri() ? invoke<void>('install_update') : Promise.resolve()
/** `crates/desktop/src/models.rs`: model files fetched from the release bucket at start; `verifying` = hashing a pre-existing file once. */
export type ModelsProgress =
  | { state: 'downloading'; file: string; done: number; total: number }
  | { state: 'verifying'; file: string }
  | { state: 'ready' }
  | { state: 'failed'; message: string }
export const onModelsProgress = (cb: (p: ModelsProgress) => void) =>
  on<ModelsProgress>('models-progress', cb)

// Meetings island (`crates/desktop/src/island.rs`, 03 §1). No-ops outside Tauri.
/** `set_content_protected` on both windows (decision 9); every webview then hears `capture-hidden`. */
export const setHiddenFromCapture = (hidden: boolean): Promise<void> =>
  isTauri() ? invoke<void>('set_hidden_from_capture', { hidden }) : Promise.resolve()
/** Order the island front without focusing anything, sized `width × height` logical px (44 high = strip only; the shell clamps). */
export const islandShow = (width: number, height: number): Promise<void> =>
  isTauri() ? invoke<void>('island_show', { width, height }) : Promise.resolve()
export const islandHide = (): Promise<void> => (isTauri() ? invoke<void>('island_hide') : Promise.resolve())
/** The request box was left: the panel resigns key so keystrokes return to the meeting app. */
export const islandResignKey = (): Promise<void> =>
  isTauri() ? invoke<void>('island_resign_key') : Promise.resolve()
/** Place the island: `positions[key]` for the current screen configuration wins, else the notch default. Answers `[x, y, key]`. */
export const islandPlace = (positions: Record<string, [number, number]>): Promise<[number, number, string]> =>
  isTauri() ? invoke<[number, number, string]>('island_place', { positions }) : Promise.resolve([0, 0, 'browser'])
export const onCaptureHidden = (cb: (hidden: boolean) => void) => on<boolean>('capture-hidden', cb)
/** `NSApplicationDidChangeScreenParametersNotification`: re-place the island. */
export const onScreensChanged = (cb: () => void) => on<null>('screens-changed', cb)
/** 58 §6.2 / §3.3: what this OS's island can do. Off Tauri: everything, so the fixture shows the full UI. */
export type IslandCapabilities = {
  hide_from_share: boolean
  always_on_top: boolean
  non_activating: boolean
  placement: 'notch' | 'top-centre' | 'user'
}
export const islandCapabilities = (): Promise<IslandCapabilities> =>
  isTauri()
    ? invoke<IslandCapabilities>('island_capabilities')
    : Promise.resolve({ hide_from_share: true, always_on_top: true, non_activating: true, placement: 'notch' })

// Voice key (`crates/desktop/src/point/`, 96 §4.3–4.4). No-ops outside Tauri.
/** `point::machine::State` serialised (`#[serde(tag = "state")]`); times are ms since process start. */
export type PointState =
  | { state: 'idle' }
  | { state: 'armed'; t0: number }
  | { state: 'holding'; t0: number }
  | { state: 'tap1'; t0: number; released: number }
  | { state: 'locked'; t0: number }
  | { state: 'sending'; t0: number }
  | { state: 'replying' }
/** One pointer sample in logical global points, `t_ms` from the press; `pen` = drawn (false while the mouse button is up in `mouse` mode). */
export type PointSample = { t_ms: number; x: number; y: number; pen: boolean }
export type PointStart = { at_ms: number; locked: boolean; color_hint: string | null }
/** A tick's new points, local to one display; the batch shares one pen state. */
export type PointSamples = { display_index: number; pts: [number, number][]; pen: boolean }
export type PointStop = { samples: PointSample[]; duration_ms: number; reason: 'release' | 'tap' }
export type PointCancel = { reason: 'esc' | 'short' | 'double-tap-missed' | 'cancel'; hint: string | null }
export type PointRefused = { reason: string }
/** When the trail is drawn: the whole hold, or only while the left mouse button is held (the overlay then takes the clicks). */
export type Annotate = 'always' | 'mouse'
/** Settings › Voice key → the island: show the panel to drag it (`on`), hide it again, or forget the saved spot (`reset`). */
export type VoiceKeyPlace = { on: boolean; reset?: boolean }

/** Register `chord` as the voice key (`""` unregisters); rejects with a string and keeps the old chord when it cannot be taken. */
export const voiceKeyBind = (chord: string): Promise<void> =>
  isTauri() ? invoke<void>('voice_key_bind', { chord }) : Promise.resolve()
/** Esc inside the panel, a click outside, Stop, or a failed send. */
export const pointCancel = (): Promise<void> => (isTauri() ? invoke<void>('point_cancel') : Promise.resolve())
/** The panel finished a phase: `sending → replying`, and `replying → idle` after the reply. */
export const pointDone = (): Promise<void> => (isTauri() ? invoke<void>('point_done') : Promise.resolve())
export const pointState = (): Promise<PointState> =>
  isTauri() ? invoke<PointState>('point_state') : Promise.resolve({ state: 'idle' })
/** A standing refusal (`'meeting'` while one records) answered to the next press; `null` clears it. */
export const pointRefuse = (reason: string | null): Promise<void> =>
  isTauri() ? invoke<void>('point_refuse', { reason }) : Promise.resolve()
/** The trail mode (Settings › Voice key); the main webview sends it after `voice_key_bind` and on every change. */
export const pointConfigure = (annotate: Annotate): Promise<void> =>
  isTauri() ? invoke<void>('point_configure', { annotate }) : Promise.resolve()
/** Create a missing `overlay-<n>` per monitor; the labels. */
export const overlayEnsure = (): Promise<string[]> =>
  isTauri() ? invoke<string[]>('overlay_ensure') : Promise.resolve([])
export const onPointStart = (cb: (p: PointStart) => void) => on<PointStart>('point:start', cb)
export const onPointLock = (cb: () => void) => on<Record<string, never>>('point:lock', cb)
export const onPointSamples = (cb: (p: PointSamples) => void) => on<PointSamples>('point:samples', cb)
export const onPointStop = (cb: (p: PointStop) => void) => on<PointStop>('point:stop', cb)
export const onPointCancel = (cb: (p: PointCancel) => void) => on<PointCancel>('point:cancel', cb)
export const onPointRefused = (cb: (p: PointRefused) => void) => on<PointRefused>('point:refused', cb)
export const voiceKeyPlace = (p: VoiceKeyPlace): Promise<void> => (isTauri() ? emitTo('island', 'voice-key:place', p) : Promise.resolve())
export const onVoiceKeyPlace = (cb: (p: VoiceKeyPlace) => void) => on<VoiceKeyPlace>('voice-key:place', cb)
/** The island left `placing` (Done, or a gesture started): Settings' button flips back. */
export const voiceKeyPlaced = (): Promise<void> => (isTauri() ? emitTo('main', 'voice-key:placed', {}) : Promise.resolve())
export const onVoiceKeyPlaced = (cb: () => void) => on<Record<string, never>>('voice-key:placed', cb)

// iOS in-app OAuth sheet (`SFSafariViewController` / `ASWebAuthenticationSession`). No-ops outside iOS.
/** Open an OAuth sign-in URL in the iOS in-app auth browser (`ephemeral` for secondary accounts); no-op outside iOS. */
export const openAuthBrowser = (url: string, ephemeral = false): Promise<void> =>
  isIos() ? invoke<void>('open_auth_browser', { url, ephemeral }) : Promise.resolve()
/** Close the iOS in-app auth browser after `LoginFinished`; no-op outside iOS. */
export const closeAuthBrowser = (): Promise<void> =>
  isIos() ? invoke<void>('close_auth_browser') : Promise.resolve()
/** Fired when the user manually closes the iOS auth browser before `LoginFinished`; no-op outside iOS. */
export const onAuthBrowserDismissed = (cb: () => void): Promise<UnlistenFn> =>
  isIos() ? on<null>('auth-browser-dismissed', () => cb()) : Promise.resolve(() => {})

// iOS hardware keyboard detection (`GCKeyboard.coalescedKeyboard`). No-ops outside iOS.
/** Whether a hardware keyboard is currently attached on iOS; `false` outside iOS. */
export const hardwareKeyboardConnected = (): Promise<boolean> =>
  isIos() ? invoke<boolean>('hardware_keyboard_connected') : Promise.resolve(false)
/** Fired on iOS when a hardware keyboard connects or disconnects; no-op outside iOS. */
export const onHardwareKeyboard = (cb: (connected: boolean) => void): Promise<UnlistenFn> =>
  isIos() ? on<boolean>('hardware-keyboard', cb) : Promise.resolve(() => {})

// Liquid Glass behind-window backdrop (`set_window_glass`). No-op outside Tauri; macOS applies native blur and
// transparent webview background for the calling window, other platforms return Ok(()) no-op.
export const setWindowGlass = (enabled: boolean): Promise<void> =>
  isTauri() ? invoke<void>('set_window_glass', { enabled }) : Promise.resolve()

// iOS/iPadOS Share Extension App Group queue (`crates/desktop/src/ios_share_queue.rs`). No-ops outside iOS.
export type ShareTargetKind = 'default' | 'desk' | 'session' | 'new'
export type ShareTarget = {
  id: string
  kind: ShareTargetKind
  engine_id?: string
  session_id?: string
  desk_name?: string
  title: string
  subtitle?: string
}
export type ShareTargetsSnapshot = {
  version: number
  updated_at_ms: number
  default_target_id: string
  engine_name?: string
  targets: ShareTarget[]
}
export type SharedUrl = { url: string; title?: string }
export type SharedFile = {
  stored_name: string
  original_name: string
  mime_type?: string
  ext: string
  bytes: number
  is_image: boolean
}
export type SharedPayload = {
  urls: SharedUrl[]
  texts: string[]
  files: SharedFile[]
}
export type QueuedShareItem = {
  version: number
  id: string
  client_input_id: string
  created_at_ms: number
  note: string
  target: ShareTarget
  payload: SharedPayload
}

/** Pending share items from the iOS App Group queue in FIFO order; empty off iOS. */
export const shareQueueList = (): Promise<QueuedShareItem[]> =>
  isIos() ? invoke<QueuedShareItem[]>('share_queue_list') : Promise.resolve([])
/** Read a queued share attachment as standard base64 for `put_attachment`; fails off iOS. */
export const shareQueueReadFile = (itemId: string, storedName: string): Promise<string> =>
  isIos()
    ? invoke<string>('share_queue_read_file', { itemId, storedName })
    : Promise.reject(new Error('share_queue_read_file is iOS-only'))
/** Acknowledge delivery of a queued share item, removing its JSON and copied files. */
export const shareQueueAck = (itemId: string): Promise<boolean> =>
  isIos() ? invoke<boolean>('share_queue_ack', { itemId }) : Promise.resolve(false)
/** Persist the target-picker snapshot (`targets.json`) into the App Group container; no-op off iOS. */
export const shareTargetsSync = (snapshot: ShareTargetsSnapshot): Promise<void> =>
  isIos() ? invoke<void>('share_targets_sync', { snapshot }) : Promise.resolve()

// iOS/iPadOS Agent Widgets App Group & Keychain bridge (`crates/desktop/src/ios_widgets.rs`). No-ops outside iOS.
export type IosWidgetSpec = {
  id: string
  name: string
  rev: number
  families: string[]
  layout: unknown
  data?: unknown
  refresh?: { min_interval_secs: number } | null
  tap?: { open: string | null } | null
  created_by?: string | null
  updated_ms?: number | null
}
export type IosWidgetSnapshot = {
  widget_id: string
  rev: number
  generated_ms: number
  layout: unknown
  data: unknown
  stale_after_ms?: number | null
  tap?: { open: string | null } | null
}
export type IosWidgetPushTokenRecord = {
  token: string
  app: string
  topic: string
  sandbox: boolean
  widget_ids: string[]
  updated_at_ms: number
}
export type IosQueuedWidgetAction = {
  id: string
  request_id: string
  widget_id: string
  deck: string
  action: string
  args?: Record<string, unknown> | null
  created_at_ms: number
}
export type IosWidgetMailboxCredentials = {
  engine_id: string
  device_id: string
  device_pub_b64: string
  device_priv_b64: string
  mailbox_key_b64?: string | null
  mailbox_token_b64?: string | null
  relay_url: string
}

/** Sync `WidgetSpec` list and optional `WidgetSnapshot`s into the App Group and reload WidgetKit timelines. */
export const widgetSpecsSync = (specs: IosWidgetSpec[], snapshots?: IosWidgetSnapshot[]): Promise<void> =>
  isIos() ? invoke<void>('widget_specs_sync', { specs, snapshots: snapshots ?? null }) : Promise.resolve()
/** Persist paired engine credentials into the shared App Group Keychain for WidgetKit mailbox decryption. */
export const widgetCredentialsSync = (credentials: IosWidgetMailboxCredentials | null): Promise<void> =>
  isIos() ? invoke<void>('widget_credentials_sync', { credentials }) : Promise.resolve()
/** Read the latest WidgetKit push token written by `TheuthWidgetPushHandler` / `WidgetCenter.currentPushInfo`. */
export const widgetPushTokenRead = (): Promise<IosWidgetPushTokenRecord | null> =>
  isIos() ? invoke<IosWidgetPushTokenRecord | null>('widget_push_token_read') : Promise.resolve(null)
/** Pending `deck_action` widget button taps queued when the relay action uplink was unavailable. */
export const widgetActionsList = (): Promise<IosQueuedWidgetAction[]> =>
  isIos() ? invoke<IosQueuedWidgetAction[]>('widget_actions_list') : Promise.resolve([])
/** Acknowledge a drained `deck_action` item, deleting its queued file from the App Group. */
export const widgetActionsAck = (actionId: string): Promise<boolean> =>
  isIos() ? invoke<boolean>('widget_actions_ack', { actionId }) : Promise.resolve(false)
/** Trigger WidgetKit timeline reload (`kind` optional; omitted reloads all timelines). */
export const widgetReload = (kind?: string): Promise<void> =>
  isIos() ? invoke<void>('widget_reload', { kind: kind ?? null }) : Promise.resolve()
/** Emitted when `WidgetExtension` updates the WidgetKit push token or the app resumes. */
export const onIosWidgetPushToken = (cb: () => void): Promise<UnlistenFn> =>
  isIos() ? on<null>('ios-widget-push-token', () => cb()) : Promise.resolve(() => {})
/** Emitted when a widget `deck_action` button tap is queued for RPC drain. */
export const onIosWidgetActionQueued = (cb: () => void): Promise<UnlistenFn> =>
  isIos() ? on<null>('ios-widget-action-queued', () => cb()) : Promise.resolve(() => {})
/** Emitted when an `open_url` widget button carries a non-`theuth://` external URL. */
export const onIosWidgetOpenUrl = (cb: (url: string) => void): Promise<UnlistenFn> =>
  isIos() ? on<string>('ios-widget-open-url', cb) : Promise.resolve(() => {})
/** Fired on iOS when the Share Extension posts a Darwin notification or the app returns to foreground. */
export const onIosShareQueueUpdated = (cb: () => void): Promise<UnlistenFn> =>
  isIos() ? on<null>('ios-share-queue-updated', () => cb()) : Promise.resolve(() => {})
