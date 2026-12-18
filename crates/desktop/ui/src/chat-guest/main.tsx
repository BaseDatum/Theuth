// Design 251 §3: the guest page served at `chat.<name>.<domain>/c/` — one single-file bundle (no external assets, so
// the chat host's CSP can pin it by script hash), the chat view and composer only, no owner RPC.

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { z } from 'zod'
import './styles.css'
import { GuestChatApp } from './GuestChatApp'

// The chat host's CSP has no `unsafe-eval`: json-render's zod schemas must not JIT-compile.
z.config({ jitless: true })

// Light/dark follow the guest's system; mermaid and the fence renderers read the `.dark` class.
const dark = matchMedia('(prefers-color-scheme: dark)')
const applyTheme = () => document.documentElement.classList.toggle('dark', dark.matches)
applyTheme()
dark.addEventListener('change', applyTheme)

const root = document.getElementById('root')
if (root) {
  createRoot(root).render(
    <StrictMode>
      <GuestChatApp />
    </StrictMode>,
  )
}
