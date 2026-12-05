import { createContext, useContext } from 'react'

/**
 * Touch rows: a form that is a phone sheet provides `true`, and the popover rows it opens (`CommandItem`, `SelectItem`)
 * are 44 px tall. A popover renders in a portal, so the form's own `[&_button]:min-h-11` selector never reaches it;
 * React context does. Off by default, so no other surface changes.
 */
const TouchRows = createContext(false)

export const TouchRowsProvider = TouchRows.Provider
export const useTouchRows = (): boolean => useContext(TouchRows)
