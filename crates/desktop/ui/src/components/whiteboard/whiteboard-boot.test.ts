import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

describe('whiteboard boot bundle isolation', () => {
  const view = readFileSync(new URL('./WhiteboardView.tsx', import.meta.url), 'utf8')
  const bodies = readFileSync(new URL('./canvas/cards/bodies.tsx', import.meta.url), 'utf8')

  it('WhiteboardView does not statically import NotePage (BlockNote), TerminalViewer (xterm), or CardSheet (Mermaid)', () => {
    expect(view).not.toMatch(/^import\s+[^\n]*from\s+['"]@\/components\/notes\/NotePage['"]/m)
    expect(view).not.toMatch(/^import\s+[^\n]*from\s+['"]@\/components\/chat\/TerminalViewer['"]/m)
    expect(view).not.toMatch(/^import\s+[^\n]*from\s+['"]\.\/CardSheet['"]/m)
    expect(view).not.toMatch(/^import\s+[^\n]*from\s+['"]\.\/ViewPicker['"]/m)
    expect(view).not.toMatch(/^import\s+[^\n]*from\s+['"]\.\/TasksPicker['"]/m)
  })

  it('card bodies do not statically import Attachments (which pulls MessageAssistant & Streamdown)', () => {
    expect(bodies).not.toMatch(/^import\s+[^\n]*from\s+['"]@\/components\/chat\/Attachments['"]/m)
  })
})
