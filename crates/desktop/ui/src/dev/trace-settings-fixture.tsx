// Settings › General › App › Diagnostics (the Interaction trace switch + Copy trace), dev only: `bunx vite` then open
// `/src/dev/trace-settings-fixture.html` (dark; `?light` for light; `?on` starts with the trace switched on and a few records).
// The real app shell and router at `/settings/app` on a fake engine (`dev/webkit/real-app.tsx`).
import { trace } from '@/lib/trace'
import { bootRealApp, query, sessionRow } from './webkit/real-app'

if (query.has('on')) localStorage.setItem('theuth.trace', '1')
else localStorage.removeItem('theuth.trace')
bootRealApp({ chat: 'qa', path: '/settings/app', rows: [sessionRow('qa', { title: 'QA run' })] })
if (query.has('on')) {
  trace('menu.select', { item: 'open-in-cli', session: 'qachild' })
  trace('cli.enter', { session: 'qachild', hasClient: true })
}
setTimeout(() => Object.assign(window, { __ready: true }), 1500)
