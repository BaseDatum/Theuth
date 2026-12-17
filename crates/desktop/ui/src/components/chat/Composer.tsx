import { useQuerySupport } from '@/rpc/capabilities'
import { supports, UnsupportedCapability } from '@/rpc/discovery'
import { privateRequirements, endlessRequirements, logRequirements } from './requirements'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { open as pickFiles } from '@tauri-apps/plugin-dialog'
import {
  ChevronLeft,
  ChevronRight,
  CircleAlert,
  FileUp,
  GitFork,
  Keyboard,
  Loader2,
  MessageSquarePlus,
  Paperclip,
  Plus,
  Sparkles,
  Square,
  StickyNote,
  Terminal,
  X } from 'lucide-react'
import {
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
  type SyntheticEvent,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { notify as toast } from '@/lib/notify'
import { Button } from '@/components/ui/button'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { Textarea } from '@/components/ui/textarea'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { DictionarySuggestion } from '@/components/ui/DictionarySuggestion'
import * as dictation from '@/lib/dictation'
import * as dictationBuffer from '@/lib/dictation-buffer'
import { extFor, putAttachment, seedFile } from '@/lib/files'
import { usePanes } from '@/lib/panes'
import { type AttachRef, DRAG_TYPE, atTrigger, compose, droppedRef, terminalRef, toRef } from '@/lib/attach'
import { parseFrontpageLink } from '@/lib/deep-links'
import { resolveFrontpagePasteLink } from '@/components/decks/frontpage-rpc'
import { loadRecents, pushRecents, saveRecents, stripAt } from '@/lib/attach-picker'
import { replaceAtWithText } from '@/lib/task-keys'
import {
  type InlineTrigger,
  filterPromptTriggers,
  filterSkillTriggers,
  inlineTrigger,
  insertExpansion,
  stripTrigger,
} from '@/lib/composer-triggers'
import { attach, attachRef, drop, expand, type Pastes, reconcileShelved, type Shelf, tokenize, untoken } from '@/lib/pastes'
import { pasteText } from '@/lib/paste-markdown'
import { applyText } from '@/lib/text-edit'
import { MENU_EDIT_EVENT } from '@/lib/menuEditRouter'
import { isDesktop, isIos, touch } from '@/lib/platform'
import { sessionLocation } from '@/lib/session-location'
import { engineLabel, ownerUnreachable, parkIfOffline, retryNotOwner, routed, sessionDraining, useOwnerOffline } from '@/lib/owner'
import { VIEW, isPrivate, usePrivate } from '@/lib/private'
import { HeldCancelled, cancelHeld, deadline, heldOf, hold, useOutbox } from '@/lib/outbox'
import { queryKeys, useApi } from '@/lib/rpc'
import { useMesh } from '@/components/tasks/queries'
import type { CreateSessionOptions, MemoryMode } from '@/rpc/bindings/method.sessionsync.input'
import { EMPTY, PLAIN_OPTIONS, sendFirst, useDraftTarget, useDrafts, useSkillDraft } from '@/lib/drafts'
import { sanitizeHarnessPick } from '@/lib/harness-options-cache'
import { isHarnessSession, sessionCaps } from '@/lib/sessionCaps'
import { parallelStreamRefusal } from '@/lib/streams'
import { sendParked } from '@/lib/send-parked'
import { type Suffix, activeFor, activeSuffix, useSuffixes, withSuffix } from '@/lib/suffixes'
import { YOUNG_MS, useRemoteStart } from '@/lib/remote-start'
import { DEBOUNCE_MS as PATH_DEBOUNCE_MS, type PathPopup, accept as acceptPath, pathKey, pathTrigger, step as stepPath } from '@/lib/path-complete'
import { useIsMobile } from '@/hooks/use-mobile'
import { interrupt, phase, press } from '@/lib/composer-state'
import { activePaneOf, markActiveComposer, registerComposer, shouldRefocus } from '@/lib/composer-focus'
import * as speech from '@/lib/speech'
import * as talk from '@/lib/talk'
import { useTalkSettings } from '@/lib/talk-settings'
import { label as chordLabel, matches as chord } from '@/lib/chord'
import { useShortcuts } from '@/lib/shortcuts'
import { cn } from '@/lib/utils'
import { SendMark } from '@/components/Mark'
import { noteText } from '@/lib/voice-note'
import { type NoteEvent, usePendingNotes } from '@/lib/voice-pending'
import { stripRows } from '@/lib/session-tree'
import { type Act as StopAct, IDLE as STOP_IDLE, type Stop as StopState, progress as stopProgress, step as stepStop } from '@/lib/stop-gesture'
import type { CancelScope } from '@/rpc/bindings/method.agent.input'
import { LOCAL, useEngines } from '@/link/engines'
import { useConnection } from '@/store/connection'
import { useScope } from '@/store/engine-scope'
import { useSessionField, useSessions } from '@/store/sessions'
import { terminalKey, useUserTerminals, type UserTerminal } from '@/store/terminals'
import { createNote } from '@/components/notes/create'
import { useNotes } from '@/components/notes/useNotes'
import { AttachPicker } from './AttachPicker'
import { InlinePicker, type InlinePickerItem } from './InlinePicker'
import { PillRow, SkillPicker, SkillsEntry } from './SkillPicker'
import { SuffixList, SuffixScopes } from './SuffixPicker'
import { CommunicationNotice, useCommunication } from './CommunicationNotice'
import { useNextPick } from './NextSteps'
import { requestFollowBottom } from './follow'
import { ContextPicker } from './ContextPicker'
import { MicButton } from './MicButton'
import { useNoteRecorder } from './use-note-recorder'
import { StopButton } from './StopButton'
import { StopHoldMenu } from './StopHoldMenu'
import { CancelHint, DeleteNote, RecordingMeta, reduced, type Stage } from './VoiceHold'
import { HeldStrip } from './HeldStrip'
import { PendingNoteBubble } from './PendingNote'
import { type Uploaded, uploadWait, useUploads } from './uploads'
import { McpMenu } from './McpMenu'
import { COMPOSER_ICON, COMPOSER_ICON_BOX, COMPOSER_ICON_STROKE } from './composer-icons'
import { ApprovalShield, ComposerMeta, ContextButton, useComposerMeta } from './ComposerMeta'
import { ComposerModel } from './ModelMenu'
import { OwnerOfflineCard } from './OwnerOfflineCard'
import { PauseAllBanner } from './PauseAllBanner'
import { RecordingBox, VoiceWave, useVoiceSource } from '@/components/voice/VoiceWave'
import { TalkGlyph, TalkLiveGlyph } from '@/components/voice/VoiceIcons'
import { TalkCollapsedBar, TalkColumn, canCancelTalkOnEsc, isTalkCollapsible, talkOpenAction, useTalkSession } from '@/components/talk/TalkColumn'
import { tapOrLevels } from '@/lib/visual-source'
import { QueuedChips, withdrawInto } from './QueuedChips'
import { COMMANDS, type Ctx, FRESH, type HarnessMenu, type SlashItem, draftSkill, isCommand, run, sendRaw, slashMenu } from './slash'
import { PluginCommandCard } from '@/components/plugins/PluginSurface'
import { usePluginCommands } from '@/lib/plugins'
import { openTalkView } from '@/components/tiles/open'
import { useTileHost } from '@/components/tiles/host'
import { DraftEnvChipsBar } from '@/components/environments/EnvChipsBar'
import {
  ENVIRONMENTS_POPOVER_CLASS,
  type EnvironmentsDialogAction,
  EnvironmentsDialogs,
  EnvironmentsMenuEntry,
  EnvironmentsPanel,
} from '@/components/environments/EnvironmentsPopover'

/** New Chat options (51 §8.3, 137 §11.3): `private` selects memory-only retention; `project` is root metadata; `memory` selects the context mode (`epochs` | `endless` | `log`); `meshId` scopes a local chat to a paired mesh (Shape A). */
export type DraftCreate = {
  private: boolean
  project: string | null
  memory?: MemoryMode
  /** External ACP harness key (`agents.yaml`), or `null`/`undefined` for native theuth. */
  harness?: string | null
  /** Explicit environment names chosen for this draft (`undefined` = inherit Space/project defaults). */
  environments?: string[] | null
  /** Tool profile names chosen for this draft (`undefined` / `null` / empty = Everything default). */
  profiles?: string[] | null
  /** Shape A: mesh id for a local chat, `null` for device-only, or `undefined` when unscoped / not yet chosen. */
  meshId?: string | null
  /** True when the user has >1 paired mesh on the local engine and must pick a mesh (or device-only) before sending. */
  needsMeshChoice?: boolean
  /** Temporary send blocker with user-facing explanation (e.g. target node still syncing mesh history). */
  waitingReason?: string | null
}
/** The draft with every option at its default: what `new_session()` would create. */
export const PLAIN_DRAFT: DraftCreate = { private: false, project: null, memory: undefined, harness: null }

/**
 * The `create_session` options for a draft; `memory` is passed whenever explicit or differing from the engine
 * default (private sessions downgrade `'log'` to `'epochs'`). `pick` is the draft's model/effort (148 R1): this
 * session's only, `null` = the engine's default. When `draft.harness` is set, native-only options (private
 * retention, context memory mode) are suppressed.
 */
export function createOptions(draft: DraftCreate, pick: { model: string | null; effort: string | null } = { model: null, effort: null }): CreateSessionOptions {
  const harness = isHarnessSession(draft.harness) ? draft.harness.trim() : null
  const priv = !harness && draft.private
  const memory: MemoryMode | undefined = harness ? undefined : priv && draft.memory === 'log' ? 'epochs' : draft.memory
  const effectivePick = harness ? sanitizeHarnessPick(harness, pick) : pick
  return {
    ...PLAIN_OPTIONS,
    retention: priv ? 'private' : 'durable',
    project: draft.project,
    view: priv ? VIEW : null,
    model: effectivePick.model,
    effort: effectivePick.effort,
    ...(harness ? { harness } : {}),
    memory,
    ...(draft.environments !== undefined ? { environments: draft.environments } : {}),
    ...(!harness && draft.profiles && draft.profiles.length > 0 ? { profiles: draft.profiles } : {}),
    ...(draft.meshId !== undefined ? { mesh_id: draft.meshId } : {}),
  }
}

/** A machine name the box never breaks inside: no-break spaces, and a word joiner after each hyphen (`cloud-1`). */
const unbroken = (name: string): string => name.replace(/ /g, '\u00a0').replace(/-/g, '-\u2060')

/** The box width (px) under which the placeholder takes its short form. 215 C2: measured on the whole box now that the
 * text runs its full width (the buttons sit on the toolbar row underneath). */
const NARROW_BOX_PX = 480

/** Whether `ref`'s element is narrower than `max` px, live. */
function useNarrow(ref: RefObject<HTMLElement | null>, max: number): boolean {
  const [narrow, setNarrow] = useState(false)
  useEffect(() => {
    const el = ref.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(([e]) => e && setNarrow(e.contentRect.width < max))
    ro.observe(el)
    return () => ro.disconnect()
  }, [ref, max])
  return narrow
}

/** `ref`'s element's content width (px), live; `undefined` until measured (or with no ResizeObserver). */
function useWidth(ref: RefObject<HTMLElement | null>): number | undefined {
  const [width, setWidth] = useState<number | undefined>(undefined)
  useEffect(() => {
    const el = ref.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(([e]) => e && setWidth(Math.floor(e.contentRect.width)))
    ro.observe(el)
    return () => ro.disconnect()
  }, [ref])
  return width
}

/** 215 C2: the model's slot on the composer's bar: the room every button leaves (it is the bar's one `flex-1` item), so
 * the label picks the longest step that fits (`modelStep`) and never pushes a button. Its own component: the slot's
 * live width re-renders the picker alone, never the whole composer, on every pixel of a drag. */
function ModelSlot({ session, own, show, targetEngine }: { session: string | null; own: boolean | undefined; show: boolean; targetEngine?: string | null }) {
  const slot = useRef<HTMLDivElement>(null)
  const room = useWidth(slot)
  return (
    <div ref={slot} data-model-slot="" className="-ml-1 flex min-w-0 flex-1 justify-end">
      {show && <ComposerModel session={session} own={own} room={room} targetEngine={targetEngine} />}
    </div>
  )
}

/** The box's placeholder. An exported session's human input never joins a peer task; it steers a human turn or waits
 * behind a task (50 §6.3). 183 §12.1 / mock panel 3: a chat owned elsewhere names the machine it runs on, a steer too;
 * `short` (a narrow window or a touch screen) drops the `Message — ` lead, and the name itself never breaks. */
export function placeholderFor(o: { readOnly?: boolean; running: boolean; exports: boolean; skill?: string; runsOn?: string; short?: boolean }): string {
  const on = o.runsOn && unbroken(o.runsOn)
  const remote = on && (o.short ? `Runs on ${on}` : `Message — runs on ${on}`)
  if (o.readOnly) return 'Talking — speak, or stop the talk to type'
  if (o.running) return o.exports ? 'Send privately…' : remote || 'Send to steer…'
  if (o.skill) return `Words for ${o.skill} (optional)`
  return remote || '…'
}

const none = () => EMPTY.pastes
const NO_SKILLS: readonly string[] = []
const IMAGE = /\.(png|jpe?g|gif|webp|bmp)$/i

/** Files on a paste event (any type — images, PDFs, zip, markdown, extensionless); empty for text pastes. */
export function pastedFiles(data: { items?: ArrayLike<Pick<DataTransferItem, 'kind' | 'getAsFile'>>; files?: ArrayLike<File> }): File[] {
  const fromItems = Array.from(data.items ?? [])
    .filter((i) => i.kind === 'file')
    .map((i) => i.getAsFile())
    .filter((f): f is File => f !== null)
  return fromItems.length > 0 ? fromItems : Array.from(data.files ?? [])
}
/**
 * Seed the next mount of `session`'s composer (`null` = the new chat at `/`; `panel` = a note page's panel) with `text`
 * and a held chip per reference in `refs` (59 §5.4 "Ask theuth…", 66 §7.8 "Attach to chat…").
 */
export function prefillDraft(session: string | null, text: string, refs: AttachRef[] = [], panel = false): void {
  useDrafts.getState().set(`${panel ? 'panel:' : ''}${session ?? ''}`, { text, pastes: refs.reduce((held, r) => attachRef(r, held), none()) })
}
/** Append `text` to `session`'s draft, keeping what is typed and held (73 §6.8 "Ask about this"); `head` is prepended only when the draft is empty. */
export function appendDraft(session: string, text: string, head = ''): void {
  const cur = useDrafts.getState().by[session] ?? EMPTY
  useDrafts.getState().set(session, { ...cur, text: cur.text ? `${cur.text}${text}` : `${head}${text}` })
}

/** 153 §4.2 stage 4: the slash commands dictation may write — theuth's, and the harness's with their slash (`skill:x` → `/skill:x`). */
export function dictationCommands(harness: readonly { name: string }[] | null | undefined): string[] {
  return [...COMMANDS.map((c) => c.name), ...(harness ?? []).map((c) => (c.name.startsWith('/') ? c.name : `/${c.name}`))]
}

/**
 * 153 §7.4 "send it": `auto` is the landed value waiting to be sent; it fires once the box's `text` is that value and
 * is cleared in the same step, so one spoken send is one `submit()`. A dictation that only armed the phrase on a
 * partial lands with `send: false` (`lib/dictation.finish`) and never sets `auto`.
 */
export function spokenSend(auto: string | null, text: string): { fire: boolean; auto: string | null } {
  return auto !== null && text === auto ? { fire: true, auto: null } : { fire: false, auto }
}

/** A send's ack is one round trip ("returns once queued"): longer means a socket the OS never closed (70 SEND-NEVER-LOSES); the clock runs only while the connection is open (`lib/outbox` `deadline`). */
const SEND_TIMEOUT_MS = 15_000
class SendTimeout extends Error {
  constructor() {
    super('Not sent: no reply from the engine')
  }
}
/** The edit box, textarea and its read-only stand-in while dictating (54 §7). 215 C2: a slim inset so the text lines up
 * with the toolbar's first button; one line tall until it grows. */
const BOX =
  'min-h-8 resize-none border-0 bg-transparent px-1 py-1 text-[17px] leading-6 shadow-none focus-visible:ring-0 md:text-[17px] dark:bg-transparent'
/**
 * The bottom bar's narrow-width fit, from the box's measured content width (`useNarrow`, a ResizeObserver) rather than a
 * CSS container query: `container-type` puts the bar in a containment context, and iOS WebKit has left content inside
 * one unpainted. Under 300 px the gaps tighten and the round buttons go 36 → 32 px (a running talk plus Steer and Stop
 * still need it in a 280 px pane); nothing is ever hidden for room.
 */
export const BAR_TIGHT_PX = 300
export const barFit = (tight: boolean): string => cn(tight && 'gap-0.5 [&_button.size-9]:size-8')
/** A press held this long on Send/Steer is the interrupt gesture (items 7/8): fingers have no ⌘↩. */
const LONG_PRESS = 500

/** Tap → `onPress`; held ≥ `LONG_PRESS` → `onLong`, and the click that follows the release is swallowed. */
function useLongPress(onPress: () => void, onLong: () => void) {
  const timer = useRef<number | undefined>(undefined)
  const fired = useRef(false)
  const clear = () => clearTimeout(timer.current)
  return {
    onPointerDown: () => {
      fired.current = false
      clear()
      timer.current = window.setTimeout(() => {
        fired.current = true
        onLong()
      }, LONG_PRESS)
    },
    onPointerUp: clear,
    onPointerLeave: clear,
    onPointerCancel: clear,
    onClick: () => {
      if (fired.current) fired.current = false
      else onPress()
    },
    // No callout / context menu under a held finger.
    onContextMenu: (e: SyntheticEvent) => e.preventDefault(),
  }
}

/** The slash popup: commands matching the typed word, one highlighted. D15: in an ACP session each row names its source (theuth / the harness). */
function SlashList({
  items,
  selected,
  onPick,
}: {
  items: readonly SlashItem[]
  selected: number
  onPick(item: SlashItem): void
}) {
  return (
    <div
      data-slash-list=""
      className="absolute bottom-full left-0 z-40 mb-2 max-h-[min(18rem,calc(var(--visible-band,100dvh)-10rem))] w-full overflow-y-auto overscroll-contain rounded-xl border bg-popover p-1 text-sm shadow-md"
    >
      {items.map((c, i) => (
        <button
          type="button"
          key={`${c.source ?? ''}:${c.name}`}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onPick(c)}
          className={cn(
            'flex w-full items-baseline gap-2 rounded-lg px-3 py-2 text-left pointer-coarse:min-h-11 pointer-coarse:items-center',
            i === selected && 'bg-accent',
          )}
        >
          <span className="shrink-0 font-mono">{c.name}</span>
          {c.hint && <span className="shrink-0 font-mono text-fg-tertiary">{c.hint}</span>}
          <span className="ml-auto min-w-0 truncate text-fg-secondary">{c.desc}</span>
          {c.source && <span className="shrink-0 rounded-sm border border-border-subtle px-1 text-[10px] leading-4 text-fg-tertiary">{c.source}</span>}
        </button>
      ))}
    </div>
  )
}

