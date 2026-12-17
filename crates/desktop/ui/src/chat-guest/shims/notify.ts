// Guest shim for `@/lib/notify` (design 251 §7): same call shapes, no owner notices store. The page shows the latest
// notice in one transient line (`useGuestNotice`).

import { useSyncExternalStore } from 'react'

export type NoticeKind = 'info' | 'done' | 'warn' | 'error' | 'progress'
export type NoticeAction = { label: string; onClick: () => void }
export type NoticeOpts = { id?: string | number; description?: string; duration?: number; action?: NoticeAction; cancel?: NoticeAction }
export type GuestNotice = { id: number; kind: NoticeKind; text: string }

let current: GuestNotice | null = null
let seq = 0
let timer: ReturnType<typeof setTimeout> | undefined
const listeners = new Set<() => void>()
const changed = () => listeners.forEach((l) => l())

const emit =
  (kind: NoticeKind) =>
  (text: string, o: NoticeOpts = {}): number => {
    const id = ++seq
    current = { id, kind, text }
    clearTimeout(timer)
    timer = setTimeout(() => dismiss(id), Math.min(o.duration ?? 4000, 10_000))
    changed()
    return id
  }

function dismiss(id?: string | number): void {
  if (current && (id === undefined || id === current.id)) {
    current = null
    changed()
  }
}

const base = emit('info')

export const notify = Object.assign((text: string, o?: NoticeOpts) => base(text, o), {
  message: base,
  info: base,
  success: emit('done'),
  warning: emit('warn'),
  error: emit('error'),
  loading: emit('progress'),
  dismiss,
})

export function useGuestNotice(): GuestNotice | null {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    },
    () => current,
    () => null,
  )
}
