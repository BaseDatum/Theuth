// Single source of truth for actions the backend refuses with NOT_NATIVE (or rejects at create time) on external
// ACP harness sessions. Every surface — new-chat options, session menu, message actions, composer toolbar, slash
// commands — checks here so unsupported controls hide or disable with one consistent tooltip.

export type NativeOnlyAction =
  | 'undo'
  | 'redo'
  | 'regenerate'
  | 'editTurn'
  | 'compact'
  | 'clear'
  | 'fork'
  | 'contextItems'
  | 'removeContext'
  | 'advisor'
  | 'sessionMemory'
  | 'budget'
  | 'toolset'
  | 'pinTitle'
  | 'talk'
  | 'harvest'
  | 'privateRetention'
  | 'cellPromote'
  | 'share'

export type SessionCapResult = {
  allowed: boolean
  reason: string | null
}

/** Whether `agent` names an external ACP harness (a non-empty string). */
export function isHarnessSession(agent: string | null | undefined): agent is string {
  return typeof agent === 'string' && agent.trim().length > 0
}

/** Standard tooltip / refusal copy for a native-only control on an external harness session. */
export function notAvailableReason(agent: string): string {
  return `not available for ${agent.trim()} sessions`
}

/** Check whether `action` is supported for a session running `agent` (`null` / `undefined` = native theuth). */
export function sessionCap(agent: string | null | undefined, _action: NativeOnlyAction): SessionCapResult {
  if (!isHarnessSession(agent)) return { allowed: true, reason: null }
  return { allowed: false, reason: notAvailableReason(agent) }
}

/** Capability view for a session's `agent`: `native`, `harness`, shared tooltip `reason`, and `can` / `why` checks. */
export function sessionCaps(agent: string | null | undefined) {
  const harness = isHarnessSession(agent) ? agent.trim() : null
  const native = harness === null
  const reason = harness ? notAvailableReason(harness) : null
  return {
    harness,
    native,
    reason,
    can: (action: NativeOnlyAction): boolean => sessionCap(harness, action).allowed,
    why: (action: NativeOnlyAction): string | null => sessionCap(harness, action).reason,
  }
}
