// Dedicated single-file Vite config for the `ui://theuth/json-render.html` MCP App (design 246 §5).
// Emits one self-contained HTML file (bundled elkjs, zero external assets) that `just mcp-app-bundle`
// writes to `crates/mcp-server/assets/json-render.html` (gzipped into `t` by the crate's `build.rs`).

import { fileURLToPath } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig, normalizePath, type Plugin } from 'vite'
import { viteSingleFile } from 'vite-plugin-singlefile'

const src = normalizePath(fileURLToPath(new URL('./src', import.meta.url)))
const mcpAppHtml = fileURLToPath(new URL('./mcp-app.html', import.meta.url))
const outDir = fileURLToPath(new URL('./dist-mcp-app', import.meta.url))

/**
 * Swap app-coupled modules (Tauri/RPC/tile DiagramFrame, worker-based ELK, store-coupled snapshot-mode)
 * for standalone zero-egress MCP App shims regardless of whether callers used `@/` or relative paths.
 */
function mcpAppShims(): Plugin {
  const shims: Record<string, string> = {
    [`${src}/components/chat/DiagramFrame.tsx`]: `${src}/mcp-app/shims/DiagramFrame.tsx`,
    [`${src}/lib/diagram/elk.ts`]: `${src}/mcp-app/shims/elk.ts`,
    [`${src}/lib/snapshot-mode.ts`]: `${src}/mcp-app/shims/snapshot-mode.ts`,
  }
  return {
    name: 'theuth:mcp-app-shims',
    enforce: 'pre',
    async resolveId(source, importer, options) {
      if (importer && normalizePath(importer).startsWith(`${src}/mcp-app/shims/`)) return null
      const resolved = await this.resolve(source, importer, { ...options, skipSelf: true })
      if (!resolved) return null
      const clean = normalizePath(resolved.id.split('?')[0] ?? resolved.id)
      return shims[clean] ?? null
    },
  }
}

export default defineConfig({
  plugins: [mcpAppShims(), react(), tailwindcss(), viteSingleFile()],
  resolve: {
    alias: [{ find: '@', replacement: src }],
  },
  build: {
    outDir,
    emptyOutDir: true,
    target: 'safari17',
    cssCodeSplit: false,
    assetsInlineLimit: 100_000_000,
    rollupOptions: {
      input: mcpAppHtml,
    },
  },
})
