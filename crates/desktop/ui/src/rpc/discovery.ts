import { z } from 'zod'
import { SUBSCRIPTIONS, type MethodMap, type TopicKey } from '@/rpc/bindings/client'

const protocol = z.object({ major: z.number().int().nonnegative(), minor: z.number().int().nonnegative() }).passthrough()
export const capabilitiesSchema = z.object({
  serverVersion: z.string(), protocolVersion: protocol,
  schemaHash: z.string().regex(/^[a-f0-9]{64}$/), plugins: z.array(z.object({ name: z.string() }).passthrough()),
}).passthrough()
const schema = z.union([z.boolean(), z.record(z.string(), z.unknown())])
export const documentSchema = z.object({
  openrpc: z.literal('1.3.2'),
  info: z.object({ title: z.string(), version: z.string() }).passthrough(),
  methods: z.array(z.object({ name: z.string(), params: z.array(z.object({ name: z.string(), required: z.boolean(), schema }).passthrough()), result: z.object({ schema, 'x-theuth-receiverSchema': schema }).passthrough() }).passthrough()),
  components: z.object({ schemas: z.record(z.string(), schema) }).passthrough(),
  'x-theuth': z.object({
    protocolVersion: protocol,
    plugins: z.array(z.string()),
    events: z.array(z.object({ topic: z.string(), version: z.number().int().positive(), schema, receiverSchema: schema }).passthrough()),
    subscriptions: z.array(z.object({ subscribe: z.string(), unsubscribe: z.string(), notification: z.string(), itemSchema: schema, receiverSchema: schema }).passthrough()),
  }).passthrough(),
}).passthrough()
export type Capabilities = z.infer<typeof capabilitiesSchema>
export type DiscoveryDocument = z.infer<typeof documentSchema>
export type Discovery = {
  phase: 'connecting' | 'discovering' | 'ready' | 'legacy' | 'failed'
  capabilities: Capabilities | null
  document: DiscoveryDocument | null
  unavailable: ReadonlySet<string>
  error?: string
}
export const disconnected = (): Discovery => ({ phase: 'connecting', capabilities: null, document: null, unavailable: new Set() })
export const ready = (d: Discovery): boolean => d.phase === 'ready' || d.phase === 'legacy'

export class UnsupportedCapability extends Error {
  constructor(readonly capability: string) {
    super(`This engine does not support ${capability}`)
    this.name = 'UnsupportedCapability'
  }
}

/** Panel-owned requirements; discovery is support metadata, never authorization. */
export type Requirements = {
  methods?: readonly (keyof MethodMap)[]
  topics?: readonly TopicKey[]
  fields?: readonly { method: keyof MethodMap; parameter?: string; path: readonly string[]; value?: string | number | boolean }[]
}
type IndexedDiscovery = {
  methods: Map<string, DiscoveryDocument['methods'][number]>
  subscriptions: Map<string, DiscoveryDocument['x-theuth']['subscriptions'][number]>
  topics: Set<string>
}

const discoveryIndex = new WeakMap<Discovery, IndexedDiscovery>()

function getDiscoveryIndex(d: Discovery, doc: DiscoveryDocument): IndexedDiscovery {
  let index = discoveryIndex.get(d)
  if (index) return index
  const methods = new Map<string, DiscoveryDocument['methods'][number]>()
  for (let i = 0; i < doc.methods.length; i++) {
    const m = doc.methods[i]!
    methods.set(m.name, m)
  }
  const subscriptions = new Map<string, DiscoveryDocument['x-theuth']['subscriptions'][number]>()
  const subs = doc['x-theuth'].subscriptions
  for (let i = 0; i < subs.length; i++) {
    const s = subs[i]!
    subscriptions.set(s.subscribe, s)
  }
  const topics = new Set<string>()
  const events = doc['x-theuth'].events
  for (let i = 0; i < events.length; i++) {
    const e = events[i]!
    topics.add(`${e.topic}@${e.version}`)
  }
  index = { methods, subscriptions, topics }
  discoveryIndex.set(d, index)
  return index
}

function supportsMethodIndexed(d: Discovery, index: IndexedDiscovery, name: string): boolean {
  if (d.unavailable.has(name) || !index.methods.has(name)) return false
  if (!Object.hasOwn(SUBSCRIPTIONS, name)) return true
  const expected = SUBSCRIPTIONS[name as keyof typeof SUBSCRIPTIONS]
  const stream = index.subscriptions.get(name)
  return stream?.notification === expected.notification && stream.unsubscribe === expected.unsubscribe &&
    !d.unavailable.has(stream.unsubscribe) && index.methods.has(stream.unsubscribe)
}

export function supportsTopic(d: Discovery, key: TopicKey): boolean {
  if (!ready(d) || !d.document) return false
  const index = getDiscoveryIndex(d, d.document)
  return supportsMethodIndexed(d, index, 'subscribe_topics') && index.topics.has(key)
}

