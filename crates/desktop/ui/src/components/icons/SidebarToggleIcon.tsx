import type { SVGProps } from 'react'
import { cn } from '@/lib/utils'

export type SidebarToggleIconProps = Omit<SVGProps<SVGSVGElement>, 'children'> & {
  /** True when the sidebar is collapsed and pressing the button will expand/open it (chevrons point right). */
  collapsed?: boolean
  size?: number | string
  strokeWidth?: number | string
}

/**
 * Direction-aware wall + chevrons icon for the left sidebar collapse/expand toggle:
 * - expanded (`collapsed={false}`): left wall with chevrons pointing left
 * - collapsed (`collapsed={true}`): left wall with chevrons pointing right
 *
 * Pair with `group/sidebar-toggle` on the parent button for a subtle 2px hover nudge.
 */
export function SidebarToggleIcon({
  collapsed = false,
  size = 24,
  strokeWidth = 2,
  className,
  ...props
}: SidebarToggleIconProps) {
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
      data-icon="sidebar-toggle"
      data-collapsed={collapsed ? 'true' : 'false'}
      className={className}
      {...props}
    >
      <path d="M4 4v16" />
      <g
        className={cn(
          'motion-safe:transition-transform motion-safe:duration-150',
          collapsed
            ? 'motion-safe:group-hover/sidebar-toggle:translate-x-[2px]'
            : 'motion-safe:group-hover/sidebar-toggle:-translate-x-[2px]',
        )}
      >
        {collapsed ? (
          <>
            <path d="M9 7l5 5-5 5" />
            <path d="M15 7l5 5-5 5" opacity={0.45} />
          </>
        ) : (
          <>
            <path d="M14 7l-5 5 5 5" />
            <path d="M20 7l-5 5 5 5" opacity={0.45} />
          </>
        )}
      </g>
    </svg>
  )
}
