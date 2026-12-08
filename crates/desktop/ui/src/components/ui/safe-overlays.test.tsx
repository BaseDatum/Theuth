import '../settings/test-dom'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { ImageLightbox } from '../editor/ImageLightbox'
import { AlertDialog, AlertDialogContent, AlertDialogDescription, AlertDialogTitle } from './alert-dialog'
import { CommandDialog, CommandInput } from './command'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from './dialog'
import { clearancePx, DESKTOP, PHONE_LANDSCAPE, PHONE_PORTRAIT, setInsets, type Edge } from './safe-chrome-contract'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from './sheet'

// The shared overlays carry the safe-area insets by default (87b3): every consumer is covered without edits.
// jsdom has no layout, so the assertion is the contract: the control's ancestors pad each edge from var(--safe-*),
// by exactly the simulated inset (never twice), and with the insets at 0px nothing is added.
let host: HTMLDivElement | null = null
let root: ReturnType<typeof createRoot> | null = null
let restore: (() => void) | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  host = root = null
  restore?.()
  restore = null
})

function mount(node: React.ReactNode, insets: Record<Edge, number>) {
  restore = setInsets(insets)
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => root!.render(node))
}

const slot = (name: string) => document.body.querySelector(`[data-slot="${name}"]`)!
const button = () => slot('sheet-content').querySelector('button[data-probe]')!

function sheet(side: 'top' | 'right' | 'bottom' | 'left', className: string) {
  return (
    <Sheet open>
      <SheetContent side={side} className={className} showCloseButton={false}>
        <SheetTitle>t</SheetTitle>
        <SheetDescription>d</SheetDescription>
        <button data-probe />
      </SheetContent>
    </Sheet>
  )
}

const clearances = (el: Element) => Object.fromEntries((['top', 'right', 'bottom', 'left'] as const).map((e) => [e, clearancePx(el, e)]))

describe('Sheet', () => {
  test.each([
    ['p-0', 'w-full gap-0 p-0 sm:max-w-[420px]'],
    ['px-0 pt-0', 'w-full px-0 pt-0'],
    ['no padding classes', 'w-full'],
    ['hand-rolled pt-[var(--safe-top)] (no double padding)', 'w-full p-0 pt-[var(--safe-top)]'],
  ])('full-width right panel, %s: clears all four insets once, portrait and landscape', (_n, cls) => {
    mount(sheet('right', cls), PHONE_PORTRAIT)
    expect(clearances(button())).toEqual(PHONE_PORTRAIT)
    act(() => root!.unmount())
    host!.remove()
    restore!()
    mount(sheet('right', cls), PHONE_LANDSCAPE)
    expect(clearances(button())).toEqual(PHONE_LANDSCAPE)
  })

  test('the caller padding stacks on top of the inset (pt-4 becomes 16px + the status bar)', () => {
    mount(sheet('right', 'w-full pt-4'), PHONE_PORTRAIT)
    expect(clearancePx(button(), 'top')).toBe(47 + 16)
  })

  test('a fixed-width left panel (the phone sidebar) keeps its inner edge free', () => {
    mount(sheet('left', 'w-(--sidebar-width) p-0'), PHONE_LANDSCAPE)
    expect(clearances(button())).toEqual({ top: 20, right: 0, bottom: 20, left: 47 })
  })

  test('a partial bottom sheet clears the home indicator and the sides, not the top', () => {
    mount(sheet('bottom', 'max-h-[75dvh] rounded-t-2xl p-0'), PHONE_PORTRAIT)
    expect(clearances(button())).toEqual({ top: 0, right: 0, bottom: 34, left: 0 })
    act(() => root!.unmount())
    host!.remove()
    restore!()
    mount(sheet('bottom', 'max-h-[75dvh] rounded-t-2xl p-0'), PHONE_LANDSCAPE)
    expect(clearances(button())).toEqual({ top: 0, right: 47, bottom: 20, left: 47 })
  })

  test.each(['top-0 h-band gap-0', 'h-[100dvh] gap-2 p-2', 'top-0 bottom-auto h-[var(--visible-band,100dvh)] p-0'])(
    'a screen-tall bottom sheet (%s) also clears the status bar',
    (cls) => {
      mount(sheet('bottom', cls), PHONE_PORTRAIT)
      expect(clearancePx(button(), 'top')).toBe(47 + (cls.includes('p-2') ? 8 : 0))
    },
  )

  test('a top sheet clears the status bar and the sides', () => {
    mount(sheet('top', 'p-0'), PHONE_LANDSCAPE)
    expect(clearances(button())).toEqual({ top: 20, right: 47, bottom: 0, left: 47 })
  })

  test.each(['right', 'left', 'bottom', 'top'] as const)('desktop (insets 0px): a %s sheet adds no padding', (side) => {
    mount(sheet(side, 'w-full p-0 top-0 h-band'), DESKTOP)
    expect(clearances(button())).toEqual({ top: 0, right: 0, bottom: 0, left: 0 })
  })
})