export function supports(d: Discovery, required: Requirements): boolean {
  if (d.phase === 'legacy') {
    if (required.fields?.length) return false
    if (required.methods) {
      for (let i = 0; i < required.methods.length; i++) {
        if (d.unavailable?.has(required.methods[i]!)) return false
      }
    }
    return true
  }
  const usable = d.phase === 'ready' || ((d.phase === 'connecting' || d.phase === 'discovering') && d.document !== null)
  if (!usable || !d.document) return false
  const doc = d.document
  const index = getDiscoveryIndex(d, doc)
  if (required.methods) {
    for (let i = 0; i < required.methods.length; i++) {
      if (!supportsMethodIndexed(d, index, required.methods[i]!)) return false
    }
  }
  if (required.topics?.length) {
    if (!supportsMethodIndexed(d, index, 'subscribe_topics')) return false
    for (let i = 0; i < required.topics.length; i++) {
      if (!index.topics.has(required.topics[i]!)) return false
    }
  }
  if (required.fields) {
    for (let i = 0; i < required.fields.length; i++) {
      const field = required.fields[i]!
      if (!supportsMethodIndexed(d, index, field.method)) return false
      const endpoint = index.methods.get(field.method)!
      const root = field.parameter === undefined ? endpoint.result.schema : endpoint.params.find(p => p.name === field.parameter)?.schema
      if (!hasField(doc, root, field.path, field.value)) return false
    }
  }
  return true
}
function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}
/** Field names (or `*` for array items), through refs and combiners; not a payload validator. */
function hasField(doc: DiscoveryDocument, root: unknown, path: readonly string[], value: unknown): boolean {
  const seen = new Set<string>()
  const at = (node: unknown, index: number): boolean => {
    if (node === true) return index === path.length && value === undefined
    if (!object(node)) return false
    if (typeof node.$ref === 'string') {
      const key = `${node.$ref}@${index}`
      if (!seen.has(key)) {
        seen.add(key)
        const found = at(doc.components.schemas[node.$ref.slice(21)], index)
        seen.delete(key)
        if (found) return true
      }
    }
    if (index === path.length) {
      if (value === undefined || node.const === value || (Array.isArray(node.enum) && node.enum.includes(value))) return true
    } else {
      if (object(node.properties) && Object.hasOwn(node.properties, path[index]!) && at(node.properties[path[index]!], index + 1)) return true
      if (path[index] === '*' && node.items !== undefined && (Array.isArray(node.items) ? node.items.some(s => at(s, index + 1)) : at(node.items, index + 1))) return true
    }
    return ['allOf', 'anyOf', 'oneOf'].some(key => Array.isArray(node[key]) && node[key].some(s => at(s, index)))
  }
  return at(root, 0)
}
const REF_MAP_KEYS = ['properties', 'patternProperties', 'definitions', '$defs'] as const
const REF_CHILD_KEYS = ['allOf', 'anyOf', 'oneOf', 'items', 'additionalProperties', 'additionalItems', 'not', 'contains', 'if', 'then', 'else'] as const

function isSchemaValue(value: unknown): value is boolean | Record<string, unknown> {
  return typeof value === 'boolean' || object(value)
}

function isNonNegativeInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0
}

function isPositiveInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value > 0
}

