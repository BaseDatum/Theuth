// Subagent chat menu check, dev only: `bunx vite` then open `/src/dev/session-menu-child-fixture.html` (dark; `?light` for light).
// The real app shell and router (`dev/webkit/real-app.tsx`) at `/c/qachild`: the real `LiveSession` header with the real `SessionMenu`
// (⋯, "Session menu"), the sidebar listing `qa` and its subagent `qachild`; the engine is fake (`window.__shell` records `engine_shell`,
// `shell_input`, `shell_close`; `window.__events` what the page saw; `window.__calls` the rest). `?parent` opens the parent chat `qa`
// instead (the comparison); `?both` seats the parent beside the child, holding the focus, while the menu is the child's.
// Open in CLI opens a view tile on `/terminal/me/<shell>` (the real xterm `Terminal` on a fake stream). Press with `dev/webkit/wk.swift`.
import { usePanes } from '@/lib/panes'
import { bootRealApp, query, sessionRow } from './webkit/real-app'

const chat = query.has('parent') ? 'qa' : 'qachild'
bootRealApp({
  chat,
  rows: [sessionRow('qa', { title: 'QA run', project: 'theuth' }), sessionRow('qachild', { title: 'qachild', parent: 'qa' })],
})

const wait = setInterval(() => {
  if (!usePanes.getState().ws) return
  clearInterval(wait)
  // `?both`: the parent chat sits beside, and holds the focus, while the menu is the subagent's.
  if (query.has('both')) {
    usePanes.getState().place('qachild', 'qa', 'left')
    usePanes.getState().focus('qa')
  }
  setTimeout(() => Object.assign(window, { __ready: true }), 1200)
}, 100)