/** PATH-AC: the path list anchored at the token; on a phone a chip row above the box. `…` when the engine cut the listing. */
function PathList({ popup, mobile, onPick }: { popup: PathPopup; mobile: boolean; onPick(i: number): void }) {
  return (
    <div
      data-path-list=""
      className={cn(
        'absolute bottom-full left-0 z-40 mb-2 w-full rounded-xl border bg-popover p-1 font-mono text-sm shadow-md',
        mobile ? 'flex gap-1 overflow-x-auto' : 'max-h-[min(18rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto overscroll-contain',
      )}
    >
      {popup.items.map((c, i) => (
        <button
          type="button"
          key={c.insert}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => onPick(i)}
          className={cn(
            'rounded-lg px-3 py-2 text-left pointer-coarse:min-h-11',
            mobile ? 'inline-flex shrink-0 items-center whitespace-nowrap border' : 'flex w-full items-center',
            i === popup.selected && 'bg-accent',
            c.is_dir && 'text-fg-secondary',
          )}
        >
          {c.display}
        </button>
      ))}
      {popup.truncated && <span className="inline-flex items-center px-3 py-2 text-fg-tertiary">…</span>}
    </div>
  )
}

/**
 * ChatGPT's composer: `+` attach on the left, send / stop on the right, Enter
 * sends (mid-turn: queues a steer), ⌘/Ctrl+Enter interjects (cancels the turn
 * so the message runs now), Shift+Enter breaks a line. A large paste is held as a chip above the box (`lib/pastes`,
 * `HeldStrip`) and its `⟦paste n⟧` token lands at the caret; submit puts the block back where the token stands, so
 * several blocks interleave with typed words in order. Deleting a token drops its chip, a chip's ✕ its token. Attachments
 * and documents are chips without tokens. `/` at column 0 opens
 * the command list; `/skill:<name>` parks a skill on the next send; a built-in or known `/<skill>` runs now
 * (`isCommand`); any other `/x` — a path, a typo — is message text.
 */
