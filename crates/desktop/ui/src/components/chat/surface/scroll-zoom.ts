import { createContext, useContext } from 'react'

/**
 * Where a plain wheel over a diagram must scroll the text instead of zooming the diagram: the chat read in the session
 * view (`pane-leaf` sets it for the workspace's chat panes, which is the session route and `/workspace`). A diagram in a
 * tile or a popped-out window, a whiteboard card, the fullscreen view and the artifact view keep wheel-zooms. The
 * transcript's own default is `false` (today's behaviour), so every host that does not opt in is untouched.
 */
export const ScrollZoomNeedsModifier = createContext(false)
export const useScrollZoomNeedsModifier = (): boolean => useContext(ScrollZoomNeedsModifier)
