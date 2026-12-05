import { TOPICS, type TopicEvent, type TopicKey } from '@/rpc/bindings/client'
import { receiveTopic } from '@/rpc/bindings/receive'

type TopicTables = { knownTopicVariants: Map<string, ReadonlySet<string> | null>; legacy: Record<string, TopicKey | null> }
let tables: TopicTables | undefined
/** Built on first use, not at module top level: `TOPICS` is an import and may be uninitialised while this module evaluates. */
function topicTables(): TopicTables {
  if (tables) return tables
  const knownTopicVariants = new Map<string, ReadonlySet<string> | null>()
  // Only unambiguous old tags can identify a topic. Collisions stay deliberately unrouted.
  const legacy: Record<string, TopicKey | null> = Object.create(null)
  for (const [key, variants] of Object.entries(TOPICS)) {
    knownTopicVariants.set(key, variants.length ? new Set(variants) : null)
    for (const type of variants) legacy[type] = Object.hasOwn(legacy, type) ? null : key as TopicKey
  }
  return (tables = { knownTopicVariants, legacy })
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function readTopic(value: unknown, malformed: () => void): TopicEvent | undefined {
  if (!isRecord(value)) { malformed(); return }
  const { topic, version, event } = value
  if (typeof topic !== 'string' || typeof version !== 'number' || !Number.isInteger(version) || version <= 0) {
    malformed()
    return
  }
  const key = `${topic}@${version}`
  const variants = topicTables().knownTopicVariants.get(key)
  if (variants === undefined) return
  if (!isRecord(event)) { malformed(); return }
  if (variants !== null) {
    const type = event.type
    if (typeof type !== 'string') { malformed(); return }
    if (!variants.has(type)) return
  }
  // Only routing discriminants are validated; owner payload validation stays on the server.
  return { key, event: receiveTopic(key, event) } as TopicEvent
}

export function readLegacy(value: unknown, malformed: () => void): TopicEvent | undefined {
  if (!isRecord(value) || typeof value.type !== 'string') { malformed(); return }
  const { legacy } = topicTables()
  const key = Object.hasOwn(legacy, value.type) ? legacy[value.type] : undefined
  if (!key) return
  return { key, event: receiveTopic(key, value) } as TopicEvent
}
