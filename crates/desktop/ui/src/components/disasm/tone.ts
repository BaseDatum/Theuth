import type { Flow } from './api'

/** Mnemonic colour by control flow, theme tokens only: calls accent, branches warning, returns and traps danger. */
export function flowTone(flow: Flow): string {
  switch (flow) {
    case 'call':
    case 'indirect_call':
      return 'text-fg-accent'
    case 'jump':
    case 'cond_jump':
    case 'indirect_jump':
      return 'text-warning'
    case 'return':
    case 'interrupt':
    case 'stop':
      return 'text-danger'
    default:
      return ''
  }
}

const SPLIT = /^((?:(?:rep|repe|repz|repne|repnz|lock|notrack|bnd|xacquire|xrelease|data16)\s+)*\S+)\s*(.*)$/is

/** `"rep movsb byte ptr [rdi], ..."` → `["rep movsb", "byte ptr [rdi], ..."]`: prefixes stay with the mnemonic. */
export function splitInsn(text: string): [string, string] {
  const m = SPLIT.exec(text.trim())
  return m ? [m[1]!, m[2]!] : [text, '']
}

/** `"85ff"` → `"85 ff"`, cut at `max` bytes with an ellipsis. */
export function spacedBytes(bytes: string, max = 8): string {
  const pairs = bytes.match(/../g) ?? []
  return pairs.length > max ? `${pairs.slice(0, max).join(' ')} …` : pairs.join(' ')
}