export function Composer({
  session,
  pane,
  draftCreate,
  pinned,
  sessionTitle,
  onCreated,
  onUncreated,
  resolveSession,
  onSent,
  compact = false,
  readOnly = false,
  strip,
  ownModel,
  lead,
  deliver,
  draftScope,
  carries = false,
  autoFocus = true,
  targetEngine,
  variant = 'default',
}: {
  session: string | null
  /** The split pane this composer sits in when it is not `session`'s (a draft pane's id); `null` = not tiled, always addressed. */
  pane?: string | null
  draftCreate?: DraftCreate
  /** 59 §7.3 chat under a note: this document's marker line leads every message (not removable here). */
  pinned?: AttachRef
  /** Title of the session the first message creates (a note's chat: the note title). */
  sessionTitle?: string
  onCreated?: (session: string) => void
  /** 183 §5.6: with `onCreated`, the first message of a chat just created on another machine did not go: put this
   * host back on its draft (the text is still there). Without it such a host opens the chat only after the send. */
  onUncreated?: (session: string) => void
  /** 128 R6: with `session` null, the first send goes to the session this resolves (theuth's desk) instead of a new one; the default navigation to `/c/$session` follows. */
  resolveSession?: () => Promise<string>
  /** A bound `session` took the message (steer or send_input): the host may follow it. */
  onSent?: (session: string) => void
  /** Tighter box for a panel. */
  compact?: boolean
  /** 76 §0.12: the talk view's transcript — the box shows but takes nothing; speech is the input. */
  readOnly?: boolean
  /** 171F B7: a strip drawn on top of the input box (below the queued chips): the contact allow strip. */
  strip?: ReactNode
  /** 215 C2: forwarded as `own` to the toolbar's model picker (157 D1: the page's own pane, a notebook's chat column). */
  ownModel?: boolean
  /** 218: buttons at the toolbar's left end, before Add (the whiteboard's tools button and session picker). */
  lead?: ReactNode
  /** 218: the host sends a plain message itself (the whiteboard's send: images, context, a first send's session) and
   * answers the session it went to; a new session it made is not navigated to (`onSent` gets it). Commands, `/skill:`
   * and parked skills keep their own paths. */
  deliver?: (m: { text: string; files: string[]; clientId: string }) => Promise<string>
  /** The draft key's prefix (default: `panel:` with `onCreated`, else none): a host that keeps its own drafts. */
  draftScope?: string
  /** 218: the host sends something besides the words (the whiteboard's fresh marks): an empty box can send. */
  carries?: boolean
  /** When `false`, never claim focus on mount/send or via `theuth:focus-composer` (e.g. docked over a terminal). */
  autoFocus?: boolean
  /** Explicit target engine for a draft (`session === null`), overriding `useDraftTarget` for model listing. */
  targetEngine?: string | null
  /** `'broadcast'` omits per-chat tools, context, approvals and model controls while keeping attachments. */
  variant?: 'default' | 'broadcast'
}) {
  const broadcast = variant === 'broadcast'
  const client = useConnection(s => s.client)
  const canQuery1 = useQuerySupport(["list_models"])
  const canQuery1_2 = useQuerySupport(["vision_model"])
  const canQuery1_3 = useQuerySupport(["list_skills"])
  const canUseSkills = useQuerySupport(["list_skills", "use_skill"])
  const canQuery1_4 = useQuerySupport(["list_sessions"])
  const api = useApi()
  const active = useEngines((s) => s.active)
  // Host paths (native drop / dialog) only mean something to the daemon on this machine.
  const hostFiles = isDesktop() && active === LOCAL
  const fileInput = useRef<HTMLInputElement>(null)
  const navigate = useNavigate()
  // When talk runs in another session (`talkElsewhere`), pressing Talk opens that session's talk view.
  const tileHost = useTileHost()
  const showTalk = (target: string) => openTalkView(target, tileHost, (s) => void navigate({ to: '/talk/$session', params: { session: s } }))
  const turnRunning = useSessionField(session ?? '', 'running') ?? false
  const activity = useSessionField(session ?? '', 'activity')
  // A `/compact` mini-turn owns the session without a `TurnStarted` (07 §8.6): a plain send
  // must queue (steer, shown as a chip), and only the explicit stop/interject may cancel it.
  const running = turnRunning || activity === 'compacting'
  const queued = useSessionField(session ?? '', 'queued')
  /** The queue minus the inputs a "Stop and hold queue" parked: those start no turn and are not steers waiting on this one. */
  const steers = queued?.filter((q) => !q.held)
  const keys = useShortcuts((s) => s.chords)
  const model = useSessionField(session ?? '', 'model')
  const parent = useSessionField(session ?? '', 'parent')
  /** A "Next:" pick for this session (the transcript's last item, `useNextSteps`), sent here as typed. */
  const nextPick = useNextPick((s) => (session ? s.by[session] : undefined))
  const agent = useSessionField(session ?? '', 'agent')
  const draftHarnessState = useDrafts((s) => s.settings.create?.harness ?? null)
  const activeHarness = session ? agent : (draftCreate?.harness ?? draftHarnessState)
  const caps = sessionCaps(activeHarness)
  const harnessCommands = useSessionField(session ?? '', 'harnessCommands')
  const defaultModel = useConnection((s) => s.info?.default_model)
  // 148 R1: a new session starts on the draft's pick, else the engine's defaults (a draft pick never sets those).
  const defaultEffort = useConnection((s) => s.info?.default_effort)
  const { data: models } = useQuery({ enabled: canQuery1 && !broadcast,
    queryKey: targetEngine ? [...queryKeys.models, targetEngine] : queryKeys.models,
    queryFn: () => api.list_models(targetEngine),
  })
  // 52 §3.2: what happens to an image the main model cannot see; the server stays authoritative when this is stale.
  const { data: visionModel } = useQuery({ enabled: canQuery1_2,
    queryKey: queryKeys.visionModel,
    queryFn: () => api.vision_model(),
  })
  // The skill index: which `/<word>` sends are skills (`isCommand`); the popup itself lists only `COMMANDS`.
  const { data: skillIndex } = useQuery({ enabled: canQuery1_3,
    queryKey: queryKeys.skills,
    queryFn: () => api.list_skills(),
  })
  // A panel's composer (`onCreated`) keeps its own draft apart from the chat page's for the same session.
  // The draft is the store's (`lib/drafts`): durable across remounts, pane switches and a relaunch.
  const draftKey = `${draftScope ?? (onCreated ? 'panel:' : '')}${session ?? ''}`
  const { text, pastes, unsent } = useDrafts((s) => s.by[draftKey] ?? EMPTY)
  const setText = (t: string) => useDrafts.getState().setText(draftKey, t)
  const setPastes = (p: Pastes | ((held: Pastes) => Pastes)) => useDrafts.getState().setPastes(draftKey, p)
  /** Skills parked for the next send (`lib/drafts` `useSkillDraft`), in order: the send becomes `sendParked`. */
  const skills = useSkillDraft((s) => (session ? s.by[session] : undefined)) ?? NO_SKILLS
  /** `+` › Skills or `$`: park the pick here; a new chat is created and opened the way `/skill:` does (`draftSkill`), the
   * typed words and held chips moving with it. The menu closes; reopening it adds the next skill. */
  const pickSkill = (name: string, nextText?: string) => {
    setMenu(false)
    setSkillStep(false)
    if (session) {
      useSkillDraft.getState().add(session, name)
      ref.current?.focus()
      return
    }
    const held = pastes
    const text = nextText ?? (useDrafts.getState().by[draftKey] ?? EMPTY).text
    draftSkill(api, navigate, null, name, text, suffixChat).then(
      (id) => {
        useDrafts.getState().setPastes(id, held)
        reset()
      },
      (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)),
    )
  }
  /** #3: the chat's prompt suffix (`lib/suffixes`), keyed by session — or by the draft until the chat exists. An
   * "every message" suffix of a session comes from its engine when that engine keeps suffixes (`watch`). */
  const suffixChat = session ?? draftKey
  const suffixes = useSuffixes((s) => s.list)
  const suffixLocal = useSuffixes((s) => s.active[suffixChat])
  const suffixAlways = useSuffixes((s) => s.always[suffixChat])
  const suffixEngine = useSuffixes((s) => s.engine)
  useEffect(() => {
    void useSuffixes.getState().watch(suffixChat)
  }, [suffixChat, suffixEngine])
  const suffix = activeSuffix(suffixes, activeFor(suffixLocal, suffixAlways))
  const [selected, setSelected] = useState(0)
  /** D15: a harness command picked from the menu that takes arguments; the next send goes to the harness verbatim. */
  const [rawCmd, setRawCmd] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  /** Writes of this draft waiting for the connection (`lib/outbox`): the box is free for the next message meanwhile. */
  const waiting = heldOf(useOutbox((s) => s.held), draftKey)
  const connection = useScope().connection
  /** The send button's eclipse: `sent` counts sends (each plays it once); `playing` keeps the button 1.4 s before Stop takes its place. */
  const [sent, setSent] = useState(0)
  const [playing, setPlaying] = useState(false)
  /** 68 §5 / 183 §4.4: a routed call the owner could not take (this send, a ⋯ setter, a stop…); the card above the
   * composer offers to take the session here, then runs it. */
  const offline = useOwnerOffline((s) => (session ? s.by[session] : undefined))
  /** 139 §9.3: the one automatic retry a `SessionDraining` refusal gets; reset by the next success. */
  const retried = useRef(false)
  /** 183 §13 row 2: the one automatic resend after a `NotOwner` refusal. */
  const ownerRetried = useRef(false)
  const { data: mesh } = useMesh()
  // 183 §12.1: a chat that runs elsewhere (owned there, or a helper spawned on a node) says where; `list_sessions` is the sidebar's warm cache.
  const { data: rows } = useQuery({ queryKey: queryKeys.sessions, queryFn: () => api.list_sessions(), enabled: canQuery1_4 && (!!session) })
  const row = session ? rows?.find((r) => r.id === session) : undefined
  const sliceKind = useSessionField(session ?? '', 'kind')
  const sliceAgent = useSessionField(session ?? '', 'agent')
  const where = sessionLocation(row, sliceAgent ?? row?.agent, mesh)
  const runsOn = where.engine ? engineLabel(where.engine, mesh?.peers) : undefined
  // 183 §5.6 / §13 row 11: a chat just created on another machine holds the next send until that machine is heard
  // from (its first event) or its row lists here; the engine forwards by id meanwhile, so this is the fallback.
  const start = useRemoteStart((s) => (session ? s.by[session] : undefined))
  // Held at most `YOUNG_MS`; the row listing here ends it (as the first event does, `dispatch`).
  const [, tick] = useState(0)
  useEffect(() => {
    if (!start || !session) return
    if (row) {
      useRemoteStart.getState().forget(session)
      return
    }
    const t = setTimeout(() => tick((n) => n + 1), Math.max(0, start.at + YOUNG_MS - Date.now()))
    return () => clearTimeout(t)
  }, [start, row, session])
  const starting = start && !row && Date.now() - start.at < YOUNG_MS ? start.machine : null
  // The new-chat draft while its `create_session` runs on the picked machine (up to the engine's replication wait).
  const pickedEngine = useDraftTarget((s) => (session ? null : s.engine))
  const creatingOn = busy && pickedEngine && pickedEngine !== mesh?.self_id ? engineLabel(pickedEngine, mesh?.peers) : null
  const voice = speech.useVoice()
  // 45 §7.2 / 89 VOICE-HOLD: the voice-note recorder (shared with the whiteboard pill, 218); the note is transcribed and sent.
  const { recording, source: noteSource, record, stop: stopRecording, dropWave: dropNoteWave } = useNoteRecorder((blob, ms) => sendNote(blob, ms))
  const [secs, setSecs] = useState(0)
  /** 89 VOICE-HOLD: what the mic gesture wants the row to show (held: dot + timer + hint; locked: Delete … Send). */
  const [stage, setStage] = useState<Stage>('idle')
  /** "‹ slide to cancel" in the text region; `MicButton` moves it with the finger. */
  const hint = useRef<HTMLSpanElement>(null)
  // 76 §0.12: one talk per daemon; when running here the talk column renders inline inside the composer
  // (the `/talk/$session` transcript composer stays read-only via `!readOnly`).
  const talkView = useTalkSession(session, !readOnly)
  const { talk: talking, here: talkHere, elsewhere: talkElsewhere, otherTitle: talkTitle } = talkView
  /** While talk runs here, default to the inline talk column; "Type" collapses it so the user can type & send. */
  const [talkTyping, setTalkTyping] = useState(false)
  useEffect(() => {
    if (!talkHere) setTalkTyping(false)
  }, [talkHere, session])
  const talkColumn = talkHere && !talkTyping
  const startTalk = () => {
    if (!caps.can('talk')) return
    const wasElsewhere = talkElsewhere
    void talk.open(api, session).then(
      (target) => {
        const act = talkOpenAction(session, target, wasElsewhere)
        if (act.kind === 'open-elsewhere') showTalk(act.session)
        else if (act.kind === 'open-chat') {
          if (onCreated) onCreated(act.session)
          else void navigate({ to: '/c/$session', params: { session: act.session } })
        }
      },
      (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)),
    )
  }
  /** 45 §7.2: where this composer's voice note waits on its way (`lib/voice-pending`): a chat's own session — every
   * composer of the chat runs and shows it alike — or, for a draft or a `deliver` host, this draft. */
  const noteKey = !deliver && session ? session : draftKey
  /** The note uploading / transcribing / failed: shown as a pending bubble; the mic waits for it. */
  const note = usePendingNotes((s) => s.by[noteKey])
  const ref = useRef<HTMLTextAreaElement>(null)
  const prevTalkTyping = useRef(false)
  useEffect(() => {
    const switched = talkHere && talkTyping && !prevTalkTyping.current
    prevTalkTyping.current = talkHere && talkTyping
    if (switched) ref.current?.focus()
  }, [talkHere, talkTyping])
  useEffect(() => {
    if (!talkHere) return
    const onStop = () => void talk.stop(api)
    window.addEventListener('theuth:talk', onStop)
    return () => window.removeEventListener('theuth:talk', onStop)
  }, [talkHere, api])
  useEffect(() => {
    if (!talkColumn || !session) return
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return
      const el = e.target
      if (el instanceof HTMLElement && (el.isContentEditable || el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement)) return
      if (el instanceof HTMLElement && el.closest('[role="dialog"], [role="alertdialog"], [role="menu"]')) return
      if (canCancelTalkOnEsc(true, talking.state)) {
        e.preventDefault()
        void api.cancel(session)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [talkColumn, session, talking.state, api])
  const dict = dictation.useDictation()
  /** Stable unique token for this mounted composer: active-composer routing and single-owner dictation binding. */
  const composerId = useRef(Symbol('composer')).current
  /** Ours is running: the store binds `active.owner` to this composer's token so no other mounted composer mirrors it. */
  const dictating = dict.active !== null && dict.active.owner === composerId
  const dictReason = dictation.reason(dict)
  // 82 §B: the pill's wave — the dictation tap's analyser (remote engine) or frames from the engine's level packets.
  const dictSource = useVoiceSource(dictating && dict.phase === 'dictating', () => tapOrLevels(dictation.tap(), dictation.onLevels))
  /** Caret to place once a dictation has landed — with the dictated `text` to land first when it could not be followed live. */
  const [pending, setPending] = useState<{ text?: string; caret: number } | null>(null)
  /** The dictation this box is following live: the caret, the span still being heard, the undo steps; `null` otherwise. */
  const [buf, setBuf] = useState<dictationBuffer.DictBuffer | null>(null)
  const bufRef = useRef(buf)
  /** The span still being heard (display coordinates), drawn muted by `HeardMirror`; `null` when none. */
  const heard = buf && dictationBuffer.volatileRange(buf)
  /** The copy of the text over the box while a span is heard, the only place it can be styled. */
  const mirror = useRef<HTMLDivElement>(null)
  /** 138 UNDO D3: text blocks whose token an undo or a chip ✕ took, waiting for a redo to bring the token back. Per draft. */
  const shelf = useRef<Shelf>(new Map())
  useEffect(() => {
    shelf.current = new Map()
  }, [draftKey])
  const { state: comm, exports } = useCommunication(session)
  // Owned private tree (51 §4.5): uploads go to its scratch root; a private draft has no root yet, so blob uploads
  // (which would land in the durable store) and voice notes (transcribed from the durable store) wait for the session.
  const privateRoot = usePrivate((s) => s.current?.root)
  const priv = session ? privateRoot !== undefined && isPrivate(session) : (draftCreate?.private ?? false)
  const noUpload = priv && !session

  const slashWord = /^\/\S*$/.test(text) ? text : null
  // D15 (b): an ACP session's menu lists the harness's commands beside theuth's, each labelled.
  const harnessMenu = useMemo<HarnessMenu | null>(
    () => (session && agent && harnessCommands?.length ? { agent, commands: harnessCommands, skills: skillIndex?.map((s) => s.name) ?? null } : null),
    [session, agent, harnessCommands, skillIndex],
  )
  // 216: running plugins' `/<plugin>[:<cmd>]` close the menu and count as commands.
  const pluginCommands = usePluginCommands()
  const slashItems = useMemo(() => (slashWord === null ? [] : slashMenu(slashWord, harnessMenu, pluginCommands)), [slashWord, harnessMenu, pluginCommands])
  const [slashDismissed, setSlashDismissed] = useState<string | null>(null)
  useEffect(() => {
    if (slashWord === null) setSlashDismissed(null)
  }, [slashWord])
  const slash = slashItems.length > 0 && slashDismissed !== slashWord
  const held = pastes.size > 0
  /** The attach picker (66 §7.1): `'menu'` from `+`/`theuth:attach-open`, `'at'` from the `@` trigger (§7.8). */
  const [picking, setPicking] = useState<'menu' | 'at' | null>(null)
  const [menu, setMenu] = useState(false)
  /** #3: the `+` menu's suffix steps — `'list'` the saved suffixes, a suffix its scope question; `null` the menu. */
  const [suffixStep, setSuffixStep] = useState<'list' | Suffix | null>(null)
  /** The `+` menu's Skills step (`SkillPicker`). */
  const [skillStep, setSkillStep] = useState(false)
  /** The `+` menu's Terminal step (`TerminalAttachMenu`). */
  const [terminalStep, setTerminalStep] = useState(false)
  /** 232 §10: the `+` menu's Environments step (`EnvironmentsPanel` inside the `+` popover). */
  const [envStep, setEnvStep] = useState(false)
  const [envDialog, setEnvDialog] = useState<EnvironmentsDialogAction | null>(null)
  const userTerminals = useUserTerminals((s) => s.terminals)
  const box = useRef<HTMLDivElement>(null)
  const qc = useQueryClient()
  const notes = useNotes()
  const newNote = useMutation({
    mutationFn: () => createNote(api, qc, notes.data ?? []),
    onSuccess: (n) => addRef(toRef({ kind: 'note', doc: n })),
    onError: (e) => toast.error(e.message),
  })

  // Inside a Trellis tile/pane (`tileHost`), bind to that leaf so floating/embedded composers (`session === null`,
  // e.g. terminal/whiteboard/task-graph/note composers) belong to their own pane instead of matching every pane.
  const effectivePane = pane !== undefined ? pane : (tileHost ?? session)
  const paneActive = usePanes((s) => {
    if (effectivePane === null) return true
    const active = activePaneOf(s)
    return active === null || active === effectivePane
  })

  /** COMPOSER-FOCUS (2026-10-07): the caret comes back after a send on desktop so Esc (`keys.stop`) cancels the turn;
   * never on touch, never away from a dialog or another input (`lib/composer-focus`). */
  const refocus = () => {
    if (autoFocus && shouldRefocus(document.activeElement, box.current, touch())) ref.current?.focus()
  }
  // A new chat's send navigates to `/c/$session`, whose composer mounts fresh: it takes the caret like the one that sent.
  // Keyed on `paneActive`, not mount: the route's `usePanes.show(session)` runs after this child's effects, so on mount
  // this pane is not the active one yet. The guard keeps a click into another input or a dialog where it is.
  useEffect(() => {
    if (autoFocus && paneActive) refocus()
  }, [autoFocus, paneActive])

  // Dictation (54 §7): Ctrl+D / the Mic button toggles; we own the caret. The local daemon owns the mic; on a
  // relay-linked engine this browser's mic streams to it instead (§4.5). Both voice buttons stay while a turn
  // runs — a note or dictated text queues as a steer through `submit()`, exactly like a typed one.
  const canDictate = voice && !priv && !readOnly
  const dictate = () => {
    if (!canDictate) return
    const cur = dictation.current()
    if (cur.active?.owner === composerId) {
      // Starting/stopping: the press is swallowed; there is no id to stop yet, or a stop is already in flight.
      if (cur.phase === 'dictating') void dictation.stop(api)
      return
    }
    const why = dictation.reason(cur)
    if (why) {
      toast(why)
      return
    }
    const ta = ref.current
    const at = ta?.selectionStart ?? text.length
    const b = dictationBuffer.begin(text, at, ta?.selectionEnd ?? at)
    bufRef.current = b
    setBuf(b)
    void dictation.start(
      api,
      text.slice(0, at),
      text.slice(at),
      useEngines.getState().active !== LOCAL || isIos(),
      false,
      dictationCommands(harnessCommands),
      composerId,
    )
  }
  const dictateRef = useRef(dictate)
  dictateRef.current = dictate
  const live = dictating && dict.phase === 'dictating'
  useEffect(() => {
    if (!live) return
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.preventDefault() // this Esc is spent (the talk view's Esc-to-leave checks it)
      void dictation.discard(api)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [live, api])
  /** 153 §6.1: the dictation whose words are in the box, until the next send reports it (`''`/null = nothing to report). */
  const lastDictation = useRef<string | null>(null)
  /** 153 §7.4 "send it": the landed value to send once the box says it; `null` otherwise. */
  const [autoSend, setAutoSend] = useState<string | null>(null)
  /** How `autoSend` goes out: Send/Steer pressed while dictating (`sendAfterDictate`), or spoken "send it" (a press). */
  const autoGesture = useRef<'press' | 'interrupt'>('press')
  /** Pending send gesture triggered by pressing Send/Steer while dictating; consumed on dictation finish. */
  const sendAfterDictate = useRef<'press' | 'interrupt' | null>(null)
  /** This pane's identity for `correction` → the suggestion card lands under the pane that sent (§6.3 step 4). */
  const me = useRef({})
  const suggestion = dictation.useSuggestion()
  useEffect(
    () =>
      dictation.onFinish(({ value, caret, id, send, takenOver }, owner) => {
        if (owner !== composerId) return
        // Taken before the box is written: `replayInto`'s input events render synchronously, and that render's
        // idle-phase effect clears `sendAfterDictate`.
        const pressed = sendAfterDictate.current
        sendAfterDictate.current = null
        const b = bufRef.current
        if (b) {
          // Esc hands back an empty id (§6.1 reports nothing for a discard).
          const f = dictationBuffer.end(b, id === '')
          bufRef.current = null
          setBuf(null)
          value = f.value
          caret = f.sel.end
          if (takenOver) {
            writeRef.current(value)
          } else {
            // One native undo step per landed utterance and per edit, replayed from the box before the dictation.
            const ta = ref.current
            if (!ta || (touch() && document.activeElement !== ta) || !dictationBuffer.replayInto(ta, f.origin, f.steps)) writeRef.current(value)
            setPending({ caret })
          }
        } else if (takenOver) {
          writeRef.current(value)
        } else setPending({ text: value, caret })
        lastDictation.current = id || null
        if (!takenOver && (send || pressed)) {
          autoGesture.current = pressed ?? 'press'
          setAutoSend(value)
        }
      }),
    [],
  )
  /** The box says `v` as a plain store write (no undo step). */
  const write = (v: string) => {
    setText(v)
    reconcileHeld(v)
  }
  const writeRef = useRef(write)
  writeRef.current = write
  /** Make `b` the dictation's state and the box's text. */
  const putBuf = (b: dictationBuffer.DictBuffer) => {
    bufRef.current = b
    setBuf(b)
    write(dictationBuffer.display(b))
  }
  const putBufRef = useRef(putBuf)
  putBufRef.current = putBuf
  // Each utterance as the engine sends it: partials restyle the span at its anchor, a final lands it as plain text.
  useEffect(
    () =>
      dictation.onText((utt, u, owner) => {
        const b = bufRef.current
        if (owner !== composerId || !b) return
        const raw = dictation.shown(u)
        putBufRef.current(u.final ? dictationBuffer.final(b, utt, raw) : dictationBuffer.partial(b, utt, raw))
      }),
    [composerId],
  )
  // The buffer owns the caret while it follows: React's value write moves the DOM caret to the end, put it back.
  useLayoutEffect(() => {
    const ta = ref.current
    if (!buf || !ta || ta.value !== dictationBuffer.display(buf)) return
    if (ta.selectionStart !== buf.sel.start || ta.selectionEnd !== buf.sel.end) ta.setSelectionRange(buf.sel.start, buf.sel.end)
    if (mirror.current) mirror.current.scrollTop = ta.scrollTop
  }, [buf, text])
  // The span still being heard is not the user's to edit: cancel what would touch it; ⌘Z walks the dictation's steps.
  useEffect(() => {
    const ta = ref.current
    if (!dictating || !ta) return
    const onBefore = (e: InputEvent) => {
      const b = bufRef.current
      if (!b) return
      if (e.inputType === 'historyUndo' || e.inputType === 'historyRedo') {
        e.preventDefault()
        putBufRef.current(e.inputType === 'historyUndo' ? dictationBuffer.undo(b) : dictationBuffer.redo(b))
      } else if (dictationBuffer.locked(b, ta.selectionStart, ta.selectionEnd, e.inputType)) e.preventDefault()
    }
    ta.addEventListener('beforeinput', onBefore)
    return () => ta.removeEventListener('beforeinput', onBefore)
  }, [dictating])
  // macOS Edit menu intercepts ⌘Z / ⇧⌘Z before onKeyDown: route dictation-buffer undo/redo here.
  useEffect(() => {
    const onMenuEdit = (event: Event) => {
      if (event.defaultPrevented) return
      const action = (event as CustomEvent<string>).detail
      if (action !== 'undo' && action !== 'redo') return
      const b = bufRef.current
      if (!b || document.activeElement !== ref.current) return
      event.preventDefault()
      putBufRef.current(action === 'redo' ? dictationBuffer.redo(b) : dictationBuffer.undo(b))
    }
    window.addEventListener(MENU_EDIT_EVENT, onMenuEdit)
    return () => window.removeEventListener(MENU_EDIT_EVENT, onMenuEdit)
  }, [])
  // The landed text goes out once it is the box's text: Send/Steer pressed while dictating, or the spoken "send it" —
  // the same path as ⏎ / ⌘↩ (`gesture`; an empty box sends nothing), exactly once.
  useEffect(() => {
    const r = spokenSend(autoSend, text)
    if (!r.fire) return
    setAutoSend(r.auto)
    gesture(autoGesture.current)
  })
  // Idle again (finished, discarded, or `start` failed) → drop local buffer/auto-send state. `start` binds
  // `active.owner = composerId` synchronously, so the render batch that begins dictation already has `dictating === true`.
  useEffect(() => {
    if (!dictating) {
      sendAfterDictate.current = null
      bufRef.current = null
      setBuf(null)
    }
  }, [dictating])
  /** The chips `next` still carries, through the shelf (138 UNDO D3): a text block whose token left waits there for a redo. */
  const reconcileHeld = (next: string) =>
    setPastes((held) => {
      const r = reconcileShelved(next, held, shelf.current)
      shelf.current = r.shelf
      return r.pastes
    })
  /** Keys taken on the shelf: a new chip never reuses one, or a redo would hand its token the newer block. */
  const floor = () => Math.max(0, ...shelf.current.keys())
  /**
   * Make the box say `next` as one undo step (138 UNDO): the editing command's `input` runs `onChange`, so the store
   * follows. The plain store write instead (not undoable) when the box cannot take it — unmounted, read-only, the
   * command refused — or, under a finger, when it is not focused: focusing to edit would pop the keyboard for a chip ✕.
   * `caret` overrides the command's (after the change) once React has rendered.
   */
  const edit = (next: string, caret?: number) => {
    const ta = ref.current
    if (!ta || (touch() && document.activeElement !== ta) || !applyText(ta, next)) {
      setText(next)
      reconcileHeld(next)
    }
    if (caret !== undefined) setPending({ caret })
  }
  useEffect(() => {
    const ta = ref.current
    if (pending === null || !ta) return
    // The dictation lands once the box is back: one undo step, so ⌘Z takes the dictated words (the steps from
    // before the dictation did not survive the remount).
    if (pending.text !== undefined && !applyText(ta, pending.text)) {
      setText(pending.text)
      reconcileHeld(pending.text)
    }
    ta.setSelectionRange(pending.caret, pending.caret)
    ta.focus()
    setPending(null)
  }, [pending, dictating])

  const addFiles = (paths: string[], dims?: [number, number]) => {
    setPastes((h) => paths.reduce((held, path) => attach(path, dims?.[0] ?? 0, dims?.[1] ?? 0, held, floor()), h))
    if (broadcast) return
    const id = model ?? (session ? defaultModel : (useDrafts.getState().pick.model ?? defaultModel))
    const info = models?.find((m) => m.id === id)
    if (info && !info.image && paths.some((p) => IMAGE.test(p)))
      toast.warning(
        visionModel
          ? `${info.name} does not accept images; ${visionModel.id} will inspect them`
          : `${info.name} does not accept images; they will be omitted unless a vision fallback is set (/vision)`,
      )
  }

  /** A queued steer taken back (chip click, the withdraw key): its text in the box, its files held again (171F4). */
  const editQueued = (next: string, files: string[]) => {
    edit(next)
    if (files.length) addFiles(files)
  }

  /** 66 §7.6: attach a reference; its chip stands above the box until send expands it to the marker line. */
  const addRef = (ref: AttachRef) => setPastes((held) => attachRef(ref, held, floor()))
  const addRefRef = useRef(addRef)
  addRefRef.current = addRef
  const routingRef = useRef({ effectivePane, session, autoFocus, canDictate })
  routingRef.current = { effectivePane, session, autoFocus, canDictate }
  // Single-target routing for `theuth:dictate`, `theuth:focus-composer`, `theuth:attach`, and `theuth:attach-open`:
  // only the focused / active-pane composer receives global composer events, never every mounted composer.
  useLayoutEffect(
    () =>
      registerComposer({
        id: composerId,
        getBox: () => box.current,
        getPane: () => routingRef.current.effectivePane,
        getSession: () => routingRef.current.session,
        canAutoFocus: () => routingRef.current.autoFocus,
        canDictate: () => routingRef.current.canDictate,
        isDictating: () => dictation.current().active?.owner === composerId,
        onDictate: () => dictateRef.current(),
        onFocus: () => ref.current?.focus(),
        onAttach: (d) => addRefRef.current(d.ref),
        onAttachOpen: () => setPicking('menu'),
      }),
    [composerId],
  )
  /** The `@word` under the caret while the picker is in quiet mode (§7.8). */
  const [atWord, setAtWord] = useState<{ start: number; word: string } | null>(null)
  /** The `@` the user dismissed (Esc, no results): it stays as typed and does not reopen until edited past. */
  const atDismissed = useRef<number | null>(null)
  /** The `$word` or `&word` under the caret while the inline skill/prompt picker is open. */
  const [inlineWord, setInlineWord] = useState<InlineTrigger | null>(null)
  /** The `$`/`&` trigger the user dismissed with Esc: stays literal until the caret moves past it. */
  const inlineDismissed = useRef<{ kind: '$' | '&'; start: number } | null>(null)
  /** Guard against re-triggering on our own programmatic inline edit. */
  const suppressTrigger = useRef(false)
  useEffect(() => {
    setInlineWord(null)
    inlineDismissed.current = null
  }, [draftKey])
  const inlineItems = useMemo<InlinePickerItem[]>(() => {
    if (!inlineWord || picking !== null) return []
    if (inlineWord.kind === '$') {
      if (!canUseSkills) return []
      return filterSkillTriggers(skillIndex ?? [], inlineWord.word).map((s) => ({
        id: s.name,
        label: s.name,
        detail: s.description || undefined,
        icon: Sparkles,
        checked: skills.includes(s.name),
      }))
    }
    return filterPromptTriggers(suffixes, inlineWord.word).map((p) => ({
      id: p.id,
      label: p.name,
      detail: p.text.trim() || undefined,
      icon: MessageSquarePlus,
    }))
  }, [inlineWord, picking, canUseSkills, skillIndex, skills, suffixes])
  const inlineOpen = inlineWord !== null && picking === null && inlineItems.length > 0
  /** Text changed: open the picker on a fresh `@`, `$`, or `&` word, keep its query in step, close when the word ends.
   * Returns whether any quiet picker (`@`, `$`, `&`, or menu attach) is active on this keystroke so `pathChanged`
   * runs with up-to-date state (e.g. `$HOME/` clears `$` before PATH-AC checks the same keystroke). */
  const changed = (next: string, caret: number): boolean => {
    const t = atTrigger(next, caret)
    const atActive = t !== null && atDismissed.current !== t.start
    if (!t) {
      atDismissed.current = null
      setAtWord(null)
      if (picking === 'at') setPicking(null)
    } else if (atDismissed.current !== t.start) {
      setAtWord(t)
      if (picking === null) setPicking('at')
    }
    const it = !atActive && picking !== 'menu' ? inlineTrigger(next, caret) : null
    const inlineActive = it !== null && !(inlineDismissed.current?.kind === it.kind && inlineDismissed.current.start === it.start)
    if (!it) {
      inlineDismissed.current = null
      setInlineWord(null)
    } else if (inlineActive) {
      setInlineWord(it)
    }
    return atActive || inlineActive || picking === 'menu'
  }
  const dismissAt = () => {
    if (atWord) atDismissed.current = atWord.start
    setPicking(null)
    setAtWord(null)
  }
  const dismissInline = () => {
    if (inlineWord) inlineDismissed.current = { kind: inlineWord.kind, start: inlineWord.start }
    setInlineWord(null)
  }
  /** The picker's result: chips for every picked reference, the `@word` gone (§7.8), focus back in the box (§7.7). */
  const picked = (refs: AttachRef[]) => {
    setPastes((h) => refs.reduce((held, r) => attachRef(r, held, floor()), h))
    ref.current?.focus()
    if (picking === 'at' && atWord) edit(stripAt(text, atWord.start, atWord.word), atWord.start)
    setPicking(null)
    setAtWord(null)
  }
  /** `@` task/item pick: replace `@word` with its human key (e.g. `T-412 `) so it renders as a link and reaches the engine. */
  const mentionKey = (key: string) => {
    ref.current?.focus()
    if (picking === 'at' && atWord) {
      const next = replaceAtWithText(text, atWord.start, atWord.word, key)
      suppressTrigger.current = true
      try {
        edit(next.text, next.caret)
      } finally {
        suppressTrigger.current = false
      }
    }
    setPicking(null)
    setAtWord(null)
  }
  /** `$` pick: strip the token and park the canonical skill; `&` pick: expand prompt text inline at the caret. */
  const pickInline = (id: string) => {
    if (!inlineWord) return
    const trigger = inlineWord
    setInlineWord(null)
    inlineDismissed.current = null
    if (trigger.kind === '$') {
      const stripped = stripTrigger(text, trigger.start, trigger.word)
      suppressTrigger.current = true
      try {
        edit(stripped, trigger.start)
      } finally {
        suppressTrigger.current = false
      }
      pickSkill(id, stripped)
      return
    }
    const prompt = suffixes.find((p) => p.id === id)
    if (!prompt) return
    const next = insertExpansion(text, trigger.start, trigger.word, prompt.text)
    suppressTrigger.current = true
    try {
      edit(next.text, next.caret)
    } finally {
      suppressTrigger.current = false
    }
  }

  // PATH-AC: `path` is the open list; `pathAsk` the debounced request behind it. The engine running the session
  // lists (`path_complete`), so a remote session completes on its own machine; a failure or empty listing shows nothing.
  const [path, setPath] = useState<PathPopup | null>(null)
  const [pathAsk, setPathAsk] = useState<{ text: string; caret: number; now: boolean } | null>(null)
  /** The token start the user closed with Esc: it stays as typed until edited past. */
  const pathDismissed = useRef<number | null>(null)
  /** The listing engine is Windows (its last reply), so `C:\` triggers too. */
  const pathWindows = useRef(false)
  const pathSeq = useRef(0)
  const isMobile = useIsMobile()
  const composerCollapsed = useTalkSettings((s) => s.composerCollapsed)
  const setComposerCollapsed = useTalkSettings((s) => s.setComposerCollapsed)
  const canCollapseTalk = isTalkCollapsible(isMobile)
  const talkCollapsed = talkColumn && canCollapseTalk && composerCollapsed
  // 183 R1: a narrow desktop pane (a split, a popout) gets the short placeholder by the box's own width, not the window's.
  const narrow = useNarrow(box, NARROW_BOX_PX)
  // The bar's fit: the box's content width is the bar's (`contentRect` leaves out the box's padding).
  const barTight = useNarrow(box, BAR_TIGHT_PX)
  // The box's top row (`13%  ~$44`): an existing session only, never the new-chat draft or a HUD composer.
  const meta = useComposerMeta(!resolveSession && session ? session : null)
  // The row counts toward the box: the text's max height gives up its 16 px, so a full box is no taller than before.
  const textMax = meta ? (touch() ? 'max-h-[144px]' : 'max-h-[184px]') : touch() ? 'max-h-[160px]' : 'max-h-[200px]'
  const pathChanged = (next: string, caret: number, quietActive = false) => {
    const t = pathTrigger(next, caret, pathWindows.current)
    const slashNow = /^\/\S*$/.test(next) && slashMenu(next, harnessMenu, pluginCommands).length > 0
    if (!t || slashNow || quietActive) {
      pathDismissed.current = null
      setPath(null)
      setPathAsk(null)
      return
    }
    if (pathDismissed.current === t.start) return
    setPathAsk({ text: next, caret, now: false })
  }
  useEffect(() => {
    if (!pathAsk) return
    const seq = ++pathSeq.current
    const run = async () => {
      const t = pathTrigger(pathAsk.text, pathAsk.caret, pathWindows.current)
      if (!t) return
      const cursor = new TextEncoder().encode(pathAsk.text.slice(0, pathAsk.caret)).length
      const r = await api.path_complete(session, pathAsk.text, cursor).catch(() => null)
      if (seq !== pathSeq.current) return
      pathWindows.current = r?.platform === 'windows'
      setPath(r && r.candidates.length > 0 ? { start: t.start, end: t.end, items: r.candidates, truncated: r.truncated, selected: 0 } : null)
    }
    if (pathAsk.now) {
      void run()
      return
    }
    const timer = setTimeout(run, PATH_DEBOUNCE_MS)
    return () => clearTimeout(timer)
  }, [pathAsk, session, api])
  /** Accept row `i`: only the remainder past the typed prefix lands; a directory keeps completing. */
  const pickPath = (i: number) => {
    if (!path) return
    const item = path.items[i]
    if (!item) return
    const next = acceptPath(text, path, item)
    edit(next.text, next.caret)
    setPath(null)
    setPathAsk(item.is_dir ? { text: next.text, caret: next.caret, now: true } : null)
  }
  /** The list is for the draft as it stands: a send or a recall (programmatic text) leaves no stale rows. */
  const pathOpen = path !== null && picking === null && !inlineOpen && pathTrigger(text, path.end, pathWindows.current)?.start === path.start
  const slashOpen = !talkColumn && slash && picking === null && !inlineOpen
  const pathShown = !talkColumn && path !== null && pathOpen
  useEffect(() => {
    if (!slashOpen && !pathShown) return
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target
      if (target instanceof Node && box.current?.contains(target)) return
      if (slashOpen && slashWord !== null) setSlashDismissed(slashWord)
      if (pathShown && path) {
        pathDismissed.current = path.start
        setPath(null)
        setPathAsk(null)
      }
    }
    document.addEventListener('pointerdown', onPointerDown)
    return () => document.removeEventListener('pointerdown', onPointerDown)
  }, [slashOpen, pathShown, slashWord, path])

  // One file through `put_attachment` (31 §9), or `put_session_attachment` for a private tree, and an image's size read
  // alongside. The landed bytes seed the thumbnail cache, so the held strip shows them without fetching them back.
  const sendFile = useRef<(file: Blob) => Promise<Uploaded>>(null!)
  sendFile.current = async (file) => {
    const owner = priv && session ? session : undefined
    const size =
      file.type.startsWith('image/') && file.type !== 'image/svg+xml'
        ? createImageBitmap(file).then(
            (b): [number, number] => {
              const dims: [number, number] = [b.width, b.height]
              b.close()
              return dims
            },
            () => undefined,
          )
        : undefined
    const [path, dims] = await Promise.all([putAttachment(api, file, extFor(file), owner), size])
    seedFile(path, file, owner)
    return { path, dims }
  }
  const landed = useRef<(u: Uploaded) => void>(null!)
  landed.current = (u) => addFiles([u.path], u.dims)
  // Each file holds a tile in the strip from the moment it is chosen (`uploads.ts`); Send waits while any is uploading.
  const [uploads, uploader] = useUploads(
    (f) => sendFile.current(f),
    (u) => landed.current(u),
  )
  useEffect(() => () => uploader.clear(), [uploader])
  const uploading = uploadWait(uploads)
  const addBlobs = (blobs: (File | Blob)[]) => {
    if (blobs.length === 0) return
    if (noUpload) {
      toast.error('Send the first message of a private session before attaching files')
      return
    }
    uploader.start(blobs)
  }

  // 66 §7.8 & 249 §9.5: a dragged row (`application/x-theuth-attach`) attaches; a bare dropped front-page link resolves
  // and attaches; anything else is files. OS drops arrive here as `File`s and upload like the browser's (BLOCKNOTE-DRAG
  // turned off Tauri's path-reporting drop hook, which also swallowed every in-page HTML5 drop in WKWebView); host paths
  // still come from the Attach dialog.
  const onDrop = (e: DragEvent) => {
    e.preventDefault()
    const rawRef = e.dataTransfer.getData(DRAG_TYPE)
    if (rawRef) {
      const parsedRef = droppedRef(e.dataTransfer)
      if (parsedRef) {
        addRef(parsedRef)
      } else {
        toast.error('Could not read the dropped item')
      }
      return
    }
    const plainDrop = (e.dataTransfer.getData('text/uri-list') || e.dataTransfer.getData('text/plain') || '').trim()
    if (plainDrop && !/\s/.test(plainDrop) && parseFrontpageLink(plainDrop)) {
      const rpcClient = useConnection.getState().client
      void resolveFrontpagePasteLink(plainDrop, rpcClient).then((resolved) => {
        if (resolved) addRefRef.current(resolved)
      })
      return
    }
    addBlobs([...e.dataTransfer.files])
  }

  const onPaste = async (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const files = pastedFiles(e.clipboardData)
    if (files.length > 0) {
      e.preventDefault()
      addBlobs(files)
      return
    }
    const plain = e.clipboardData.getData('text/plain')
    const trimmedPlain = plain.trim()
    // 249 §9.5: when a plain-text paste is strictly one front-page link (`theuth://decks/…` or `/decks/…`),
    // resolve its title via `frontpage_get` and attach it as a chip; if it does not resolve, keep it as text.
    if (trimmedPlain && !/\s/.test(trimmedPlain) && parseFrontpageLink(trimmedPlain)) {
      e.preventDefault()
      const { selectionStart: a, selectionEnd: b } = e.currentTarget
      const snapshot = text
      const rpcClient = useConnection.getState().client
      const resolved = await resolveFrontpagePasteLink(trimmedPlain, rpcClient)
      if (resolved) {
        addRefRef.current(resolved)
        return
      }
      const currentText = (useDrafts.getState().by[draftKey] ?? EMPTY).text
      if (currentText === snapshot) {
        edit(snapshot.slice(0, a) + plain + snapshot.slice(b), a + plain.length)
      } else {
        edit(currentText + plain, currentText.length + plain.length)
      }
      return
    }
    // 165: a rich paste with links becomes markdown; anything else is the plain text, as before.
    const pasted = pasteText({ html: e.clipboardData.getData('text/html'), plain })
    if (!pasted) return
    e.preventDefault()
    // The block is held before the edit: the edit's `onChange` reconciles against the store, which must already have it.
    const { selectionStart: a, selectionEnd: b } = e.currentTarget
    const held = tokenize(pasted, pastes, floor())
    if (held.pastes !== pastes) setPastes(held.pastes)
    edit(text.slice(0, a) + held.text + text.slice(b), a + held.text.length)
  }

  const reset = () => {
    setText('')
    setPastes(none())
    shelf.current = new Map()
    setSelected(0)
    setInlineWord(null)
    inlineDismissed.current = null
  }

  const ctx: Ctx = {
    api,
    session,
    parent,
    navigate,
    async reload() {
      if (session)
        useSessions
          .getState()
          .loadHistory(session, await api.load_session(session, null, 60), 'replace')
    },
  }

  /** Send `spoken` (a `[voice note …]` line) or the textarea; a voice send enters voice mode, a typed one leaves it (45 §7.2).
   * `typed`: a "Next:" pick — sent as a typed plain message, beside the box: the draft (text, held pastes, parked
   * skills, an unsent retry) stays as it is, and a failed pick is a toast, not the unsent banner.
   * `interject` (⌘/Ctrl+Enter) mid-turn: cancel the turn, then queue; the queued message starts the next turn now.
   * The box keeps its text until the engine acks (70 SEND-NEVER-LOSES): a failure leaves it flagged `unsent` with the
   * banner, and the retry (Retry, or Enter again) reuses the client input id so the engine never takes it twice. */
  const submit = async (spoken?: string, interject = false, typed?: string) => {
    const pick = typed !== undefined
    const line = spoken ?? typed ?? text.trim()
    /** What leaves the box with this send, and what a failure puts back: a voice note parks its words there. */
    const sentText = spoken ?? text
    const timed = <T,>(p: Promise<T>) => deadline(connection, p, SEND_TIMEOUT_MS, () => new SendTimeout())
    if ((!line && !skills.length && !held && !carries) || busy || starting || uploading) return
    // 153 §6.1: the typed box after a dictation is what was actually sent — the engine learns single-word edits from it.
    if (spoken === undefined && typed === undefined && lastDictation.current) dictation.correction(api, lastDictation.current, line, me.current)
    lastDictation.current = null
    setBusy(true)
    // Something is sent: the last turn's "Next:" suggestions are spent (typing alone keeps them).
    if (session) useSessions.getState().dismissSuggestions(session)
    setSent((n) => n + 1)
    if (!matchMedia('(prefers-reduced-motion: reduce)').matches) {
      setPlaying(true)
      setTimeout(() => setPlaying(false), 1400)
    }
    const mode = (id: string) => speech.setVoiceMode(id, spoken !== undefined)
    const clientId = (!pick && unsent) || crypto.randomUUID()
    /** The session the input went to (a new chat's once created), and how — for the rollback in `catch`. */
    let target: string | null = session
    let steered = false
    let body = ''
    /** 183 §5.6: a new chat's first message went to another machine (`sendFirstElsewhere` took the user back on failure). */
    let elsewhere = false
    let spendDraft: () => void = () => {}
    /** This send waited for the connection (`lib/outbox`): its row is already shown and the box already free. */
    let waited = false
    let shown = false
    try {
      // D15: a harness command picked from the menu with its arguments typed after it — the harness's, sent as typed.
      if (!pick && session && rawCmd && (line === rawCmd || line.startsWith(`${rawCmd} `))) {
        reset()
        setRawCmd(null)
        await sendRaw(api, session, line)
        return
      }
      if (!pick) setRawCmd(null)
      if (!pick && line.startsWith('/skill:')) {
        const [name = '', ...words] = line.slice('/skill:'.length).trim().split(/\s+/)
        if (!name) throw new Error('usage: /skill:<name>')
        // The words stay in the box: `reset()` then `setText` when this composer stays mounted; a new chat's
        // composer reads them from `drafts` as it mounts.
        await draftSkill(api, navigate, session, name, words.join(' '), suffixChat)
        reset()
        if (session) setText(words.join(' '))
        return
      }
      if (!pick && isCommand(line, skillIndex?.map((s) => s.name) ?? null, pluginCommands)) {
        await run(line, ctx)
        reset()
        return
      }
      // Parked skills: the server builds one input from their `<skill>` bodies and these words — the pinned document
      // leading and the prompt suffix closing them, as a plain send's body — and the `once` suffix is spent with it
      // (`sendParked`). `TurnStarted` (idle) or `InputQueued` (running) echoes it as the skill card, so nothing is
      // marked sent here. The attached files ride on the same input, as a plain send's do; the box (words and files)
      // clears once the engine took it, and a failure leaves it for a retry.
      if (!pick && session && skills.length) {
        const { text: words, files } = expand(line, pastes)
        mode(session)
        requestFollowBottom(session)
        if (running && interject) await api.cancel(session, null, 'input')
        await sendParked(api, session, pinned ? compose([pinned], words) : words, suffixChat, files)
        reset()
        return
      }
      const expanded = expand(line, pick ? EMPTY.pastes : pastes)
      // 59 §7.3: the pinned document leads every message, so its id survives compaction.
      // #3: the chat's prompt suffix closes every typed or spoken message and a skill send (never a command).
      body = withSuffix(pinned ? compose([pinned], expanded.text) : expanded.text, suffix?.text)
      const { files } = expanded
      const { markSent, applyEvents, loadHistory } = useSessions.getState()
      // 66 §7.6: recents are recorded on send, not on pick.
      const sent = [...pastes.values()].flatMap((p) => (p.kind === 'ref' ? [p.ref] : []))
      if (sent.length > 0) saveRecents(active, pushRecents(loadRecents(active), sent))
      // A voice note has no text in the box: park the line there so a failure has something to restore.
      if (!pick) {
        if (spoken && !text) setText(spoken)
        useDrafts.getState().sending(draftKey, clientId)
      }
      // The connection is down: this send waits for it (the failed send of 70, generalised from "retry by hand" to
      // "goes by itself, in order"). The row shows at once, the box frees for the next message, `busy` lets go.
      const queued = !deliver && !resolveSession ? hold(connection, { key: draftKey, text: line }) : null
      if (queued) {
        waited = true
        if (session) {
          requestFollowBottom(session)
          // A turn is running: the chip, as `steer` shows it (the engine's `InputInjected` removes it).
          if (running) {
            steered = true
            applyEvents([{ type: 'InputQueued', session, id: clientId, text: body, defer: false, files }])
          } else markSent(session, body, files)
          mode(session)
          shown = true
        }
        if (!pick) useDrafts.getState().acked(draftKey, sentText)
        setBusy(false)
        await queued.ready
      }
      if (deliver) {
        requestFollowBottom(session)
        if (session && running && interject) await api.cancel(session, null, 'input')
        target = await deliver({ text: body, files, clientId })
        if (target && target !== session) requestFollowBottom(target)
      } else if (session && running) {
        steered = true
        requestFollowBottom(session)
        // 171F4 N7: the chip and then the `you` row show the attached files at once (the engine's echo has none).
        if (!shown) applyEvents([{ type: 'InputQueued', session, id: clientId, text: body, defer: false, files }])
        mode(session)
        // Cancel first: its epoch bump would stale a steer admitted before it (todo auto-continue).
        if (interject) await api.cancel(session, null, 'input')
        await timed(api.steer(session, body, clientId, files))
      } else if (session) {
        requestFollowBottom(session)
        if (!shown) markSent(session, body, files)
        mode(session)
        await timed(api.send_input(session, body, files, null, clientId))
      } else if (resolveSession) {
        // 128 R6: the HUD's composer — the first send goes to an existing session named on demand (theuth's desk), not a new one.
        const id = await resolveSession()
        target = id
        requestFollowBottom(id)
        markSent(id, body, files)
        mode(id)
        await timed(api.send_input(id, body, files, null, clientId))
      } else {
        const draftHarness = isHarnessSession(draftCreate?.harness)
          ? draftCreate!.harness!.trim()
          : isHarnessSession(useDrafts.getState().settings.create?.harness)
            ? useDrafts.getState().settings.create!.harness!.trim()
            : null
        const draftMemory = draftCreate
          ? draftCreate.private && draftCreate.memory === 'log'
            ? 'epochs'
            : draftCreate.memory
          : useDrafts.getState().settings.create?.memory
        const liveClient = client ?? connection.getState().client
        if (!draftHarness && draftCreate?.private && (!liveClient || !supports(liveClient.discovery, privateRequirements))) throw new UnsupportedCapability('private sessions')
        if (!draftHarness && draftMemory === 'endless' && (!liveClient || !supports(liveClient.discovery, endlessRequirements))) throw new UnsupportedCapability('fractal context')
        if (!draftHarness && !draftCreate?.private && draftMemory === 'log' && (!liveClient || !supports(liveClient.discovery, logRequirements))) throw new UnsupportedCapability('log mode')
        if (!draftHarness && draftCreate?.private && !usePrivate.getState().acknowledged)
          throw new Error('Acknowledge the private session notice first')
        if (draftCreate?.needsMeshChoice)
          throw new Error('Choose a mesh (or "This device only") before sending')
        if (draftCreate?.waitingReason)
          throw new Error(draftCreate.waitingReason)
        // A switch or explicit mode needs `create_session` with the pick in it; `openDraftSession` takes a bare pick there too, else `new_session()`.
        // 183 §5.6: on another machine the chat opens at once with the message pending, and a failure comes back to this
        // draft with the text (a split pane's draft leaf via `onUncreated`).
        await sendFirst({
          api,
          options: draftCreate && (draftCreate.private || draftCreate.project || draftCreate.memory !== undefined || draftCreate.harness || draftCreate.environments !== undefined || draftCreate.meshId !== undefined || (draftCreate.profiles != null && draftCreate.profiles.length > 0)) ? createOptions(draftCreate, useDrafts.getState().pick) : null,
          input: clientId,
          deferSpend: true,
          machine: (engine) => (engine !== mesh?.self_id ? engineLabel(engine, mesh?.peers) : null),
          created: async (id, open, pick, spend) => {
            target = id
            spendDraft = spend
            if (open?.retention === 'private') usePrivate.getState().open(open)
            if (sessionTitle) await api.rename_session(id, sessionTitle)
            // Seed before sending: a fast failure can finish before the RPC reply.
            loadHistory(
              id,
              draftHarness
                ? { ...FRESH, agent: draftHarness, harness_model: pick.model ?? null }
                : { ...FRESH, model: pick.model ?? defaultModel ?? '', effort: pick.effort ?? defaultEffort ?? null },
              'replace',
            )
            requestFollowBottom(id)
            markSent(id, body, files)
            mode(id)
          },
          send: (id) => timed(api.send_input(id, body, files, null, clientId)),
          ...(!onCreated
            ? {
                open: async (id: string) => {
                  elsewhere = true
                  await navigate({ to: '/c/$session', params: { session: id } })
                },
                back: () => navigate({ to: '/new' }),
              }
            : onUncreated
              ? {
                  open: async (id: string) => {
                    elsewhere = true
                    onCreated(id)
                  },
                  back: async (id: string) => onUncreated(id),
                }
              : {}),
        })
      }
      if (!pick && !waited) useDrafts.getState().acked(draftKey, sentText)
      // #3: a "this message" suffix is spent; an "every message" one follows a new chat onto its session.
      useSuffixes.getState().sent(suffixChat)
      if (target && !session && !resolveSession) useSuffixes.getState().carry(suffixChat, target)
      retried.current = false
      ownerRetried.current = false
      if (!pick) shelf.current = new Map()
      setSelected(0)
      // A retry the engine already had starts no turn, so the row shown at once would stay a ghost: drop it. A
      // routed retry is either stamped by its `TurnStarted` already (then this is a no-op) or echoed by it after.
      // A steer's chip self-heals: the engine's `InputInjected` for the same id removes it.
      if (!pick && unsent && target && !steered) useSessions.getState().unmarkSent(target, body)
      if (deliver) onSent?.(target ?? '')
      else if (target && !session && !elsewhere) {
        try {
          if (onCreated) onCreated(target)
          else await navigate({ to: '/c/$session', params: { session: target } })
        } finally {
          spendDraft()
        }
      } else if (session) onSent?.(session)
    } catch (e) {
      // The row shown at once comes back off; the text is still in the box, flagged `unsent` for the banner.
      const st = useSessions.getState()
      if (target && steered) st.applyEvents([{ type: 'InputWithdrawn', session: target, id: clientId }])
      else if (target) st.unmarkSent(target, body)
      if (e instanceof HeldCancelled) return
      // A send that waited has left the box: a failure puts it back, flagged for the banner, ahead of what was typed since.
      if (waited && !pick) {
        const drafts = useDrafts.getState()
        const cur = drafts.by[draftKey] ?? EMPTY
        drafts.set(draftKey, {
          text: cur.text ? `${sentText}\n\n${cur.text}` : sentText,
          pastes: new Map([...pastes, ...cur.pastes]),
          unsent: clientId,
        })
      }
      if (target && !session && !elsewhere) {
        // The chat exists now: the unsent draft follows it, so Retry lands in that session.
        const drafts = useDrafts.getState()
        drafts.set(`${onCreated ? 'panel:' : ''}${target}`, drafts.by[draftKey] ?? EMPTY)
        drafts.set(draftKey, EMPTY)
        useSuffixes.getState().carry(suffixChat, target)
        try {
          if (onCreated) onCreated(target)
          else await navigate({ to: '/c/$session', params: { session: target } })
        } finally {
          spendDraft()
        }
      }
      if ((elsewhere && e instanceof Error ? e.cause : e) instanceof SendTimeout) useConnection.getState().client?.probe('send-timeout')
      const unreachable = ownerUnreachable(e)
      const draining = sessionDraining(e)
      if (elsewhere) toast.error(e instanceof Error ? e.message : String(e))
      else if (draining && target && !retried.current) {
        // 139 §9.3: the session is mid-release on this engine — one automatic retry after 2 s, no card.
        retried.current = true
        toast.message(
          draining.nextOwner ? `moving to ${engineLabel(draining.nextOwner, mesh?.peers)} — retrying…` : `pausing for ${draining.reason} — retrying…`,
          { duration: 2000 },
        )
        setTimeout(() => void submit(spoken, interject, typed), 2000)
      } else if (unreachable && target) useOwnerOffline.getState().park(target, unreachable)
      else if (target && retryNotOwner(e, target, ownerRetried, () => void submit(spoken, interject, typed), () => toast.error(e instanceof Error ? e.message : String(e)))) {
        // 183 §13 row 2: the owner changed under the send — the draft stays in the box; it goes once more when the new owner is known.
      } else toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      // A send that waited freed the box long ago: it does not take the busy flag or the focus from a later one.
      if (!waited) {
        setBusy(false)
        refocus()
      }
    }
  }
  /** The latest `submit` and its refusal, for a voice note whose transcript arrives renders after its recording. */
  const submitNow = useRef(submit)
  submitNow.current = submit
  const sendBlocked = useRef(false)
  sendBlocked.current = busy || !!starting || !!uploading

  /** Item 8: ⌘↩ / a long press with an empty box while steers are queued — cancel the turn and deliver them now,
   * in order, as the next input. Withdraw before cancel: cancel's epoch bump would stale them where they stand. */
  const flush = async () => {
    if (!session || !steers?.length || busy) return
    setBusy(true)
    try {
      // `withdraw` answers the text only: the files come from our queue (empty after a reload).
      const inputs: { body: string; files: string[] }[] = []
      for (const q of steers) inputs.push({ body: await api.withdraw(session, q.id), files: q.files ?? [] })
      await api.cancel(session, null, 'input')
      const { applyEvents } = useSessions.getState()
      for (const { body, files } of inputs) {
        const id = crypto.randomUUID()
        requestFollowBottom(session)
        applyEvents([{ type: 'InputQueued', session, id, text: body, defer: false, files }])
        await api.steer(session, body, id, files)
      }
    } catch (e) {
      if (!parkIfOffline(session, e, flush)) toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
      refocus()
    }
  }

  /** Parallel stream refusal from `fork_stream_before` / `ForkStream` when the current chat cannot fork a stream. */
  const streamRefusal = session
    ? parallelStreamRefusal({
        priv,
        retention: row?.retention,
        harness: activeHarness,
        kind: row?.kind ?? sliceKind,
        streamOf: row?.stream_of,
        memory: row?.memory,
      })
    : null

  /** Fork a parallel stream (`SessionKind::Stream`) from this busy Log-mode session and send the box there without
   * interrupting or steering the running turn. */
  const sendAsParallelStream = async () => {
    if (!session || !running || broadcast || deliver || busy || starting || uploading) return
    if (streamRefusal !== null) {
      toast.warning(streamRefusal)
      return
    }
    const line = text.trim()
    if (!line && !held) return
    const timed = <T,>(p: Promise<T>) => deadline(connection, p, SEND_TIMEOUT_MS, () => new SendTimeout())
    const expanded = expand(line, pastes)
    const body = withSuffix(pinned ? compose([pinned], expanded.text) : expanded.text, suffix?.text)
    const { files } = expanded
    setBusy(true)
    try {
      const sentRefs = [...pastes.values()].flatMap((p) => (p.kind === 'ref' ? [p.ref] : []))
      if (sentRefs.length > 0) saveRecents(active, pushRecents(loadRecents(active), sentRefs))
      const streamId = await timed(api.fork_stream_send(session, body, files.length ? files : null))
      reset()
      if (suffix?.scope === 'once') useSuffixes.getState().clear(suffixChat)
      void qc.invalidateQueries({ queryKey: queryKeys.sessions })
      onSent?.(streamId)
    } catch (e) {
      if (!parkIfOffline(session, e, sendAsParallelStream)) {
        toast.error(e instanceof Error ? e.message : String(e))
      }
    } finally {
      setBusy(false)
      refocus()
    }
  }

  // The composer's phase and its two gestures (`lib/composer-state`): Enter / the button, and ⌘↩ / a long press.
  // While dictating, the heard words are in `text` already (`lib/dictation-buffer`).
  const filled = Boolean(text.trim() || skills.length || held || carries)
  const at = phase(Boolean(session && running), steers?.length ?? 0)
  const stopping = at !== 'idle' && !!session && !playing
  // The Stop→Send hand-off (`SendButton`'s `arrive`), decided in render so Send's first frame is already Stop's red
  // disc: nothing paints between the two. It ends on the draw-in's last animation, or the next change of button.
  const tail: Tail = { session: session ?? null, button: stage !== 'idle' || talkColumn ? null : stopping ? 'stop' : 'send' }
  const [lastTail, setLastTail] = useState(tail)
  const [arrive, setArrive] = useState(false)
  if (lastTail.session !== tail.session || lastTail.button !== tail.button) {
    setLastTail(tail)
    setArrive(handsOff(lastTail, tail, reduced()))
  }
  const gesture = (g: 'press' | 'interrupt') => {
    if (dictating) {
      if (!filled) return
      sendAfterDictate.current = g
      if (dict.phase === 'dictating') void dictation.stop(api)
      return
    }
    const a = g === 'press' ? press(at, filled) : interrupt(at, filled)
    if (a === 'flush') void flush()
    else if (a) void submit(undefined, a === 'interject')
  }
  const steerPress = useLongPress(
    () => gesture('press'),
    () => gesture('interrupt'),
  )

  // 133 §4: a stop is scoped. Tap / Esc → the root turn; the button held and slid up, Esc held 700 ms, or
  // Esc ×3 → the root and every running descendant. N comes from the session tree the store already holds.
  const children = useSessionField(session ?? '', 'children')
  const descendants = useMemo(() => {
    const { shown, more } = stripRows(children ?? {})
    return shown.length + more
  }, [children])
  const stop = (scope: CancelScope) => {
    if (!session) return
    // 183 R1: a cancel parked behind the OwnerOfflineCard (`routed` resolves undefined) stopped nothing: no "Stopped" toast.
    routed(session, async () => (await api.cancel(session, scope, 'stop'), true)).then(
      (ran) => ran && scope === 'tree' && toast(`Stopped ${descendants} agent${descendants === 1 ? '' : 's'}`),
      (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)),
    )
  }
  /** "Stop and hold queue": the same Stop, with the queue kept out of the drain that follows it (`hold_queue`). */
  const stopAndHold = () => {
    if (!session) return
    routed(session, () => api.cancel(session, 'root', 'stop', true)).then(undefined, (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)))
  }
  const escState = useRef<StopState>(STOP_IDLE)
  /** The key of the Esc chord while it is down (`null` between presses). */
  const [escKey, setEscKey] = useState<string | null>(null)
  const [ring, setRing] = useState(0)
  const escAct = (a: StopAct) => {
    const [next, verb] = stepStop(escState.current, a)
    escState.current = next
    if (verb) stop(verb)
    setRing(stopProgress(next, a.t))
  }
  // While Esc is down: a tick for the ring (and the 700 ms stop when the OS sends no key repeats); keyup or blur ends it.
  useEffect(() => {
    if (escKey === null) return
    const tick = window.setInterval(() => escAct({ type: 'tick', t: performance.now() }), 50)
    const end = () => {
      setEscKey(null)
      escAct({ type: 'up', t: performance.now() })
    }
    const onUp = (e: globalThis.KeyboardEvent) => e.key === escKey && end()
    window.addEventListener('keyup', onUp)
    window.addEventListener('blur', end)
    return () => {
      clearInterval(tick)
      window.removeEventListener('keyup', onUp)
      window.removeEventListener('blur', end)
    }
  }, [escKey])
  useEffect(() => {
    if (running) return
    escState.current = STOP_IDLE
    setEscKey(null)
    setRing(0)
  }, [running])

  // Mic (45 §7.2): hold to record, release → a pending note (`lib/voice-pending`) shown at once: upload → `transcribe` →
  // send as `[voice note, N s] …`. A failure keeps the recording behind Retry; Escape while recording discards.
  const sendNote = (blob: Blob, ms: number) => {
    const into = !deliver && session ? session : null
    if (!usePendingNotes.getState().start(noteKey, { blob, ms, session: into })) toast.error('A voice note is still on its way')
    else requestFollowBottom(into)
  }
  // Each attempt (the first, every Retry) runs once, in whichever mounted composer of the chat claims it.
  useEffect(() => {
    if (!note || note.phase !== 'uploading') return
    const { id, attempt, blob } = note
    if (!usePendingNotes.getState().claim(noteKey, id, attempt)) return
    const key = noteKey
    const step = (e: NoteEvent) => usePendingNotes.getState().apply(key, id, attempt, e)
    const failed = (error: string) => step({ type: 'failed', error, at: Date.now() })
    void (async () => {
      try {
        const path = await putAttachment(api, blob, extFor(blob))
        step({ type: 'uploaded', at: Date.now() })
        const t = await api.transcribe(path)
        if (!t.text.trim()) return failed('nothing recognized')
        if (sendBlocked.current) return failed('another send was in progress')
        // The row `submit` shows (or its unsent banner, the line kept in the box) takes over from the bubble.
        step({ type: 'landed' })
        await submitNow.current(noteText(t.text, Number(t.duration_ms)))
      } catch (e) {
        failed(e instanceof Error ? e.message : String(e))
      }
    })()
  }, [note, noteKey, api])

  useEffect(() => {
    if (!recording) return
    setSecs(0)
    const tick = setInterval(() => setSecs((s) => s + 1), 1000)
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.preventDefault() // this Esc is spent (the talk view's Esc-to-leave checks it)
      stopRecording(true)
    }
    window.addEventListener('keydown', onKey)
    return () => {
      clearInterval(tick)
      window.removeEventListener('keydown', onKey)
      // Unmounted mid-recording: the recorder's `onstop` may never reach this pane; free the analyser and its context.
      dropNoteWave()
    }
  }, [recording])

  const fail = (e: unknown) => toast.error(e instanceof Error ? e.message : String(e))
  /** A menu row: a harness command (D15) is sent to the harness as typed — at once, or after its arguments when it takes some. */
  const pick = (c: SlashItem) => {
    setSelected(0)
    if (c.raw && session) {
      if (c.hint) {
        edit(`${c.name} `)
        setRawCmd(c.name)
        return
      }
      reset()
      void sendRaw(api, session, c.name).catch(fail)
      return
    }
    edit(`${c.name} `)
    if (c.hint === '') {
      reset()
      void run(c.name, ctx).catch(fail)
    }
  }

  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    // ⌘Z / ⇧⌘Z while dictating: the dictation's own steps (a landed utterance is one); the native stack lost its place.
    const b = bufRef.current
    if (b && (e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 'z') {
      e.preventDefault()
      putBuf(e.shiftKey ? dictationBuffer.redo(b) : dictationBuffer.undo(b))
      return
    }
    if (slash && slashWord && picking === null && !inlineOpen) {
      const list = slashItems
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault()
        setSelected((i) => (i + (e.key === 'ArrowDown' ? 1 : list.length - 1)) % list.length)
        return
      }
      if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
        e.preventDefault()
        const c = list[selected] ?? list[0]
        if (c) pick(c)
        return
      }
      if (e.key === 'Escape') {
        e.preventDefault()
        setSlashDismissed(slashWord)
        return
      }
    }
    if (path && pathOpen) {
      const action = pathKey(e, e.currentTarget.selectionStart === text.length)
      if (action) {
        e.preventDefault()
        if (action === 'up' || action === 'down') setPath(stepPath(path, action === 'up' ? -1 : 1))
        else if (action === 'accept') pickPath(path.selected)
        else {
          pathDismissed.current = path.start
          setPath(null)
          setPathAsk(null)
        }
        return
      }
    }
    const k = e.nativeEvent
    if (session && running && chord(keys.stop, k)) {
      e.preventDefault()
      if (!k.repeat) setEscKey(k.key)
      escAct({ type: 'down', t: performance.now(), repeat: k.repeat })
      return
    }
    if (session && queued?.length && chord(keys.withdraw, k)) {
      e.preventDefault()
      const last = queued[queued.length - 1]
      if (last) void withdrawInto(api, session, last, editQueued)
      return
    }
    if (e.nativeEvent.isComposing) return
    // A rebindable New line (`insertLineBreak` keeps undo); the defaults leave the textarea's own Enter/Shift+Enter alone.
    if (chord(keys.newline, k)) {
      if (k.key !== 'Enter' || k.altKey || k.ctrlKey || k.metaKey) {
        e.preventDefault()
        document.execCommand('insertLineBreak')
      }
      return
    }
    // Fingers: Enter breaks a line and only the send button sends (31 §8.1).
    if (touch()) return
    if (session && running && !broadcast && !deliver && chord(keys['fork-stream'], k)) {
      e.preventDefault()
      if (streamRefusal !== null) toast.warning(streamRefusal)
      else if (filled) void sendAsParallelStream()
      return
    }
    if (chord(keys.interject, k)) {
      e.preventDefault()
      gesture('interrupt')
    } else if (chord(keys.send, k)) {
      e.preventDefault()
      gesture('press')
    }
  }

  // A "Next:" pick is sent at once through `submit`, exactly as if typed and sent; `take` makes it one send.
  useEffect(() => {
    if (!session || nextPick === undefined || busy || starting) return
    const item = useNextPick.getState().take(session)
    if (item !== undefined) void submit(undefined, false, item)
  }, [session, nextPick, busy, starting])

  return (
    <div className={cn('mx-auto w-full max-w-[768px]', compact || talkCollapsed ? 'px-2 pb-1' : 'px-4 pb-2')}>
      {!compact && <CommunicationNotice session={session} state={comm} exports={exports} />}
      {session && offline && (
        <OwnerOfflineCard
          session={session}
          offline={offline}
          onDone={() => useOwnerOffline.getState().clear(session)}
          onResend={async () => void (offline.retry ? await offline.retry() : await submit())}
        />
      )}
      {waiting.length > 0 && (
        <div role="status" data-held className="mb-2 flex items-center gap-2 px-1 text-sm text-fg-secondary">
          <Loader2 className="size-4 shrink-0 animate-spin" aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate">
            {session ? 'Waiting for the connection' : 'Starting when the connection is back'} · {waiting.length === 1 ? waiting[0]!.text : `${waiting.length} messages queued`}
          </span>
          <Button size="sm" variant="outline" onClick={() => cancelHeld(waiting.map((h) => h.id))}>
            Discard
          </Button>
        </div>
      )}
      {(starting || creatingOn) && (
        <div role="status" className="mb-2 flex items-center gap-2 px-1 text-sm text-fg-secondary">
          <Loader2 className="size-4 shrink-0 animate-spin" aria-hidden="true" />
          Starting on {starting ?? creatingOn}…
        </div>
      )}
      {session && unsent && !busy && !offline && (
        <div
          role="alert"
          className="mb-2 flex items-center gap-2 rounded-xl border border-warning-border/30 bg-warning-bg/40 px-3 py-2 text-sm"
        >
          <CircleAlert className="size-4 shrink-0 text-warning" aria-hidden="true" />
          <span className="min-w-0 flex-1 text-fg-secondary">Not sent — your message is still here.</span>
          <Button size="sm" variant="outline" onClick={() => useDrafts.getState().set(draftKey, EMPTY)}>
            Discard
          </Button>
          <Button size="sm" onClick={() => void submit()}>
            Retry
          </Button>
        </div>
      )}
      {session && <QueuedChips session={session} onEdit={editQueued} />}
      {/* 45 §7.2: no transcript here to land in (a new chat, a `deliver` host): the note waits over the box. */}
      {note && note.session === null && <PendingNoteBubble noteKey={noteKey} note={note} />}
      <PluginCommandCard session={session} />
      {/* 215 C2/G5: skills and the prompt suffix share one left-aligned, wrapping row. */}
      <PillRow
        skills={skills}
        onRemoveSkill={(name) => session && useSkillDraft.getState().remove(session, name)}
        suffix={suffix}
        onClearSuffix={() => useSuffixes.getState().clear(suffixChat)}
      />
      {session && !compact && !broadcast && <ContextPicker session={session} />}
      <input
        ref={fileInput}
        type="file"
        multiple
        className="hidden"
        onChange={(e) => {
          addBlobs([...(e.target.files ?? [])])
          e.target.value = ''
        }}
      />
      <AttachPicker
        session={session}
        open={picking !== null}
        at={picking === 'at' ? (atWord?.word ?? '') : null}
        anchor={box}
        onClose={() => {
          if (picking === 'at') dismissAt()
          else setPicking(null)
          ref.current?.focus()
        }}
        onAttach={picked}
        onMentionKey={mentionKey}
        onEmpty={dismissAt}
      />
      <InlinePicker
        open={inlineOpen}
        label={inlineWord?.kind === '&' ? 'Prompts' : 'Skills'}
        heading={inlineWord?.kind === '&' ? 'Prompts' : 'Skills'}
        items={inlineItems}
        anchor={box}
        onPick={pickInline}
        onClose={() => {
          dismissInline()
          ref.current?.focus()
        }}
      />
      {!session && !readOnly && !resolveSession && !broadcast && !deliver && (
        <DraftEnvChipsBar draftProject={draftCreate?.project} targetEngine={targetEngine} />
      )}
      {!broadcast && <PauseAllBanner />}
      {strip}
      {talkCollapsed ? (
        <div
          ref={box}
          data-composer=""
          data-tour="chat-composer"
          data-talk-collapsed=""
          className="relative rounded-2xl border border-border-subtle bg-elevated shadow-sm"
          onFocusCapture={() => markActiveComposer(composerId)}
          onPointerDownCapture={() => markActiveComposer(composerId)}
        >
          <TalkCollapsedBar view={talkView} onExpand={() => setComposerCollapsed(false)} />
        </div>
      ) : (
      <div
        ref={box}
        data-composer=""
        data-tour="chat-composer"
        className={cn('relative rounded-2xl border border-border-subtle bg-elevated px-3 pb-2 shadow-sm', meta ? 'pt-1' : 'pt-2.5')}
        onFocusCapture={() => markActiveComposer(composerId)}
        onPointerDownCapture={() => markActiveComposer(composerId)}
        onDragOver={(e) => e.preventDefault()}
        onDrop={onDrop}
      >
        {/* Row 0: `13%  ~$44`, a thin row inside the top of the box; the text starts under it at the full width. A voice
            note keeps the row's height, empty (no jump); a chat with no reading and no cost (or a draft) has no row. */}
        {meta && session && <ComposerMeta session={session} meta={meta} hidden={stage !== 'idle'} />}
        {slashOpen && <SlashList items={slashItems} selected={selected} onPick={pick} />}
        {pathShown && <PathList popup={path} mobile={isMobile} onPick={pickPath} />}
        <HeldStrip
          pastes={pastes}
          pinned={pinned}
          onChange={setPastes}
          onRemove={(i) => {
            edit(untoken(text, i)) // a text block: its token goes and `reconcileHeld` shelves the block for a redo
            setPastes((held) => drop(i, held)) // a file or reference chip has no token
          }}
          uploads={uploads}
          onCancelUpload={uploader.cancel}
          onRetryUpload={uploader.retry}
        />
        {/* 215 C2: row 1, the text region at the box's full width (replaced by the inline talk column while talking). */}
        <div className="relative min-w-0">
          {talkColumn ? (
            <TalkColumn view={talkView} compact onCollapse={canCollapseTalk ? () => setComposerCollapsed(true) : undefined} />
          ) : (
            <>
              {/* 82 §C: while a voice note records the wave is the box; the textarea stays mounted underneath. */}
              <RecordingBox recording={recording} source={noteSource}>
            {/* 94 DICTATION-LAYOUT: while dictating, the text on top at full width, the voice bar (wave + stop) spread
                underneath. The textarea stays the box throughout: the caret moves, the finished words are editable. */}
            <div className={dictating && dict.active ? 'flex flex-col' : undefined}>
              <div className="relative">
                <Textarea
                  readOnly={readOnly}
                  dictate={false}
                  ref={ref}
                  value={text}
                  onChange={(e) => {
                    const b = bufRef.current
                    if (b) {
                      const t = e.target
                      const d = dictationBuffer.inputEdit(dictationBuffer.display(b), t.value, t.selectionEnd)
                      const next = d && dictationBuffer.edit(b, d.start, d.end, d.text, { start: t.selectionStart, end: t.selectionEnd })
                      if (d && !next) {
                        // It reached the span still being heard: React puts the controlled value back; the caret too.
                        setBuf({ ...b })
                        return
                      }
                      if (next) {
                        bufRef.current = next
                        setBuf(next)
                      }
                    }
                    setText(e.target.value)
                    reconcileHeld(e.target.value)
                    setSelected(0)
                    if (!suppressTrigger.current) {
                      const quietActive = changed(e.target.value, e.target.selectionStart)
                      pathChanged(e.target.value, e.target.selectionStart, quietActive)
                    }
                  }}
                  onSelect={(e) => {
                    const b = bufRef.current
                    if (!b) return
                    const next = dictationBuffer.select(b, e.currentTarget.selectionStart, e.currentTarget.selectionEnd)
                    if (next === b) return
                    bufRef.current = next
                    setBuf(next)
                  }}
                  onScroll={(e) => {
                    if (mirror.current) mirror.current.scrollTop = e.currentTarget.scrollTop
                  }}
                  onKeyDown={onKeyDown}
                  onPaste={onPaste}
                  rows={1}
                  placeholder={placeholderFor({ readOnly, running, exports: exports.length > 0, skill: skills.join(', ') || undefined, runsOn, short: isMobile || touch() || narrow })}
                  // ponytail: `field-sizing: content` grows the box to `textMax` (less the meta row's 16 px when it shows), then scrolls; older WebKit keeps one line.
                  // While a span is heard the mirror paints the glyphs (the span muted); the textarea keeps the caret and the selection.
                  className={cn(BOX, textMax, heard && '[-webkit-text-fill-color:transparent]')}
                />
                {buf && heard && <HeardMirror ref={mirror} text={dictationBuffer.display(buf)} span={heard} />}
              </div>
              {dictating && dict.active && (
                <>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <button
                        type="button"
                        className="mt-1 flex h-9 w-full items-center overflow-hidden rounded-lg bg-transparent px-1 text-fg-secondary"
                        aria-label="Stop dictation"
                        onClick={dictate}
                      >
                        <VoiceWave state="listening" source={dictSource} label="Dictation level" className="h-full flex-1" />
                        <span className="flex size-8 shrink-0 items-center justify-center rounded-full hover:bg-surface-hover">
                          <Square className="size-4 fill-current" />
                        </span>
                      </button>
                    </TooltipTrigger>
                    <TooltipContent>Stop dictation ({chordLabel(keys.dictate)})</TooltipContent>
                  </Tooltip>
                  {dict.active.device && (
                    <p role="status" className="mt-1 px-2 text-xs text-fg-tertiary">
                      {dict.active.device.state === 'lost' ? 'mic lost — reconnecting…' : `mic changed → ${dict.active.device.name ?? 'default'}`}
                    </p>
                  )}
                </>
              )}
            </div>
              </RecordingBox>
              {(stage === 'held' || stage === 'cancelled') && <CancelHint ref={hint} />}
            </>
          )}
        </div>
        {/* 215 C2: row 2, the toolbar under the full-width text — Add, MCP and the shield left, then the model and
            talk, mic and send right. It never overflows down to the 280 px pane floor: the model label shortens in steps
            to the room the buttons leave (`Opus 5.5`, `Opus`, a sparkle icon); on a narrow bar (`barFit`) the gaps
            tighten and the round buttons go from 36 to 32 px. Every button keeps its own conditions; none is dropped
            for room. */}
        <div data-composer-bar="" className={cn('mt-1 flex items-center gap-1', barFit(barTight))}>
          {/* 89 VOICE-HOLD: a held or locked note takes the row — Delete (locked) · dot + timer stand in for Add. */}
          {stage === 'idle' && lead}
          {stage === 'locked' && <DeleteNote onClick={() => stopRecording(true)} />}
          {stage !== 'idle' && <RecordingMeta secs={secs} stage={stage} />}
          <ResponsivePopover
            open={menu}
            onOpenChange={(open) => {
              setMenu(open)
              if (!open) {
                setSuffixStep(null)
                setSkillStep(false)
                setTerminalStep(false)
                setEnvStep(false)
              }
            }}
            side="top"
            align="start"
            title={
              envStep
                ? 'Environments'
                : skillStep
                  ? 'Skills'
                  : terminalStep
                    ? 'Terminal'
                    : suffixStep === 'list'
                      ? 'Prompts'
                      : suffixStep
                        ? `Add ${suffixStep.name}`
                        : 'Add to message'
            }
            popoverClassName={
              envStep ? ENVIRONMENTS_POPOVER_CLASS : cn('p-1', skillStep ? 'w-72' : terminalStep ? 'w-64' : 'w-52')
            }
            sheetBodyClassName={envStep ? 'flex flex-col overflow-hidden p-0' : undefined}
            trigger={
              <Button
                variant="ghost"
                className={cn(COMPOSER_ICON_BOX, 'text-fg-secondary', stage !== 'idle' && 'hidden')}
                aria-label="Add"
              >
                <Plus className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} />
              </Button>
            }
          >
            {envStep ? (
              <EnvironmentsPanel
                session={session}
                draftProject={draftCreate?.project}
                targetEngine={targetEngine}
                open={menu && envStep}
                onBack={() => setEnvStep(false)}
                onClose={() => {
                  setMenu(false)
                  setEnvStep(false)
                }}
                onDialogAction={(action) => {
                  setMenu(false)
                  setEnvStep(false)
                  setEnvDialog(action)
                }}
              />
            ) : skillStep ? (
              <SkillPicker skills={skillIndex} parked={skills} onPick={pickSkill} onBack={() => setSkillStep(false)} />
            ) : terminalStep ? (
              <TerminalAttachMenu
                terminals={userTerminals}
                onPick={(terminal) => {
                  addRef(terminalRef(terminal))
                  setMenu(false)
                  setTerminalStep(false)
                  ref.current?.focus()
                }}
                onBack={() => setTerminalStep(false)}
              />
            ) : suffixStep === 'list' ? (
              <SuffixList
                suffixes={suffixes}
                onPick={setSuffixStep}
                onBack={() => setSuffixStep(null)}
                onManage={() => {
                  setMenu(false)
                  setSuffixStep(null)
                  void navigate({ to: '/settings/$tab', params: { tab: 'prompts' } })
                }}
              />
            ) : suffixStep ? (
              <SuffixScopes
                suffix={suffixStep}
                onPick={(scope) => {
                  useSuffixes.getState().activate(suffixChat, suffixStep.id, scope)
                  setMenu(false)
                  setSuffixStep(null)
                  ref.current?.focus()
                }}
              />
            ) : (
              <>
                <Button
                  variant="ghost"
                  className="w-full justify-start pointer-coarse:min-h-11"
                  onClick={() => {
                    setMenu(false)
                    setPicking('menu')
                  }}
                >
                  <Paperclip /> Attach…
                </Button>
                <Button
                  variant="ghost"
                  className="w-full justify-start pointer-coarse:min-h-11"
                  onClick={async () => {
                    setMenu(false)
                    if (!hostFiles) {
                      fileInput.current?.click()
                      return
                    }
                    const picked = await pickFiles({ multiple: true })
                    if (picked) addFiles(picked)
                  }}
                >
                  <FileUp /> Attach file
                </Button>
                <Button variant="ghost" className="w-full justify-start pointer-coarse:min-h-11" onClick={() => setTerminalStep(true)}>
                  <Terminal /> Terminal
                  <ChevronRight className="ml-auto" />
                </Button>
                <Button
                  variant="ghost"
                  className="w-full justify-start pointer-coarse:min-h-11"
                  disabled={newNote.isPending}
                  onClick={() => {
                    setMenu(false)
                    newNote.mutate()
                  }}
                >
                  <StickyNote /> New note
                </Button>
                <EnvironmentsMenuEntry
                  session={session}
                  draftProject={draftCreate?.project}
                  targetEngine={targetEngine}
                  onOpen={() => setEnvStep(true)}
                />
                <SkillsEntry onOpen={() => setSkillStep(true)} />
                <Button variant="ghost" className="w-full justify-start pointer-coarse:min-h-11" onClick={() => setSuffixStep('list')}>
                  <MessageSquarePlus /> Prompts
                  <ChevronRight className="ml-auto" />
                </Button>
              </>
            )}
          </ResponsivePopover>
          <EnvironmentsDialogs
            session={session}
            targetEngine={targetEngine}
            action={envDialog}
            onClose={() => setEnvDialog(null)}
          />
          {/* #4: this chat's MCP servers, beside `+`; a HUD or broadcast composer has no single chat, so it has none. */}
          {!readOnly && !resolveSession && !broadcast && <McpMenu session={session ?? ''} className={cn(stage !== 'idle' && 'hidden')} />}
          {/* How full this chat's context is, and compact / shake / clear: between tools and the shield. */}
          {!readOnly && !resolveSession && !broadcast && (session || !deliver) && stage === 'idle' && <ContextButton session={session} />}
          {/* This chat's approval level, right of the context button: the one composer item that never sheds on a narrow bar. */}
          {!readOnly && !resolveSession && !broadcast && (session || !deliver) && stage === 'idle' && <ApprovalShield session={session} targetEngine={targetEngine} />}
          {/* 215 C2: the spacer, and the model's slot at its right end: `flex-1` from a 0 basis, so its width is exactly
              the room left, whatever the label shows. `-ml-1` cancels its own gap — 4px a 280px pane needs. A HUD or
              broadcast composer has no single target model, so no picker; a voice note takes the row, so it goes meanwhile. */}
          <ModelSlot session={session} own={ownModel} show={!resolveSession && !broadcast && stage === 'idle'} targetEngine={targetEngine} />
          {/* 76 §0.12: Talk — the live spoken conversation on this session. While running here, the composer itself hosts
              the talk column; Type toggles back to the text input while keeping talk live, and End talk stops it. */}
          {talkHere ? (
            stage === 'idle' && (
              <>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="ghost"
                      className={cn('size-9 shrink-0 rounded-full', talkTyping ? 'text-fg-accent' : 'text-fg-secondary')}
                      aria-label={talkTyping ? 'Talk view' : 'Type'}
                      aria-pressed={talkTyping}
                      onClick={() => setTalkTyping((v) => !v)}
                    >
                      {talkTyping ? (
                        <TalkLiveGlyph className="size-5" source={talkView.source} active={talkView.wave === 'listening' || talkView.wave === 'speaking'} />
                      ) : (
                        <Keyboard className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} />
                      )}
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent>{talkTyping ? 'Talk view' : 'Type'}</TooltipContent>
                </Tooltip>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="ghost"
                      className="size-9 shrink-0 rounded-full bg-danger/10 text-danger hover:bg-danger/20 hover:text-danger"
                      aria-label="End talk"
                      onClick={() => void talk.stop(api)}
                    >
                      <X className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} />
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent>End talk</TooltipContent>
                </Tooltip>
              </>
            )
          ) : canDictate && !dictating && stage === 'idle' && !text.trim() && (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  className={cn('size-9 shrink-0 rounded-full', (talkElsewhere || !caps.can('talk')) && 'opacity-50')}
                  aria-label="Talk"
                  aria-disabled={talkElsewhere || !caps.can('talk')}
                  disabled={busy || !!note}
                  onClick={startTalk}
                >
                  <TalkGlyph className="size-5" />
                </Button>
              </TooltipTrigger>
              <TooltipContent>{!caps.can('talk') ? caps.why('talk') : talkElsewhere ? `Talking in ${talkTitle || 'another chat'} — open` : 'Talk'}</TooltipContent>
            </Tooltip>
          )}
          {/* 94 DICTATION-LAYOUT: while dictating the stop control lives in the voice bar under the text; nothing here. */}
          {!talkColumn && canDictate && !(dictating && dict.active) && (
            // 89 VOICE-HOLD: tap → dictation (`dictReason` says why not, via the tooltip); hold → voice note, slide up locks, left cancels.
            <MicButton
              recording={recording}
              source={noteSource}
              hint={hint}
              onStage={setStage}
              disabled={busy || !!note}
              reason={dictReason}
              onTap={dictate}
              onRecord={() => void record()}
              onStop={stopRecording}
            />
          )}
          {/* 89 VOICE-HOLD: while a note is held or locked the row is the recording's; these come back on reset. */}
          {!talkColumn && stage === 'idle' &&
            (stopping ? (
              <>
                {/* Parallel stream fork: explicit alternative to Steer while a turn runs. Enabled on non-private
                    Log-mode chats; disabled with the `fork_stream_before` refusal reason tooltip otherwise. */}
                {session && !broadcast && !deliver && (() => {
                  const streamDisabled = streamRefusal !== null || !filled || busy || readOnly || !!uploading
                  const streamTip =
                    streamRefusal !== null
                      ? streamRefusal
                      : uploading ??
                        (touch()
                          ? filled
                            ? 'Send as parallel stream'
                            : 'Send as parallel stream — type a message first'
                          : filled
                            ? `Send as parallel stream (${chordLabel(keys['fork-stream'])})`
                            : `Send as parallel stream (${chordLabel(keys['fork-stream'])}) — type a message first`)
                  return (
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <span
                          data-parallel-stream-wrap=""
                          data-refusal={streamRefusal ?? undefined}
                          tabIndex={streamDisabled ? 0 : undefined}
                          aria-label={streamDisabled ? streamTip : undefined}
                          className="inline-flex shrink-0 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
                        >
                          <Button
                            variant="ghost"
                            data-parallel-stream-send=""
                            data-refusal={streamRefusal ?? undefined}
                            className={cn(
                              'size-9 shrink-0 rounded-full',
                              streamRefusal === null && !streamDisabled
                                ? 'text-fg-accent hover:bg-fg-accent/12 hover:text-fg-accent'
                                : 'text-fg-secondary',
                            )}
                            aria-label="Send as parallel stream"
                            disabled={streamDisabled}
                            onClick={() => void sendAsParallelStream()}
                          >
                            <GitFork className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} aria-hidden="true" />
                          </Button>
                        </span>
                      </TooltipTrigger>
                      <TooltipContent>{streamTip}</TooltipContent>
                    </Tooltip>
                  )
                })()}
                {/* Item 7: a finger's steer. Tap queues the box into the running turn; hold interrupts (with the box,
                    or the queued steers when it is empty). Not `disabled`: an empty box still takes the hold. */}
                {(filled || at === 'queued') && (
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button
                        className={cn(
                          'size-9 shrink-0 rounded-full bg-transparent p-0 text-fg-primary hover:bg-transparent hover:opacity-80 select-none touch-none',
                          (!filled || busy || readOnly || uploading) && 'opacity-50',
                        )}
                        aria-label="Steer"
                        aria-disabled={!filled || busy || readOnly || !!uploading}
                        {...steerPress}
                      >
                        <SendMark pulse={sent} className="size-8" />
                      </Button>
                    </TooltipTrigger>
                    <TooltipContent>
                      {uploading ?? (touch() ? 'Steer · hold to interrupt' : `Steer (${chordLabel(keys.send)}) · hold or ${chordLabel(keys.interject)} to interrupt`)}
                    </TooltipContent>
                  </Tooltip>
                )}
                {at === 'queued' && <StopHoldMenu onHold={stopAndHold} />}
                <StopButton count={descendants} ring={ring} onStop={stop} />
              </>
            ) : (
              <SendButton disabled={!filled || busy || readOnly || !!starting} waiting={uploading ?? (draftCreate?.needsMeshChoice ? 'Choose a mesh first' : (draftCreate?.waitingReason ?? null))}
                onSend={() => gesture('press')}
                sent={sent}
                playing={playing}
                arrive={arrive}
                onArrived={() => setArrive(false)}
              />
            ))}
        </div>
      </div>
      )}
      {suggestion && suggestion.reporter === me.current && <DictionarySuggestion s={suggestion} api={api} className="mt-2" />}
    </div>
  )
}

