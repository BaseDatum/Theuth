import { Check, Copy } from 'lucide-react'
import { type ComponentProps, useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { copyToClipboard } from '@/lib/code-copy'
import { cn } from 'cn'

export type CopyButtonProps = {
  /** Text to copy, or a getter invoked on click so editors can read live content. */
  text: string | (() => string)
  className?: string
  label?: string
  title?: string
} & Pick<ComponentProps<'button'>, 'onMouseDown'>

/** Ghost icon button that writes `text` to the clipboard and shows a check mark for 2 s. */
export function CopyButton({ text, className, label = 'Copy code', title = 'Copy', onMouseDown }: CopyButtonProps) {
  const [done, setDone] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current)
    },
    [],
  )
  const copy = async () => {
    const value = typeof text === 'function' ? text() : text
    if (!(await copyToClipboard(value))) return
    setDone(true)
    if (timer.current !== null) clearTimeout(timer.current)
    timer.current = setTimeout(() => {
      timer.current = null
      setDone(false)
    }, 2000)
  }
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-sm"
      className={cn('text-fg-tertiary', className)}
      aria-label={label}
      title={title}
      data-copied={done ? '' : undefined}
      onMouseDown={onMouseDown}
      onClick={() => void copy()}
    >
      {done ? <Check className="size-3.5" aria-hidden /> : <Copy className="size-3.5" aria-hidden />}
    </Button>
  )
}
