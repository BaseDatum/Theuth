import type { SVGProps } from 'react'

export type FunctionIconProps = Omit<SVGProps<SVGSVGElement>, 'children'> & {
  size?: number | string
  strokeWidth?: number | string
}

const SCALE = 1.3
const TRANSLATE = 12 * (1 - SCALE)

/**
 * Unboxed "f" function glyph: the inner strokes of lucide `square-function` with no outer square,
 * enlarged and centred in the 24×24 viewBox while preserving the caller's stroke weight.
 */
export function FunctionIcon({
  size = 24,
  strokeWidth = 2,
  className,
  ...props
}: FunctionIconProps) {
  const numericStroke = typeof strokeWidth === 'number' ? strokeWidth : Number(strokeWidth)
  const scaledStroke = Number.isFinite(numericStroke) && numericStroke > 0 ? numericStroke / SCALE : strokeWidth
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      data-icon="function"
      className={className}
      {...props}
    >
      <g transform={`translate(${TRANSLATE} ${TRANSLATE}) scale(${SCALE})`} strokeWidth={scaledStroke}>
        <path d="M9 17c2 0 2.8-1 2.8-2.8V10c0-2 1-3.3 3.2-3" />
        <path d="M9 11.2h5.7" />
      </g>
    </svg>
  )
}
