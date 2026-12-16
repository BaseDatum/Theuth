// 249 D15 & §9.5: "Ask about this" — attach a front-page story, item, or edition to the chat
// open beside the deck (or open a new chat beside the deck) with a prefilled editable prompt.
// NEVER sends automatically.

import { isMobileLayout } from '@/hooks/use-mobile'
import { type AttachRef, attachTo } from '@/lib/attach'
import { EMPTY, useDrafts } from '@/lib/drafts'
import { chatLeaves, chatSpec, isDraft, newDraft, placeView, revealView, usePanes } from '@/lib/panes'
import { attachRef } from '@/lib/pastes'
import { touch } from '@/lib/platform'

/** Exact editable prompt from design 249 §1.5 & §9.5. */
export const FRONTPAGE_ASK_PROMPT =
  'Tell me more about this. Read the articles and list the links they mention.'

export type AskAboutFrontpageOptions = {
  /** Editable prompt to prefill when the target chat's box is empty. Defaults to `FRONTPAGE_ASK_PROMPT`. */
  prompt?: string
  /** Optional navigation callback (used on phones or paneless windows when opening `/new`). */
  navigate?: (href: string) => void
  /** Optional explicit anchor pane leaf for placing a new chat beside the deck. */
  deckLeaf?: string | null
}

export type AskAboutFrontpageResult = {
  /** Whether an already-open chat pane beside the deck was reused or a new chat was opened. */
  target: 'existing-chat' | 'new-chat'
  /** The chat pane leaf that received the chip (`null` when navigated full-screen on mobile). */
  leaf: string | null
  /** The session id (`null` for a new draft chat). */
  session: string | null
  /** Always `false`: D15 requires user confirmation before sending. */
  sent: false
  ref: AttachRef
}

function seedChatDraft(draftKey: string, ref: AttachRef, prompt: string): void {
  const drafts = useDrafts.getState()
  const cur = drafts.by[draftKey] ?? EMPTY
  const nextPastes = attachRef(ref, cur.pastes)
  const nextText = cur.text.trim().length > 0 ? cur.text : prompt
  drafts.set(draftKey, { ...cur, text: nextText, pastes: nextPastes })
}

/**
 * Attach `ref` to the chat open beside the deck, or open a new chat beside the deck,
 * prefilling an editable prompt and focusing the box. Never sends automatically (249 D15).
 */
export function askAboutFrontpage(
  ref: AttachRef,
  opts: AskAboutFrontpageOptions = {},
): AskAboutFrontpageResult {
  const prompt = opts.prompt ?? FRONTPAGE_ASK_PROMPT
  const panes = usePanes.getState()
  const openChats = chatLeaves(panes.leaves)

  // 1. If a chat pane is already open beside the deck, reuse it.
  if (panes.ws && !isMobileLayout() && openChats.length > 0) {
    const chatLeaf =
      (panes.focused && openChats.includes(panes.focused) ? panes.focused : openChats[0]) ?? null
    if (chatLeaf) {
      const session = isDraft(chatLeaf) ? null : chatLeaf
      const draftKey = session ?? ''
      seedChatDraft(draftKey, ref, prompt)
      revealView(chatLeaf)
      panes.select(chatLeaf)
      // Also notify any mounted composer for immediate state sync (deduped by kind+id).
      attachTo(session, ref)
      if (!touch() && typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('theuth:focus-composer'))
      }
      return { target: 'existing-chat', leaf: chatLeaf, session, sent: false, ref }
    }
  }

  // 2. Otherwise open a new chat beside the deck (or navigate to `/new` on mobile / paneless).
  seedChatDraft('', ref, prompt)

  if (panes.ws && !isMobileLayout()) {
    const draft = newDraft()
    const anchor =
      opts.deckLeaf ??
      (panes.selected && panes.leaves.includes(panes.selected) ? panes.selected : null) ??
      panes.leaves[0] ??
      ''
    placeView(anchor, draft, 'right', chatSpec(draft))
    panes.select(draft)
    if (!touch() && typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('theuth:focus-composer'))
    }
    return { target: 'new-chat', leaf: draft, session: null, sent: false, ref }
  }

  opts.navigate?.('/new')
  if (!touch() && typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent('theuth:focus-composer'))
  }
  return { target: 'new-chat', leaf: null, session: null, sent: false, ref }
}