describe('Dialog', () => {
  const dialog = (cls: string) => (
    <Dialog open>
      <DialogContent className={cls} showCloseButton={false}>
        <DialogTitle>t</DialogTitle>
        <DialogDescription>d</DialogDescription>
        <button data-probe />
      </DialogContent>
    </Dialog>
  )
  const probe = () => slot('dialog-content').querySelector('button[data-probe]')!

  test('a centred dialog is unchanged: no inset padding (it already sits below the status bar)', () => {
    mount(dialog('max-h-[85dvh] sm:max-w-lg'), PHONE_PORTRAIT)
    expect(slot('dialog-content').hasAttribute('data-safe-chrome')).toBe(false)
    expect(clearances(probe())).toEqual({ top: 0, right: 0, bottom: 0, left: 0 })
  })

  test('a phone-full dialog (top-0 h-band w-full max-w-none p-0) clears every inset', () => {
    mount(dialog('top-0 left-0 h-band w-full max-w-none translate-x-0 translate-y-0 rounded-none border-0 p-0'), PHONE_LANDSCAPE)
    expect(clearances(probe())).toEqual(PHONE_LANDSCAPE)
  })

  test('a phone-full dialog that kept the default p-6 stacks it on the inset', () => {
    mount(dialog('inset-0 h-dvh w-screen max-w-none'), PHONE_PORTRAIT)
    expect(clearancePx(probe(), 'top')).toBe(47 + 24)
  })

  test('the full-screen task-modal pattern (own pt-[var(--safe-top,0px)]) is not padded twice at the top', () => {
    mount(dialog('top-0 left-0 h-[var(--visible-band,100dvh)] w-full max-w-none p-0 pt-[var(--safe-top,0px)]'), PHONE_PORTRAIT)
    expect(clearancePx(probe(), 'top')).toBe(47)
    expect(clearancePx(probe(), 'bottom')).toBe(34)
  })

  test('desktop: a full-size dialog adds nothing', () => {
    mount(dialog('top-0 h-band w-full max-w-none p-0'), DESKTOP)
    expect(clearances(probe())).toEqual({ top: 0, right: 0, bottom: 0, left: 0 })
  })

  describe('default close button', () => {
    const withClose = (cls: string) => (
      <Dialog open>
        <DialogContent className={cls}>
          <DialogTitle>t</DialogTitle>
          <DialogDescription>d</DialogDescription>
        </DialogContent>
      </Dialog>
    )
    const close = () => slot('dialog-close').className.split(/\s+/)

    test('a stretched dialog offsets its close by the status-bar and side insets, as the sheet does', () => {
      mount(withClose('top-0 left-0 h-band w-full max-w-none translate-x-0 translate-y-0 rounded-none border-0 p-0'), PHONE_PORTRAIT)
      expect(close()).toContain('top-[calc(1rem+var(--safe-top,0px))]')
      expect(close()).toContain('right-[calc(1rem+var(--sc-right,var(--safe-right,0px)))]')
      expect(close()).not.toContain('top-4')
      expect(close()).not.toContain('right-4')
    })

    test('a centred dialog keeps top-4 right-4', () => {
      mount(withClose('max-h-[85dvh] sm:max-w-lg'), PHONE_PORTRAIT)
      expect(close()).toContain('top-4')
      expect(close()).toContain('right-4')
      expect(close().some((c) => c.includes('--safe-'))).toBe(false)
    })
  })
})

describe('AlertDialog', () => {
  const alert = (cls: string) => (
    <AlertDialog open>
      <AlertDialogContent className={cls}>
        <AlertDialogTitle>t</AlertDialogTitle>
        <AlertDialogDescription>d</AlertDialogDescription>
        <button data-probe />
      </AlertDialogContent>
    </AlertDialog>
  )
  const probe = () => slot('alert-dialog-content').querySelector('button[data-probe]')!

  test('centred: unchanged', () => {
    mount(alert(''), PHONE_PORTRAIT)
    expect(clearances(probe())).toEqual({ top: 0, right: 0, bottom: 0, left: 0 })
  })

  test('stretched over the screen: clears the insets', () => {
    mount(alert('top-0 h-band w-full max-w-none p-0'), PHONE_PORTRAIT)
    expect(clearances(probe())).toEqual(PHONE_PORTRAIT)
  })
})

describe('Command dialog', () => {
  test('is a Dialog: centred, so unchanged on a phone and on desktop', () => {
    mount(
      <CommandDialog open>
        <CommandInput placeholder="x" />
      </CommandDialog>,
      PHONE_PORTRAIT,
    )
    const content = slot('dialog-content')
    expect(content).not.toBeNull()
    expect(clearances(content.querySelector('input')!)).toEqual({ top: 0, right: 0, bottom: 0, left: 0 })
  })
})

describe('editor image lightbox (a fixed full-viewport portal)', () => {
  test.each([
    ['portrait', PHONE_PORTRAIT],
    ['landscape', PHONE_LANDSCAPE],
    ['desktop', DESKTOP],
  ] as const)('%s: the controls pill clears the insets once', (_n, insets) => {
    mount(<ImageLightbox open src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" name="a.png" onClose={vi.fn()} />, insets)
    const toolbar = document.body.querySelector('[data-image-lightbox] [role="toolbar"]')!
    expect(clearances(toolbar)).toEqual(insets)
  })
})
