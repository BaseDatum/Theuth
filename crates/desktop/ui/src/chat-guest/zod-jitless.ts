// The chat host's CSP has no `unsafe-eval`: json-render's zod schemas must not JIT-compile, and zod must not probe
// `Function('')` (a CSP violation report) either. Modules under `GuestChatApp` parse schemas while they load, so this
// runs as `main.tsx`'s first import, before any of them.

import { z } from 'zod'

z.config({ jitless: true })
