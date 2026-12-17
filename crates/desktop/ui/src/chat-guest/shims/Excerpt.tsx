// Guest shim for `components/chat/surface/Excerpt.tsx` (design 251 §7): the owner's excerpt highlights through
// `@streamdown/code`, whose full shiki bundle (every grammar, ~9 MB) would dominate a single-file page. The MCP App's
// plain excerpt renders the same props without it.

import type { z } from 'zod'
import type { excerptProps } from '@/components/chat/surface/catalog'

export { ExcerptMcp as Excerpt, VISIBLE_ROWS } from '@/mcp-app/ExcerptMcp'
export type ExcerptProps = z.infer<typeof excerptProps>
