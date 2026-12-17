import type { ComponentType } from 'react'
import { AccessRequestInboxItem } from '@/components/environments/AccessRequestCard'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { ApprovalScreen } from './ApprovalScreen'
import { AskScreen } from './AskScreen'
import { DecisionScreen } from './DecisionScreen'
import { ItemError } from './ItemError'
import { BlockedScreen, BudgetScreen, ContactFirstScreen, DoubleScreen, FinishedScreen, HandoffScreen, HireScreen, HomeScreen, MailScreen, NodeScreen, ResumeScreen, SecretScreen } from './PlainScreens'
import { ContactMailScreen } from './ContactMailScreen'
import { PluginInstallScreen } from './PluginInstallScreen'
import { ReviewScreen } from './ReviewScreen'
import { AskHeader, Body, useResolved } from './shared'
import { ShowScreen } from './ShowScreen'
import { WebViewScreen } from './WebViewScreen'

/** 232 §24.2–§24.3: detail view for `env_access:<id>` items (routes away from generic ApprovalScreen). */
function AccessRequestScreen({ item }: { item: AttentionItem }) {
  const onResolved = useResolved(item)
  return (
    <Body>
      <AskHeader
        item={item}
        title={item.title}
        lead={item.detail ?? undefined}
      />
      <AccessRequestInboxItem item={item} onResolved={onResolved} />
    </Body>
  )
}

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
  contact_mail: ContactMailScreen,
  web_view: WebViewScreen,
  plugin: PluginInstallScreen,
  mail: MailScreen,
}

/**
 * The selected item's screen (101 D7, 104 A6, T-815 Variant B): every kind renders directly inside the
 * ReadingView shell (no duplicate mobile header and no separate Why band — Why lives in AskHeader).
 */
export function Screen({ item }: { item: AttentionItem }) {
  const isEnvAccess = item.id.startsWith('env_access:')
  // 183 review 1: a kind a newer engine sends (rail group Other) shows its title and detail.
  const Kind = isEnvAccess ? AccessRequestScreen : (SCREEN[item.kind] ?? HomeScreen)
  return (
    <>
      <ItemError ids={[item.id]} className="shrink-0 border-b border-border-subtle bg-danger-bg px-4 py-2" />
      <Kind key={item.id} item={item} />
    </>
  )
}
