import { Link } from '@tanstack/react-router'
import { ChevronLeft } from 'lucide-react'
import type { ComponentType } from 'react'
import { itemLabel } from './labels'
import { AccessRequestInboxItem } from '@/components/environments/AccessRequestCard'
import { Button } from '@/components/ui/button'
import { isMacDesktop } from '@/lib/hotkeys'
import type { AttentionItem } from "@/rpc/bindings/method.roster.output"
import { ApprovalScreen } from './ApprovalScreen'
import { AskScreen } from './AskScreen'
import { DecisionScreen } from './DecisionScreen'
import { BlockedScreen, BudgetScreen, ContactFirstScreen, DoubleScreen, FinishedScreen, HandoffScreen, HireScreen, HomeScreen, NodeScreen, ResumeScreen, SecretScreen } from './PlainScreens'
import { ReviewScreen } from './ReviewScreen'
import { ShowScreen } from './ShowScreen'
import { ItemError } from './ItemError'
import { PluginInstallScreen } from './PluginInstallScreen'
import { Body, useResolved } from './shared'
import { ContextLine, Source } from './source'
import { Why } from './Why'
import { WebViewScreen } from './WebViewScreen'

/** 232 §24.2–§24.3: detail view for `env_access:<id>` items (routes away from generic ApprovalScreen). */
function AccessRequestScreen({ item }: { item: AttentionItem }) {
  const onResolved = useResolved(item)
  return (
    <Body>
      <Source item={item} />
      <ContextLine session={item.session} beforeMs={item.at_ms} />
      <div className="flex flex-col gap-1">
        <h1 className="text-xl font-semibold leading-snug md:text-2xl">{item.title}</h1>
        {item.detail && <p className="text-sm text-fg-secondary">{item.detail}</p>}
      </div>
      <AccessRequestInboxItem item={item} onResolved={onResolved} />
    </Body>
  )
}

const TITLE: Partial<Record<AttentionItem['kind'], string>> = { decision: 'Decision', review: 'Review', ask: 'Question', show: 'Shown to you', web_view: 'Web page', approval: 'Approval', double: 'Double', contact_first: 'First contact', finished: 'Session stopped', plugin: 'Plugin' }

/** 101 D7 / 104 A6: one screen per kind. */
const SCREEN: Record<AttentionItem['kind'], ComponentType<{ item: AttentionItem }>> = {
  decision: DecisionScreen,
  review: ReviewScreen,
  ask: AskScreen,
  show: ShowScreen,
  approval: ApprovalScreen,
  handoff: HandoffScreen,
  secret: SecretScreen,
  hire: HireScreen,
  budget: BudgetScreen,
  node: NodeScreen,
  home: HomeScreen,
  blocked: BlockedScreen,
  resume: ResumeScreen,
  double: DoubleScreen,
  finished: FinishedScreen,
  contact_first: ContactFirstScreen,
  web_view: WebViewScreen,
  plugin: PluginInstallScreen,
}

/** The selected item's screen (101 D7, 104 A6): every kind has one, under 207's "Why here". Under `md` a 52 px header with the back chevron. */
export function Screen({ item }: { item: AttentionItem }) {
  const isEnvAccess = item.id.startsWith('env_access:')
  // 183 review 1: a kind a newer engine sends (rail group Other) shows its title and detail.
  const Kind = isEnvAccess ? AccessRequestScreen : (SCREEN[item.kind] ?? HomeScreen)
  return (
    <>
      <header data-tauri-drag-region={isMacDesktop() || undefined} className="flex h-[52px] shrink-0 items-center gap-1 border-b border-border-subtle px-3 md:hidden">
        <Button asChild variant="ghost" size="icon-sm" aria-label="Back to inbox">
          <Link to="/attention" search={true}>
            <ChevronLeft />
          </Link>
        </Button>
        <h2 className="min-w-0 flex-1 truncate text-sm font-semibold">{isEnvAccess ? 'Access request' : (TITLE[item.kind] ?? itemLabel(item))}</h2>
      </header>
      <Why item={item} />
      <ItemError ids={[item.id]} className="shrink-0 border-b border-border-subtle bg-danger-bg px-4 py-2" />
      <Kind key={item.id} item={item} />
    </>
  )
}
