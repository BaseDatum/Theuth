// Design 251 §7 lane 3: single-file Vite config for the chat-share guest page. Emits one self-contained HTML file
// (every script and style inline, no external asset, so the chat host's CSP can pin the script by hash) that
// `just chat-guest-bundle` writes to `crates/chatshare/assets/guest.html` (gzipped into `t` by the crate's `build.rs`).
// Modelled on `vite.mcp-app.config.ts`; the shim map lives in `src/chat-guest/shims/map.ts` so the import-graph test
// walks exactly what this build resolves.

import { fileURLToPath } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig, normalizePath, type Plugin } from 'vite'
import { viteSingleFile } from 'vite-plugin-singlefile'
import { inlineSafeScripts, refuseParserRewrites } from './src/chat-guest/inline-script'
import { FORBIDDEN, GUEST_SHIMS } from './src/chat-guest/shims/map'

const src = normalizePath(fileURLToPath(new URL('./src', import.meta.url)))
const html = fileURLToPath(new URL('./chat-guest.html', import.meta.url))
const outDir = fileURLToPath(new URL('./dist-chat-guest', import.meta.url))
const apps = normalizePath(fileURLToPath(new URL('../../../packages/apps', import.meta.url)))

const shims: Record<string, string> = Object.fromEntries(Object.entries(GUEST_SHIMS).map(([from, to]) => [`${src}/${from}`, `${src}/${to}`]))

/** Swap app-coupled modules for the guest shims however callers import them, and fail the build if any owner RPC
 * module, binding or app store is still reached (the bundle must not carry them; design 251 §7). */
function guestShims(): Plugin {
  return {
    name: 'theuth:chat-guest-shims',
    enforce: 'pre',
    async resolveId(source, importer, options) {
      const resolved = await this.resolve(source, importer, { ...options, skipSelf: true })
      if (!resolved) return null
      const shim = shims[normalizePath(resolved.id.split('?')[0] ?? resolved.id)]
      // A shim may import the module it replaces; every other importer gets the shim.
      return shim && shim !== (importer && normalizePath(importer)) ? shim : null
    },
    load(id) {
      const clean = normalizePath(id.split('?')[0] ?? id)
      if (clean.startsWith(`${src}/`) && FORBIDDEN.test(clean.slice(src.length + 1)))
        this.error(`chat-guest bundle reached ${clean.slice(src.length + 1)}: shim its importer in src/chat-guest/shims/map.ts`)
      return null
    },
  }
}

/** As `vite.config.ts`: every `@openuidev/*` import resolves to the one pinned copy under `packages/apps`. */
const openui = (): Plugin => ({
  name: 'theuth:openui-single-instance',
  enforce: 'pre',
  resolveId(source, importer, options) {
    if (!source.startsWith('@openuidev/')) return null
    if (importer && normalizePath(importer).startsWith(`${apps}/`)) return null
    return this.resolve(source, `${apps}/src/index.ts`, { ...options, skipSelf: true })
  },
})

export default defineConfig({
  // `inlineSafeScripts` escapes the raw controls the minifier leaves before `viteSingleFile` inlines the script, and
  // `refuseParserRewrites` (after it) fails the build on a page the HTML parser would change under the CSP hash.
  plugins: [
    guestShims(),
    openui(),
    react(),
    tailwindcss(),
    inlineSafeScripts(),
    viteSingleFile({ removeViteModuleLoader: true }),
    refuseParserRewrites(),
  ],
  resolve: {
    alias: [
      { find: '@', replacement: src },
      { find: /^@theuth\/apps$/, replacement: `${apps}/src/index.ts` },
      { find: /^@theuth\/apps\/renderer$/, replacement: `${apps}/src/renderer.tsx` },
      {
        find: /^@openuidev\/react-ui\/layered\/styles\/index\.css$/,
        replacement: `${apps}/node_modules/@openuidev/react-ui/dist/layered/styles/index.css`,
      },
    ],
    dedupe: ['react', 'react-dom', 'zod', 'zustand'],
  },
  // `public/` holds the desktop app's fonts, cues and boot theme; the guest page inlines everything it needs.
  publicDir: false,
  build: {
    outDir,
    emptyOutDir: true,
    target: 'safari17',
    cssCodeSplit: false,
    assetsInlineLimit: 100_000_000,
    chunkSizeWarningLimit: 100_000,
    rollupOptions: {
      input: html,
      // Non-ASCII in strings, templates and regexes as `\u` escapes: the hashed script bytes then do not depend on how
      // the page's text is decoded.
      output: { charset: 'ascii' },
    },
  },
})
