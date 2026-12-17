// Design 251 §7: the guest's diagram frame is the MCP App's standalone one (pan/zoom, copy SVG; no tile, file-save or
// RPC hooks) without the language label ("mermaid", "sequence", …) its header shows: a guest reads the diagram, not
// the fence it came from.

import type { ComponentProps } from 'react'
import { DiagramFrame as Standalone } from '@/mcp-app/shims/DiagramFrame'

export function DiagramFrame(props: ComponentProps<typeof Standalone>) {
  return <Standalone {...props} label="" />
}