/**
 * The box's text painted over the textarea while an utterance is heard (54 §5.1): the same box metrics, the span
 * still being heard muted as before, the rest as the textarea would draw it. Takes no input; the textarea under it
 * keeps the caret, the selection and the scroll (mirrored by the composer).
 */
function HeardMirror({ ref, text, span }: { ref: RefObject<HTMLDivElement | null>; text: string; span: dictationBuffer.Sel }) {
  return (
    <div ref={ref} aria-hidden className={cn(BOX, 'pointer-events-none absolute inset-0 overflow-hidden whitespace-pre-wrap break-words')}>
      {text.slice(0, span.start)}
      <span className="text-fg-tertiary transition-colors duration-150">{text.slice(span.start, span.end)}</span>
      {/* A trailing newline needs a glyph after it to take its line, as in the textarea. */}
      {text.slice(span.end)}
      {'\u200b'}
    </div>
  )
}

/** The round button that ends the bar: Stop while a turn runs, Send otherwise, none while a voice note holds the row. */
export type Tail = { session: string | null; button: 'stop' | 'send' | null }

/**
 * Whether Send arrives drawn in (`SendButton`'s `arrive`): only when this session's Stop just gave way to Send, i.e. a
 * running turn ended, stopped or on its own (one code path, so both animate), and motion is allowed. Never on mount, a
 * session switch, a voice note handing the row back, or Send merely turning enabled or disabled.
 */
