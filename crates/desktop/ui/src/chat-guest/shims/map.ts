// Design 251 §7 lane 3: the guest bundle swaps every app-coupled module (owner RPC, stores, tiles, Tauri) for a
// standalone shim. Keys and values are paths under `src/`; `vite.chat-guest.config.ts` applies the map and
// `bundle-graph.test.ts` walks the import graph through it to prove no owner RPC module is reachable.

export const GUEST_SHIMS: Readonly<Record<string, string>> = {
  // Pan/zoom frame without the tile, file-save and RPC hooks (the MCP App's standalone frame) and without the
  // language label above the diagram.
  'components/chat/DiagramFrame.tsx': 'chat-guest/shims/DiagramFrame.tsx',
  // ELK in-thread (no worker script fetch under the chat host's CSP).
  'lib/diagram/elk.ts': 'mcp-app/shims/elk.ts',
  // The owner's notices store → the guest page's own transient line.
  'lib/notify.ts': 'chat-guest/shims/notify.ts',
  // Links open only as https/mailto in a new tab; no tiles, no deep links.
  'lib/open-link.ts': 'chat-guest/shims/open-link.ts',
  // OpenUI fence without `Open as app` (publish_app is owner RPC).
  'components/chat/surface/OpenUIFenceImpl.tsx': 'chat-guest/shims/OpenUIFenceImpl.tsx',
  // Plain code excerpts: the owner's highlights through the full shiki bundle (every grammar).
  'components/chat/surface/Excerpt.tsx': 'chat-guest/shims/Excerpt.tsx',
  // 3D views read files through owner RPC; guests get a placeholder.
  'components/model3d/Model3DView.tsx': 'chat-guest/shims/Model3DView.tsx',
  'components/model3d/Scene3DView.tsx': 'chat-guest/shims/Model3DView.tsx',
}

/** Module paths (under `src/`) the guest bundle must never contain. */
export const FORBIDDEN = /^(rpc\/|lib\/rpc(\.|\/)|store\/|lib\/owner\.|lib\/engine-call\.)/
