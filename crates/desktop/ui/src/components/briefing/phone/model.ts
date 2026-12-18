// 248 §5.4 (`briefing-phone.html`): the pure parts of the phone briefing screen — the call line, the counts, the
// current item card (what theuth said, what you said, the read-back), the transcript lines linked to their items and
// which call keys show.

import { type BriefingState, type BriefingUtterance, currentUtterance, undoLeftMs } from '@/lib/briefing'
import { clock, currentChips, itemOrdinal, outcomeLine, statusLine } from '../model'

/** "Briefing · 1:48 · item 3 of 4" (the status replaces "Briefing" when paused or waiting on a read-back). */
export function callLine(st: BriefingState, now: number): string {
  const head = st.status === 'running' ? 'Briefing' : statusLine(st)
  const at = st.items[st.cursor]
  const ord = st.status !== 'done' && at ? itemOrdinal(st, at.item) : null
  return [head, clock(st.started_ms, now), ...(ord ? [`item ${ord.n} of ${ord.of}`] : [])].join(' · ')
}

/** "Done: 2 · Needs screen: 1 · Left: 1". */
export function phoneCounts(st: BriefingState): string {
  let done = 0
  let screen = 0
  let left = 0
  for (const i of st.items) {
    if (i.state === 'needs_screen') screen++
    else if (i.state === 'pending' || i.state === 'current') left++
    else done++
  }
  return `Done: ${done} · Needs screen: ${screen} · Left: ${left}`
}

/** The card in the middle of the call screen. */
export type PhoneCard = {
  item: string
  /** The newest item brief (or "tell me more"), as spoken. */
  say: string
  /** Your last answer to it, while it is still the current item. */
  you: string | null
  /** The read-back question waiting for yes/no. */
  readBack: string | null
  chips: string[]
}

const spoken = (u: BriefingUtterance): string => u.sentences.map((s) => s.text).join(' ')

/** The current item's card; `null` before the first item and once the briefing is done (the recap shows). */
export function currentCard(st: BriefingState): PhoneCard | null {
  if (st.status === 'done') return null
  const brief = [...st.said].reverse().find((u) => (u.kind === 'item' || u.kind === 'more') && u.item)
  if (!brief?.item) return null
  const last = currentUtterance(st)
  const readBack = st.status === 'awaiting_read_back' && last?.kind === 'read_back' ? spoken(last) : null
  const you = [...st.heard].reverse().find((h) => h.after_seq >= brief.seq)
  return { item: brief.item, say: spoken(brief), you: you?.transcript ?? null, readBack, chips: currentChips(st) }
}

/** One transcript line: a spoken sentence (`theuth`) or what was heard (`you`), with the item it is about. */
export type PhoneLine = { key: string; who: 'theuth' | 'you'; text: string; item: string | null; note?: string }

/** Everything said and heard, in order; heard lines follow the utterance they answered. */
export function transcriptLines(st: BriefingState): PhoneLine[] {
  const out: PhoneLine[] = []
  for (const u of st.said) {
    u.sentences.forEach((s, i) =>
      out.push({ key: `${u.seq}.${i}`, who: 'theuth', text: s.text, item: s.item ?? u.item ?? null }),
    )
    st.heard
      .filter((h) => h.after_seq === u.seq)
      .forEach((h, i) =>
        out.push({
          key: `${u.seq}.h${i}`,
          who: 'you',
          text: h.transcript,
          item: u.item ?? null,
          note: outcomeLine(h.outcome).text,
        }),
      )
  }
  return out
}

export type PhoneKey = 'mute' | 'undo' | 'skip' | 'pause' | 'resume' | 'queue' | 'end'

/** The call keys, mock order (mute · undo · skip · pause · queue · end); undo only while its window is open. */
export function phoneKeys(st: BriefingState, now: number): PhoneKey[] {
  const undo = undoLeftMs(st, now) > 0
  if (st.status === 'done') return [...(undo ? (['undo'] as const) : []), 'queue', 'end']
  return [
    'mute',
    ...(undo ? (['undo'] as const) : []),
    'skip',
    st.status === 'paused' ? 'resume' : 'pause',
    'queue',
    'end',
  ]
}
