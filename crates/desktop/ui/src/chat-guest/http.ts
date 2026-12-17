// Design 251 §3: `POST /c/api/open` and `POST /c/api/join`. The token and key travel only in JSON bodies, never in a
// URL; no cookies, no referrer, no cache.

import type { ApiError, JoinOk, OpenOk } from './types'

export type Result<T> = { ok: true; value: T } | { ok: false; error: ApiError | { error: 'network' } }

async function post<T>(path: string, body: unknown): Promise<Result<T>> {
  let res: Response
  try {
    res = await fetch(path, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
      credentials: 'omit',
      referrerPolicy: 'no-referrer',
      cache: 'no-store',
    })
  } catch {
    return { ok: false, error: { error: 'network' } }
  }
  let json: unknown = null
  try {
    json = await res.json()
  } catch {
    // An HTML error page or empty body from a proxy: classified by status below.
  }
  if (res.ok && json) return { ok: true, value: json as T }
  const err = json as ApiError | null
  if (err && typeof err.error === 'string') return { ok: false, error: err }
  if (res.status === 404) return { ok: false, error: { error: 'gone' } }
  if (res.status === 429) return { ok: false, error: { error: 'rate_limited' } }
  return { ok: false, error: { error: 'network' } }
}

export const openShare = (token: string) => post<OpenOk>('/c/api/open', { token })

export const joinShare = (token: string, key: string | null, name: string) => post<JoinOk>('/c/api/join', { token, key, name })