export const handsOff = (prev: Tail, next: Tail, reduce: boolean): boolean =>
  !reduce && prev.session === next.session && prev.button === 'stop' && next.button === 'send'

/**
 * The idle Send. `waiting` (an attachment still uploading, `uploadWait`) disables it and says why in a tooltip: a
 * disabled button gets no pointer events, so the tooltip hangs on a focusable wrapper. `arrive` plays the Stop→Send
 * draw-in once (`.send-arrive-*`, styles.css): Stop's red disc and cut-out sit under the button (outside it, so a
 * disabled Send's half opacity never pales the red), the cut-out fills it, then the mark draws in; `onArrived` at the
 * end. The button stays live throughout: the overlay takes no pointer events.
 */
export function SendButton({
  disabled,
  waiting,
  onSend,
  sent = 0,
  playing = false,
  arrive = false,
  onArrived,
}: { disabled: boolean; waiting: string | null; onSend(): void; sent?: number; playing?: boolean; arrive?: boolean; onArrived?(): void }) {
  const button = (
    <span
      className="relative inline-flex shrink-0 rounded-full"
      onAnimationEnd={arrive ? (e) => e.animationName === 'send-arrive-bar' && onArrived?.() : undefined}
    >
      {arrive && (
        <span aria-hidden className="send-arrive-fill pointer-events-none absolute inset-0 rounded-full bg-danger">
          <span className="send-arrive-square bg-background" />
        </span>
      )}
      <Button
        className={cn('relative size-9 shrink-0 rounded-full bg-transparent p-0 text-fg-primary hover:bg-transparent hover:opacity-80', playing && 'disabled:opacity-100')}
        aria-label="Send"
        disabled={disabled || waiting !== null}
        onClick={onSend}
      >
        <SendMark pulse={sent} arrive={arrive} className="size-8" />
      </Button>
    </span>
  )
  if (waiting === null) return button
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span data-send-waiting="" tabIndex={0} aria-label={waiting} className="shrink-0 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring/50">
          {button}
        </span>
      </TooltipTrigger>
      <TooltipContent>{waiting}</TooltipContent>
    </Tooltip>
  )
}