export function validateDocument(value: unknown): DiscoveryDocument {
  if (!object(value) || value.openrpc !== '1.3.2') throw new Error('Invalid discovery document')
  const info = value.info
  if (!object(info) || typeof info.title !== 'string' || typeof info.version !== 'string') throw new Error('Invalid discovery info')
  const methods = value.methods
  if (!Array.isArray(methods)) throw new Error('Invalid discovery methods')
  const components = value.components
  if (!object(components) || !object(components.schemas)) throw new Error('Invalid discovery components')
  const schemas = components.schemas
  for (const key in schemas) {
    if (Object.hasOwn(schemas, key) && !isSchemaValue(schemas[key])) throw new Error('Invalid discovery schema')
  }
  const ext = value['x-theuth']
  if (!object(ext)) throw new Error('Invalid discovery x-theuth')
  const pv = ext.protocolVersion
  if (!object(pv) || !isNonNegativeInt(pv.major) || !isNonNegativeInt(pv.minor)) throw new Error('Invalid discovery protocolVersion')
  const plugins = ext.plugins
  if (!Array.isArray(plugins)) throw new Error('Invalid discovery plugins')
  const pluginSet = new Set<string>()
  for (let i = 0; i < plugins.length; i++) {
    const p = plugins[i]
    if (typeof p !== 'string') throw new Error('Invalid discovery plugin')
    if (pluginSet.has(p)) throw new Error('Duplicate discovery identity')
    pluginSet.add(p)
  }
  const events = ext.events
  if (!Array.isArray(events)) throw new Error('Invalid discovery events')
  const eventSet = new Set<string>()
  for (let i = 0; i < events.length; i++) {
    const e = events[i]
    if (!object(e) || typeof e.topic !== 'string' || !isPositiveInt(e.version) || !isSchemaValue(e.schema) || !isSchemaValue(e.receiverSchema)) {
      throw new Error('Invalid discovery event')
    }
    const id = `${e.topic}@${e.version}`
    if (eventSet.has(id)) throw new Error('Duplicate discovery identity')
    eventSet.add(id)
  }
  const subscriptions = ext.subscriptions
  if (!Array.isArray(subscriptions)) throw new Error('Invalid discovery subscriptions')
  const subSet = new Set<string>()
  for (let i = 0; i < subscriptions.length; i++) {
    const s = subscriptions[i]
    if (
      !object(s) ||
      typeof s.subscribe !== 'string' ||
      typeof s.unsubscribe !== 'string' ||
      typeof s.notification !== 'string' ||
      !isSchemaValue(s.itemSchema) ||
      !isSchemaValue(s.receiverSchema)
    ) {
      throw new Error('Invalid discovery subscription')
    }
    if (subSet.has(s.subscribe)) throw new Error('Duplicate discovery identity')
    subSet.add(s.subscribe)
  }
  const methodSet = new Set<string>()
  for (let i = 0; i < methods.length; i++) {
    const m = methods[i]
    if (!object(m) || typeof m.name !== 'string' || !Array.isArray(m.params) || !object(m.result)) {
      throw new Error('Invalid discovery method')
    }
    if (!isSchemaValue(m.result.schema) || !isSchemaValue(m.result['x-theuth-receiverSchema'])) {
      throw new Error('Invalid discovery method result')
    }
    if (methodSet.has(m.name)) throw new Error('Duplicate discovery identity')
    methodSet.add(m.name)
    const paramSet = new Set<string>()
    for (let j = 0; j < m.params.length; j++) {
      const p = m.params[j]
      if (!object(p) || typeof p.name !== 'string' || typeof p.required !== 'boolean' || !isSchemaValue(p.schema)) {
        throw new Error('Invalid discovery param')
      }
      if (paramSet.has(p.name)) throw new Error('Duplicate discovery identity')
      paramSet.add(p.name)
    }
  }
  const refs = (s: unknown): void => {
    if (Array.isArray(s)) {
      for (let i = 0; i < s.length; i++) refs(s[i])
      return
    }
    if (!object(s)) return
    if ('$ref' in s && (typeof s.$ref !== 'string' || !s.$ref.startsWith('#/components/schemas/') || !Object.hasOwn(schemas, s.$ref.slice(21)))) {
      throw new Error('Invalid discovery reference')
    }
    for (let i = 0; i < REF_MAP_KEYS.length; i++) {
      const map = s[REF_MAP_KEYS[i]!]
      if (map !== undefined && object(map)) {
        for (const k in map) {
          if (Object.hasOwn(map, k)) refs(map[k])
        }
      }
    }
    for (let i = 0; i < REF_CHILD_KEYS.length; i++) {
      const child = s[REF_CHILD_KEYS[i]!]
      if (child !== undefined) refs(child)
    }
  }
  for (const key in schemas) {
    if (Object.hasOwn(schemas, key)) refs(schemas[key])
  }
  for (let i = 0; i < methods.length; i++) {
    const method = methods[i] as Record<string, unknown>
    const params = method.params as Record<string, unknown>[]
    for (let j = 0; j < params.length; j++) refs(params[j]!.schema)
    const result = method.result as Record<string, unknown>
    refs(result.schema)
    refs(result['x-theuth-receiverSchema'])
  }
  for (let i = 0; i < events.length; i++) {
    const event = events[i] as Record<string, unknown>
    refs(event.schema)
    refs(event.receiverSchema)
  }
  for (let i = 0; i < subscriptions.length; i++) {
    const sub = subscriptions[i] as Record<string, unknown>
    refs(sub.itemSchema)
    refs(sub.receiverSchema)
  }
  return value as DiscoveryDocument
}

/** Extract the already-canonical cached document without rounding JSON number tokens
 * (Rust hashes `0.0`, while JSON.parse/stringify would change it to `0`). */
export function rawResult(text: string): string {
  let depth = 0, quoted = false, escaped = false, start = -1, keyStart = -1, key = ''
  for (let i = 0; i < text.length; i++) {
    const c = text[i]
    if (quoted) {
      if (escaped) escaped = false
      else if (c === '\\') escaped = true
      else if (c === '"') { quoted = false; if (depth === 1 && start < 0) key = JSON.parse(text.slice(keyStart, i + 1)) as string }
      continue
    }
    if (start >= 0 && depth === 1 && (c === ',' || c === '}')) return text.slice(start, i).trim()
    if (c === '"') { quoted = true; keyStart = i }
    else if (c === '{' || c === '[') depth++
    else if (c === '}' || c === ']') depth--
    else if (c === ':' && depth === 1 && key === 'result') start = i + 1
  }
  throw new Error('Missing raw discovery result')
}
export async function verifyHash(raw: string, expected: string): Promise<void> {
  const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(raw))
  const hash = Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('')
  if (hash !== expected) throw new Error('Discovery content hash mismatch')
}
