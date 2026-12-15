import { createExtension } from '@blocknote/core'
import type { Node as PmNode } from 'prosemirror-model'
import { Plugin, PluginKey } from 'prosemirror-state'
import { Decoration, DecorationSet } from 'prosemirror-view'
import { TASK_KEY_TOKEN_RE } from '@/lib/task-keys'
import type { ResolvedKey } from '@/rpc/bindings/method.tasks.output'

type TaskKeyMap = Readonly<Record<string, ResolvedKey>>
type Meta = { resolved: TaskKeyMap }

export const taskKeyLinksPluginKey = new PluginKey<{ resolved: TaskKeyMap; decorations: DecorationSet }>('theuth-task-key-links')

const SKIP_NODES = new Set(['codeBlock', 'frontmatter'])

/** Collect all candidate task/item keys inside prose text nodes (skipping code blocks, frontmatter, code marks, and links). */
export function collectDocCandidateKeys(doc: PmNode): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  doc.descendants((node) => {
    if (SKIP_NODES.has(node.type.name)) return false
    if (!node.isText || !node.text) return true
    if (node.marks.some((m) => m.type.name === 'code' || m.type.name === 'link')) return true
    for (const m of node.text.matchAll(TASK_KEY_TOKEN_RE)) {
      const token = m[0]
      if (!seen.has(token)) {
        seen.add(token)
        out.push(token)
      }
    }
    return true
  })
  return out
}

/** Build inline decorations for resolved task/item keys in a ProseMirror doc. */
export function buildTaskKeyDecorations(doc: PmNode, resolved: TaskKeyMap): DecorationSet {
  if (Object.keys(resolved).length === 0) return DecorationSet.empty
  const decos: Decoration[] = []
  doc.descendants((node, pos) => {
    if (SKIP_NODES.has(node.type.name)) return false
    if (!node.isText || !node.text) return true
    if (node.marks.some((m) => m.type.name === 'code' || m.type.name === 'link')) return true
    for (const m of node.text.matchAll(TASK_KEY_TOKEN_RE)) {
      const token = m[0]
      const hit = resolved[token]
      if (!hit) continue
      const idx = m.index ?? 0
      const from = pos + idx
      const to = from + token.length
      const scheme = hit.kind === 'item' ? 'items' : 'tasks'
      decos.push(
        Decoration.inline(from, to, {
          class:
            'cursor-pointer rounded bg-layer-2/80 px-1 py-px font-mono text-[0.9em] font-medium text-fg-accent hover:bg-layer-2 hover:underline',
          'data-task-key-link': token,
          'data-task-key-href': `theuth://${scheme}/${encodeURIComponent(token)}`,
          title: hit.title ? `${token}: ${hit.title}` : token,
        }),
      )
    }
    return true
  })
  return DecorationSet.create(doc, decos)
}

export type ResolveKeysFn = (keys: string[]) => Promise<Record<string, ResolvedKey>>

/**
 * ProseMirror plugin that turns bare task/item keys (`T-12`, `T-7`) in a note into clickable
 * links whenever they resolve via `resolve_task_keys`. Unknown keys are never decorated.
 */
export function taskKeyLinksPlugin(getResolver: () => ResolveKeysFn | null): Plugin<{ resolved: TaskKeyMap; decorations: DecorationSet }> {
  return new Plugin({
    key: taskKeyLinksPluginKey,
    state: {
      init: () => ({ resolved: {}, decorations: DecorationSet.empty }),
      apply(tr, prev) {
        const meta = tr.getMeta(taskKeyLinksPluginKey) as Meta | undefined
        if (meta) {
          const resolved = { ...prev.resolved, ...meta.resolved }
          return { resolved, decorations: buildTaskKeyDecorations(tr.doc, resolved) }
        }
        if (tr.docChanged) {
          return { resolved: prev.resolved, decorations: buildTaskKeyDecorations(tr.doc, prev.resolved) }
        }
        return prev
      },
    },
    props: {
      decorations(state) {
        return taskKeyLinksPluginKey.getState(state)?.decorations ?? DecorationSet.empty
      },
    },
    view(view) {
      let alive = true
      const queried = new Set<string>()
      const scan = () => {
        const resolver = getResolver()
        if (!resolver) return
        const candidates = collectDocCandidateKeys(view.state.doc).filter((k) => !queried.has(k))
        if (candidates.length === 0) return
        for (const k of candidates) queried.add(k)
        void resolver(candidates)
          .then((map) => {
            if (!alive || Object.keys(map).length === 0) return
            view.dispatch(view.state.tr.setMeta(taskKeyLinksPluginKey, { resolved: map } satisfies Meta))
          })
          .catch(() => {
            for (const k of candidates) queried.delete(k)
          })
      }
      scan()
      return {
        update(v, prevState) {
          if (v.state.doc !== prevState.doc) scan()
        },
        destroy() {
          alive = false
        },
      }
    },
  })
}

/** BlockNote extension wiring `taskKeyLinksPlugin` into the live note editor. */
export function taskKeyLinksExtension(getResolver: () => ResolveKeysFn | null) {
  return createExtension(() => ({
    key: 'theuthTaskKeyLinks',
    prosemirrorPlugins: [taskKeyLinksPlugin(getResolver)],
  }))()
}
