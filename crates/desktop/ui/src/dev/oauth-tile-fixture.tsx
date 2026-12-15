import '@/openui-devtools-off'
import '@/styles.css'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { OauthTileHost } from '@/components/oauth/OauthTileHost'
import { Appearance } from '@/components/settings/Appearance'
import { PhoneStatusLine } from '@/components/status/PhoneStatusLine'
import { StatusBar } from '@/components/status/StatusBar'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { handleOauthTileEvent, resetOauthTiles } from '@/lib/oauth-tile'
import { useOauthTileSettings } from '@/lib/oauth-tile-settings'
import { useLinkSettings } from '@/lib/link-settings'
import { useWebViews } from '@/lib/web-views'

// Dev-only: /src/dev/oauth-tile-fixture.html?view=setting|tile|fallback|signed-in&theme=light|dark&ios=1
const query = new URLSearchParams(location.search)
const view = query.get('view') ?? 'setting'
const dark = query.get('theme') === 'dark'
const ios = query.get('ios') === '1'
document.documentElement.classList.toggle('dark', dark)
if (ios) {
  document.documentElement.dataset.container = 'ios'
  document.documentElement.style.setProperty('--safe-top', '59px')
  document.documentElement.style.setProperty('--safe-bottom', '34px')
}

resetOauthTiles()
useWebViews.setState({ views: {}, front: null })
useLinkSettings.setState({ inTile: false, error: null })
useOauthTileSettings.setState({ inTile: view !== 'setting', error: null })

const FLOW = 'oauth-0123456789ab'
const AUTH_URL = 'https://accounts.google.com/o/oauth2/v2/auth?client_id=theuth&response_type=code'
const FALLBACK_NOTICE =
  'google: the identity provider refused the embedded browser (disallowed_useragent); opened the sign-in in your browser instead'

if (view === 'tile') {
  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'google', url: AUTH_URL, phase: 'open' })
} else if (view === 'fallback') {
  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'google', url: AUTH_URL, phase: 'open' })
  handleOauthTileEvent({
    type: 'OauthTile',
    flow: FLOW,
    label: 'google',
    url: AUTH_URL,
    phase: 'fallback',
    notice: FALLBACK_NOTICE,
  })
} else if (view === 'signed-in') {
  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'anthropic', url: 'https://claude.ai/oauth/authorize', phase: 'open' })
  handleOauthTileEvent({ type: 'OauthTile', flow: FLOW, label: 'anthropic', url: 'https://claude.ai/oauth/authorize', phase: 'signed_in' })
}

const qc = new QueryClient()

function Fixture() {
  useEffect(() => {
    const sw = document.querySelector('button[aria-label="Sign-ins open in theuth\'s browser"]')
    if (view === 'setting' || view === 'fallback') {
      sw?.closest('section')?.scrollIntoView({ block: 'center' })
    }
    requestAnimationFrame(() => {
      document.documentElement.dataset.fixtureReady = '1'
    })
  }, [])
  return (
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <SidebarProvider>
          <div className="flex h-dvh w-full flex-col bg-background text-foreground [--statusbar-h:22px] max-md:[--statusbar-h:0px]">
            <main className="min-h-0 flex-1 overflow-y-auto px-4 py-6 md:px-10">
              <div className="mx-auto max-w-2xl space-y-6">
                <header className="space-y-1">
                  <h1 className="text-xl font-semibold tracking-tight">Appearance</h1>
                  <p className="text-sm text-fg-secondary">Interface, chat transcript, and in-app browser preferences.</p>
                </header>
                <Appearance />
              </div>
            </main>
            <OauthTileHost />
            <PhoneStatusLine guest />
            <StatusBar guest />
          </div>
        </SidebarProvider>
      </TooltipProvider>
    </QueryClientProvider>
  )
}

createRoot(document.getElementById('root')!).render(<Fixture />)
