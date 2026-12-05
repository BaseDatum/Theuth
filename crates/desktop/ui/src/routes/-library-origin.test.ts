import { describe, expect, test, vi } from 'vitest'

// Every destination a Library row opens must keep `?from=library` through its route's search validation, or the band
// (and Back restoring the Library's filter) silently vanishes on that page.
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), withCapability: (c: unknown) => c }))

type Validate = (s: Record<string, unknown>) => Record<string, unknown>
const ROUTES: [string, () => Promise<{ Route: unknown }>][] = [
  ['/artifacts/$callId', () => import('./artifacts.$callId')],
  ['/decks/$id', () => import('./decks_.$id')],
  ['/whiteboards/$id', () => import('./whiteboards_.$id')],
  ['/skills/$name', () => import('./skills.$name')],
  ['/meetings/$id', () => import('./meetings.$id')],
  ['/ask/$session', () => import('./ask_.$session')],
  ['/knowledge/$', () => import('./knowledge.$')],
  ['/notes/$id', () => import('./notes_.$id')],
  ['/notebooks/$id', () => import('./notebooks_.$id')],
  ['/meetings/briefs', () => import('./meetings.briefs')],
  ['/terminals/$id', () => import('./terminals_.$id')],
  ['/terminal/$engine/$shell', () => import('./terminal.$engine.$shell')],
]

/** The route's `validateSearch` function (the router's own option type is a union with schema validators). */
function validatorOf(route: unknown): Validate | undefined {
  if (typeof route !== 'object' || route === null || !('options' in route)) return undefined
  const { options } = route
  if (typeof options !== 'object' || options === null || !('validateSearch' in options)) return undefined
  return typeof options.validateSearch === 'function' ? (options.validateSearch as Validate) : undefined
}

describe('destination routes accept the Library origin', () => {
  test.each(ROUTES)('%s keeps from=library and drops other values', async (_path, load) => {
    const validateSearch = validatorOf((await load()).Route)
    expect(validateSearch).toBeTypeOf('function')
    expect(validateSearch!({ from: 'library' })).toMatchObject({ from: 'library' })
    expect(validateSearch!({ from: 'elsewhere' })).not.toHaveProperty('from')
    expect(validateSearch!({})).not.toHaveProperty('from')
  })

  test('/library accepts the remembered filter', async () => {
    const { Route } = await import('./library')
    expect(validatorOf(Route)!({ q: 'type:note x', sort: 'name' })).toEqual({ q: 'type:note x', sort: 'name' })
  })
})
