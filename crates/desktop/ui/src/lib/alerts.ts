// 155 §7.6 (D6): the engine decides *whether* an attention item alerts (`AttentionItem.alert`, already blanked by
// rpc for this connection's focused sessions and seen finishes); the desktop decides *how* — one system
// notification per `alert.id`.

import type { AttentionItem } from "@/rpc/bindings/method.roster.output"

export class AlertNotifier {
  private readonly seen = new Set<string>()

  /** `visible(session)`: the session is on screen in this window — never notify for it. */
  constructor(
    private readonly notify: (title: string, body: string) => void,
    private readonly visible: (session: string) => boolean,
  ) {}

  /** The attention list arrived: post one notification per unseen `alert.id`. */
  list(items: readonly AttentionItem[]): void {
    for (const i of items) {
      const alert = i.alert
      if (!alert || this.seen.has(alert.id)) continue
      this.seen.add(alert.id)
      if (i.session && this.visible(i.session)) continue
      this.notify(i.title, alert.why)
    }
  }
}
