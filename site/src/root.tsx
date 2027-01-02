import './docs.css'
import type { SharedProps } from 'fumadocs-ui/components/dialog/search'
import { RootProvider } from 'fumadocs-ui/provider/react-router'
import { isRouteErrorResponse, Links, Meta, type MetaFunction, Outlet, Scripts, ScrollRestoration } from 'react-router'
import { lazy, type ReactNode, useEffect, useState } from 'react'
import { NotFound } from './components/not-found'

const UMAMI_SCRIPT_SRC = 'https://analytics.privatebase.io/script.js'
const UMAMI_WEBSITE_ID = __UMAMI_WEBSITE_ID__
const UMAMI_DOMAINS = __UMAMI_DOMAINS__

const STORE_EVENTS: Record<string, string> = {
  'apps.apple.com': 'app_store_link_clicked',
  'testflight.apple.com': 'testflight_link_clicked',
}

/** Fire-and-forget Umami download & store click events (mirrors arxiph.com contract; no-op without window.umami). */
function useUmamiDownloads() {
  useEffect(() => {
    const track = (name: string, data: Record<string, string>) => {
      try {
        window.umami?.track(name, data)
      } catch {
        // Ignore tracker errors so navigation is never affected.
      }
    }
    const onClick = (e: MouseEvent) => {
      if (e.type === 'auxclick' && e.button !== 1) return
      const el = e.target instanceof Element ? e.target.closest('a[href], button, [data-dl-platform]') : null
      if (!el || el.getAttribute('aria-disabled') === 'true') return
      const source = window.location.pathname
      const platform = el.getAttribute('data-dl-platform')
      if (platform) {
        const data: Record<string, string> = {
          platform: platform === 'browser-extension' ? 'browser' : platform,
          source,
        }
        const version = el.getAttribute('data-dl-version')
        if (version) data.version = version
        track('download', data)
        return
      }
      if (el instanceof HTMLAnchorElement) {
        const store = STORE_EVENTS[el.hostname]
        if (store) track(store, { source })
      }
    }
    document.addEventListener('click', onClick, true)
    document.addEventListener('auxclick', onClick, true)
    return () => {
      document.removeEventListener('click', onClick, true)
      document.removeEventListener('auxclick', onClick, true)
    }
  }, [])
}

const DocsSearchDialog = lazy(() => import('./components/search'))

/** Loaded on the first ⌘K, not with the homepage: the search client and index builder are ~400 KB of JS. Fumadocs
 *  mounts the dialog up front, so it stays unrendered (and its chunk unfetched) until search first opens. */
function SearchDialog(props: SharedProps) {
  const [opened, setOpened] = useState(false)
  if (props.open && !opened) setOpened(true)
  return opened ? <DocsSearchDialog {...props} /> : null
}

export const meta: MetaFunction = () => [
  { title: 'theuth: it keeps working when you stop' },
  {
    name: 'description',
    content: 'Give theuth a goal in the evening and step away. It works on your own computer, checks its work and asks when it needs you. Wake up to a report.',
  },
  { property: 'og:title', content: 'theuth: it keeps working when you stop' },
  {
    property: 'og:description',
    content: 'A personal AI for people with more to do than hours. Hand it a goal at night, answer its questions from your phone and wake up to work that is done.',
  },
  { property: 'og:image', content: 'https://theuth.io/og.jpg' },
  { property: 'og:url', content: 'https://theuth.io' },
  { name: 'twitter:card', content: 'summary' },
]

/**
 * Mirrors the OS colour scheme onto `html.dark` before first paint: styles.css tokens already follow
 * `prefers-color-scheme`, Fumadocs' `dark:` utilities and shiki's dual themes key off the class.
 */
const THEME = `(m=>{const s=()=>document.documentElement.classList.toggle('dark',m.matches);s();m.addEventListener('change',s)})(matchMedia('(prefers-color-scheme: dark)'))`

export function Layout({ children }: { children: ReactNode }) {
  return (
    <html lang="en" suppressHydrationWarning>
      <head>
        <meta charSet="UTF-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
        <meta name="color-scheme" content="dark light" />
        <link rel="icon" href="/icon.svg" type="image/svg+xml" />
        <link rel="apple-touch-icon" href="/apple-touch-icon.png" />
        <Meta />
        <Links />
        {UMAMI_WEBSITE_ID ? (
          <script
            defer
            src={UMAMI_SCRIPT_SRC}
            data-website-id={UMAMI_WEBSITE_ID}
            data-domains={UMAMI_DOMAINS || undefined}
            data-do-not-track="true"
            data-exclude-search="true"
            data-exclude-hash="true"
          />
        ) : null}
        <script dangerouslySetInnerHTML={{ __html: THEME }} />
      </head>
      <body>
        <RootProvider theme={{ enabled: false }} search={{ SearchDialog }}>
          {children}
        </RootProvider>
        <ScrollRestoration />
        <Scripts />
      </body>
    </html>
  )
}

export default function Root() {
  useUmamiDownloads()
  return <Outlet />
}

export function ErrorBoundary({ error }: { error: unknown }) {
  if (isRouteErrorResponse(error) && error.status === 404) return <NotFound />
  const detail = isRouteErrorResponse(error)
    ? `${error.status} ${error.statusText}`
    : error instanceof Error
      ? error.message
      : 'Something went wrong.'
  return (
    <main className="mx-auto flex min-h-screen w-full max-w-2xl flex-col justify-center px-6 py-24">
      <p className="index">error</p>
      <h1 className="display mt-4 text-5xl">Something broke</h1>
      <p className="mt-6 text-fg-2">{detail}</p>
      <p className="mt-10 flex gap-3">
        <a className="btn" href="/">
          Home
        </a>
        <a className="btn" href="/docs">
          Docs
        </a>
      </p>
    </main>
  )
}
