import { readFileSync } from 'node:fs'
import { expect, test } from 'vitest'

// The hook's own test mounts it directly; nothing else would notice App.tsx stop using it (or grow a second,
// divergent copy of the popout-closed handling), and then closing a popped-out CLI window would leave its shell running.
const app = readFileSync(new URL('../App.tsx', import.meta.url), 'utf8')

test('App.tsx runs the popout cleanup through the hook, which owns the shell end', () => {
  expect(app).toContain('useNodeTerminalPopoutCleanup(')
  expect(app).not.toMatch(/\bonPopoutClosed\b/)
  expect(app).not.toContain('shell_close')
  expect(app).not.toMatch(/\bendPoppedShell\b/)
})