/** The `+` menu's Terminal step: lists terminals created this session and attaches the chosen one's marker. */
export function TerminalAttachMenu({
  terminals,
  onPick,
  onBack,
}: {
  terminals: readonly UserTerminal[]
  onPick(terminal: UserTerminal): void
  onBack(): void
}) {
  return (
    <div role="menu" aria-label="Terminal">
      <Button variant="ghost" className="w-full justify-start text-fg-secondary pointer-coarse:min-h-11" onClick={onBack}>
        <ChevronLeft /> Terminal
      </Button>
      <div className="max-h-[min(18rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto overscroll-contain">
        {terminals.length === 0 && <p className="px-3 py-1.5 text-sm text-fg-tertiary">No terminals created yet.</p>}
        {terminals.map((t) => (
          <Button
            key={terminalKey(t)}
            variant="ghost"
            role="menuitem"
            data-attach-terminal={terminalKey(t)}
            className="w-full justify-start gap-2 pointer-coarse:min-h-11"
            onClick={() => onPick(t)}
          >
            <Terminal className="size-4 shrink-0 text-fg-secondary" aria-hidden />
            <span className="min-w-0 flex-1 truncate text-left">{t.name}</span>
            <span className="shrink-0 text-xs text-fg-tertiary">{t.node}</span>
          </Button>
        ))}
      </div>
    </div>
  )
}

