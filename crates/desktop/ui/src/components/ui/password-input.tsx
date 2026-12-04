import * as React from 'react'
import { cn } from 'cn'
import { Eye, EyeOff } from 'lucide-react'
import { splitLayout } from '@/components/ui/dictation'
import { Input } from '@/components/ui/input'
import { SETTLE_MS } from '@/lib/viewport'

export type PasswordInputProps = Omit<React.ComponentProps<'input'>, 'type'> & {
  /** Scroll the input into the visual viewport on focus and software-keyboard resize (default true). */
  scrollOnFocus?: boolean
}

/**
 * Shared password input with an in-field reveal toggle (`Show password` / `Hide password`), a ≥ 40 px touch target,
 * focus-preserving press handling (`onPointerDown` / `onMouseDown` `preventDefault`) so tapping the eye icon does not
 * blur the input or dismiss the iOS software keyboard, and automatic `scrollIntoView` on focus / `visualViewport`
 * resize so the field stays visible above the keyboard.
 */
function PasswordInput({ className, ref, onFocus, onBlur, scrollOnFocus = true, disabled, ...props }: PasswordInputProps) {
  const [shown, setShown] = React.useState(false)
  const inputRef = React.useRef<HTMLInputElement | null>(null)
  const wasFocusedRef = React.useRef(false)
  const focusedRef = React.useRef(false)
  const rafRef = React.useRef(0)
  const settleRef = React.useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const clearTimers = React.useCallback(() => {
    if (rafRef.current) {
      cancelAnimationFrame(rafRef.current)
      rafRef.current = 0
    }
    if (settleRef.current !== undefined) {
      clearTimeout(settleRef.current)
      settleRef.current = undefined
    }
  }, [])

  const scrollVisible = React.useCallback(() => {
    if (!scrollOnFocus) return
    clearTimers()
    const run = () => {
      const el = inputRef.current
      if (!el || !focusedRef.current) return
      el.scrollIntoView?.({ block: 'center', inline: 'nearest' })
    }
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = 0
      run()
    })
    settleRef.current = setTimeout(run, SETTLE_MS)
  }, [clearTimers, scrollOnFocus])

  React.useEffect(() => {
    if (!scrollOnFocus) return
    const vv = typeof window !== 'undefined' ? window.visualViewport : null
    if (!vv) return
    const onResize = () => {
      if (focusedRef.current) scrollVisible()
    }
    vv.addEventListener('resize', onResize)
    return () => {
      vv.removeEventListener('resize', onResize)
      clearTimers()
    }
  }, [clearTimers, scrollOnFocus, scrollVisible])

  React.useEffect(() => clearTimers, [clearTimers])

  const [box, field] = splitLayout(className)
  const label = shown ? 'Hide password' : 'Show password'

  return (
    <div className={cn('relative flex w-full min-w-0 items-center', box)}>
      <Input
        ref={(el) => {
          inputRef.current = el
          if (typeof ref === 'function') ref(el)
          else if (ref) ref.current = el
        }}
        dictate={false}
        type={shown ? 'text' : 'password'}
        disabled={disabled}
        className={cn('pr-10', field)}
        onFocus={(e) => {
          focusedRef.current = true
          scrollVisible()
          onFocus?.(e)
        }}
        onBlur={(e) => {
          focusedRef.current = false
          clearTimers()
          onBlur?.(e)
        }}
        {...props}
      />
      <button
        type="button"
        aria-label={label}
        aria-pressed={shown}
        title={label}
        disabled={disabled}
        className="absolute top-1/2 right-0 flex size-10 min-h-10 min-w-10 -translate-y-1/2 items-center justify-center rounded-md text-fg-secondary transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none disabled:pointer-events-none disabled:opacity-50"
        onPointerDown={(e) => {
          wasFocusedRef.current = document.activeElement === inputRef.current
          e.preventDefault()
        }}
        onMouseDown={(e) => {
          wasFocusedRef.current = wasFocusedRef.current || document.activeElement === inputRef.current
          e.preventDefault()
        }}
        onClick={() => {
          const keepFocus = wasFocusedRef.current || document.activeElement === inputRef.current
          wasFocusedRef.current = false
          setShown((s) => !s)
          if (keepFocus) {
            const el = inputRef.current
            if (el && document.activeElement !== el) el.focus({ preventScroll: true })
          }
        }}
      >
        {shown ? <EyeOff className="size-4" aria-hidden /> : <Eye className="size-4" aria-hidden />}
      </button>
    </div>
  )
}

export { PasswordInput }
