import { useQueries, useQuery } from '@tanstack/react-query'
import { Check, ChevronsUpDown, KeyRound, Keyboard, ListFilter, Sparkles, X } from 'lucide-react'
import { useMemo, useState } from 'react'
import { backendLabel, placeholderOf, valueRefs } from '@/components/library/secrets/labels'
import { Button } from '@/components/ui/button'
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
} from '@/components/ui/command'
import { Input } from '@/components/ui/input'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { queryKeys } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { MethodMap } from '@/rpc/bindings/client'
import type { Project } from '@/rpc/bindings/method.agent.output'
import type { McpStatusResult } from '@/rpc/bindings/method.mcp_2dserver.output'
import type { ConnInfo, ExtEntry, ListPage, SecretInfo, SecretsList } from '@/rpc/bindings/method.secrets.output'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { useMachineInventory } from './api'
import { inventoryKindLabel } from './helpers'
import type { InventoryItem, Primitive } from './types'

export const SCAN_MACHINE_HINT = 'Scan this machine in Settings › Environments › Machine for more suggestions'

export interface PickerOption {
  /** Exact wire/primitive value stored when selected. */
  value: string
  /** Primary display text (defaults to `value`). */
  label?: string
  /** Optional secondary line (note, detail, location, etc.). */
  description?: string
  /** Short right-aligned tag (e.g. `vault`, `AWS`, `connected`, `machine`). */
  badge?: string
  /** Group heading inside the command list. */
  group?: string
  /** Extra search terms matched by cmdk. */
  keywords?: string[]
}

export interface SecretPickerOption extends PickerOption {
  /** Unwrapped secret/entry name used to prefill ENV_KEY. */
  rawName: string
}

export interface LoginTemplateOption extends PickerOption {
  slug: string
  command: string
  check: string
  interactive: boolean
  device_code: boolean
}

/* -------------------------------------------------------------------------- */
/* Scoped RPC helpers (always follow enclosing MachineScope / useConnection)  */
/* -------------------------------------------------------------------------- */

function useScopedRpc() {
  const api = useConnection((s) => s.api)
  const client = useConnection((s) => s.client)
  const discovery = useConnection((s) => s.discovery)

  const canCall = (method: keyof MethodMap): boolean => {
    const supported = discovery.phase === 'legacy' || supports(discovery, { methods: [method], topics: [] })
    if (!supported) return false
    const hasApiMethod =
      api !== null && typeof (api as unknown as Record<string, unknown>)[method] === 'function'
    return hasApiMethod || client !== null
  }

  const call = <T,>(method: keyof MethodMap, args: unknown[] = []): Promise<T> => {
    if (api !== null) {
      const fn = (api as unknown as Record<string, unknown>)[method]
      if (typeof fn === 'function') {
        return (fn as (...a: unknown[]) => Promise<T>)(...args)
      }
    }
    if (client !== null) {
      return client.call<T>(method, args)
    }
    return Promise.reject(new Error(`${method} unavailable`))
  }

  return { canCall, call }
}

export function usePrimitiveInventory() {
  const query = useMachineInventory()
  const inventory = query.data ?? null
  const items = inventory?.items ?? []
  const isScanned = Boolean(inventory && (inventory.scanned_at_ms > 0 || items.length > 0))
  return {
    inventory,
    items,
    isScanned,
    isPending: query.isPending,
  }
}

/**
 * Fetch vault secret metadata (`list_secrets`) and ready external secret manager entries
 * (`list_secret_connections` + `list_external_secrets`). Never fetches or displays secret values.
 */
export function useSecretPickerOptions(enabled = true) {
  const { canCall, call } = useScopedRpc()
  const canLocal = enabled && canCall('list_secrets')
  const canExternal = enabled && canCall('list_secret_connections') && canCall('list_external_secrets')

  const vaultQuery = useQuery({
    enabled: canLocal,
    queryKey: queryKeys.secrets,
    queryFn: () => call<SecretsList>('list_secrets'),
    retry: false,
  })

  const connsQuery = useQuery({
    enabled: canExternal,
    queryKey: queryKeys.secretConnections,
    queryFn: () => call<ConnInfo[]>('list_secret_connections'),
    retry: false,
  })

  const readyConns = useMemo(
    () => (connsQuery.data ?? []).filter((c) => c.status.state === 'ready'),
    [connsQuery.data],
  )

  const externalQueries = useQueries({
    queries: readyConns.map((conn) => ({
      enabled: canExternal,
      queryKey: queryKeys.secretExternalList(conn.conn, '', false),
      queryFn: () =>
        call<ListPage>('list_external_secrets', [
          conn.conn,
          { query: null, cursor: null, deleted: false },
        ]),
      retry: false,
    })),
  })

  const options = useMemo(() => {
    const externalGroups = readyConns.map((conn, i) => ({
      conn,
      entries: externalQueries[i]?.data?.entries ?? [],
    }))
    return buildSecretOptions(vaultQuery.data?.secrets ?? [], externalGroups)
  }, [vaultQuery.data?.secrets, readyConns, externalQueries])

  const isLoading = vaultQuery.isPending && canLocal

  return { options, isLoading }
}

/** Fetch installed MCP servers via `mcp_status()` on the scoped engine. */
export function useMcpPickerOptions(inventoryItems: readonly InventoryItem[], enabled = true) {
  const { canCall, call } = useScopedRpc()
  const canStatus = enabled && canCall('mcp_status')

  const statusQuery = useQuery({
    enabled: canStatus,
    queryKey: ['mcp', 'status'],
    queryFn: () => call<McpStatusResult>('mcp_status'),
    retry: false,
  })

  const options = useMemo(
    () => buildMcpOptions(statusQuery.data, inventoryItems),
    [statusQuery.data, inventoryItems],
  )

  return { options, isLoading: statusQuery.isPending && canStatus }
}

/** Fetch project roots via `projects_list()` on the scoped engine for path suggestions. */
export function useProjectPathSuggestions(enabled = true) {
  const { canCall, call } = useScopedRpc()
  const canProjects = enabled && canCall('projects_list')

  const projectsQuery = useQuery({
    enabled: canProjects,
    queryKey: ['projects', 'list'],
    queryFn: () => call<Project[]>('projects_list'),
    retry: false,
  })

  return projectsQuery.data ?? []
}

/* -------------------------------------------------------------------------- */
/* Pure option builders & helpers (exported for unit tests)                   */
/* -------------------------------------------------------------------------- */

const ENV_KEY_RE = /^[A-Z][A-Z0-9_]{1,}$/
const AWS_REGION_RE = /\b((?:us|eu|ap|sa|ca|me|af|il|cn|us-gov)-[a-z]+-\d)\b/

/** Derive an ENV_KEY from a secret name or `{{secret:...}}` ref: uppercase, non `[A-Z0-9_]` -> `_`. */
export function secretNameToEnvKey(nameOrRef: string): string {
  let raw = nameOrRef.trim()
  const wrapped = /^\{\{secret:(.+)\}\}$/.exec(raw)
  if (wrapped) raw = wrapped[1] ?? raw
  // Strip `aws/<conn>/` or `bw/<conn>/` prefix if a raw external ref was passed directly.
  raw = raw.replace(/^(?:aws|bw)\/[^/]+\//, '')
  return raw
    .toUpperCase()
    .replace(/[^A-Z0-9_]/g, '_')
    .replace(/^_+|_+$/g, '')
    .replace(/_+/g, '_')
}

export function buildSecretOptions(
  vault: readonly Pick<SecretInfo, 'name' | 'note'>[],
  externalGroups: ReadonlyArray<{ conn: Pick<ConnInfo, 'conn' | 'backend'>; entries: readonly ExtEntry[] }> = [],
): SecretPickerOption[] {
  const out: SecretPickerOption[] = []
  const seen = new Set<string>()

  for (const s of vault) {
    const value = placeholderOf(s.name)
    if (seen.has(value)) continue
    seen.add(value)
    out.push({
      value,
      label: s.name,
      description: s.note || value,
      badge: 'vault',
      group: 'Vault secrets',
      keywords: [s.name, s.note, value].filter(Boolean),
      rawName: s.name,
    })
  }

  for (const { conn, entries } of externalGroups) {
    const groupLabel = `${backendLabel(conn.backend)} · ${conn.conn}`
    for (const entry of entries) {
      const refs = valueRefs(entry, conn.backend)
      const effectiveRefs =
        refs.length > 0
          ? refs
          : entry.kind === 'binary'
            ? []
            : [{ label: 'value', ref: entry.ref }]
      for (const vr of effectiveRefs) {
        const value = placeholderOf(vr.ref)
        if (seen.has(value)) continue
        seen.add(value)
        const suffix = vr.label !== 'value' ? ` · ${vr.label}` : ''
        const rawName = vr.label !== 'value' ? `${entry.name}_${vr.label}` : entry.name
        out.push({
          value,
          label: `${entry.name}${suffix}`,
          description: entry.location ? `${entry.location} · ${vr.ref}` : vr.ref,
          badge: backendLabel(conn.backend),
          group: groupLabel,
          keywords: [entry.name, entry.location, vr.ref, vr.label, conn.conn, value].filter(Boolean),
          rawName,
        })
      }
    }
  }

  return out
}

const COMMON_VAR_KEYS: readonly { key: string; description: string }[] = [
  { key: 'AWS_PROFILE', description: 'AWS CLI named profile' },
  { key: 'AWS_REGION', description: 'AWS region (e.g. us-east-1)' },
  { key: 'AWS_DEFAULT_REGION', description: 'Fallback AWS region' },
  { key: 'KUBECONFIG', description: 'Path to kubeconfig file' },
  { key: 'KUBE_CONTEXT', description: 'Kubernetes context name' },
  { key: 'GOOGLE_CLOUD_PROJECT', description: 'GCP project ID' },
  { key: 'CLOUDSDK_ACTIVE_CONFIG_NAME', description: 'gcloud named configuration' },
  { key: 'AZURE_SUBSCRIPTION_ID', description: 'Azure subscription ID' },
  { key: 'DOCKER_HOST', description: 'Docker daemon socket or URL' },
  { key: 'DOCKER_CONFIG', description: 'Docker config directory' },
  { key: 'GH_HOST', description: 'GitHub Enterprise hostname' },
  { key: 'GITHUB_TOKEN', description: 'GitHub token (prefer Secret primitive)' },
  { key: 'VAULT_ADDR', description: 'HashiCorp Vault server URL' },
  { key: 'TF_WORKSPACE', description: 'Terraform workspace name' },
  { key: 'NODE_ENV', description: 'Node.js runtime environment' },
  { key: 'RUST_LOG', description: 'Rust tracing/log filter' },
  { key: 'NO_PROXY', description: 'Comma-separated proxy bypass hosts' },
]

export function buildVarKeyOptions(items: readonly InventoryItem[]): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    if (!opt.value || seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  const hasKind = (k: string) => items.some((i) => i.kind === k)
  if (hasKind('aws_profile')) {
    add({
      value: 'AWS_PROFILE',
      description: `${items.filter((i) => i.kind === 'aws_profile').length} profile(s) on this machine`,
      badge: 'machine',
      group: 'From this machine',
    })
    add({
      value: 'AWS_REGION',
      description: 'AWS region for discovered profiles',
      badge: 'machine',
      group: 'From this machine',
    })
  }
  if (hasKind('kube_context')) {
    add({
      value: 'KUBE_CONTEXT',
      description: `${items.filter((i) => i.kind === 'kube_context').length} context(s) on this machine`,
      badge: 'machine',
      group: 'From this machine',
    })
    add({
      value: 'KUBECONFIG',
      description: 'Kubeconfig path from machine inventory',
      badge: 'machine',
      group: 'From this machine',
    })
  }
  if (hasKind('gcloud_config')) {
    add({
      value: 'CLOUDSDK_ACTIVE_CONFIG_NAME',
      description: `${items.filter((i) => i.kind === 'gcloud_config').length} gcloud config(s) on this machine`,
      badge: 'machine',
      group: 'From this machine',
    })
    add({
      value: 'GOOGLE_CLOUD_PROJECT',
      description: 'Google Cloud project ID',
      badge: 'machine',
      group: 'From this machine',
    })
  }
  if (hasKind('azure')) {
    add({
      value: 'AZURE_SUBSCRIPTION_ID',
      description: 'Azure subscription from machine inventory',
      badge: 'machine',
      group: 'From this machine',
    })
  }
  if (hasKind('docker_auth')) {
    add({
      value: 'DOCKER_HOST',
      description: 'Docker daemon endpoint',
      badge: 'machine',
      group: 'From this machine',
    })
    add({
      value: 'DOCKER_CONFIG',
      description: 'Docker credentials directory',
      badge: 'machine',
      group: 'From this machine',
    })
  }

  for (const item of items) {
    if (ENV_KEY_RE.test(item.name.trim())) {
      add({
        value: item.name.trim(),
        description: item.detail || inventoryKindLabel(item.kind),
        badge: 'machine',
        group: 'From this machine',
      })
    }
  }

  for (const c of COMMON_VAR_KEYS) {
    add({
      value: c.key,
      description: c.description,
      group: 'Common',
    })
  }

  return out
}

const COMMON_AWS_REGIONS = [
  'us-east-1',
  'us-east-2',
  'us-west-2',
  'eu-west-1',
  'eu-central-1',
  'ap-southeast-1',
  'ap-northeast-1',
] as const

/** Known non-secret values from the machine inventory for a given env var key. */
export function buildVarValueOptions(key: string, items: readonly InventoryItem[]): PickerOption[] {
  const k = key.trim().toUpperCase()
  if (!k) return []
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    if (!opt.value || seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  if (k === 'AWS_PROFILE') {
    for (const item of items) {
      if (item.kind === 'aws_profile' && item.name.trim()) {
        add({
          value: item.name.trim(),
          description: item.detail || 'AWS profile',
          badge: 'machine',
          group: 'AWS profiles',
        })
      }
    }
  } else if (k === 'AWS_REGION' || k === 'AWS_DEFAULT_REGION') {
    for (const item of items) {
      if (item.kind !== 'aws_profile') continue
      const m = AWS_REGION_RE.exec(item.detail)
      if (m?.[1]) {
        add({
          value: m[1],
          description: `from profile ${item.name}`,
          badge: 'machine',
          group: 'From this machine',
        })
      }
    }
    for (const r of COMMON_AWS_REGIONS) {
      add({ value: r, group: 'Common regions' })
    }
  } else if (k === 'KUBE_CONTEXT' || k === 'KUBECTL_CONTEXT') {
    for (const item of items) {
      if (item.kind === 'kube_context' && item.name.trim()) {
        add({
          value: item.name.trim(),
          description: item.detail || 'Kubernetes context',
          badge: 'machine',
          group: 'Kubernetes contexts',
        })
      }
    }
  } else if (k === 'KUBECONFIG') {
    for (const item of items) {
      if (item.kind !== 'kube_context') continue
      for (const p of item.paths) {
        if (p.trim()) {
          add({
            value: p.trim(),
            description: item.name,
            badge: 'machine',
            group: 'From this machine',
          })
        }
      }
    }
  } else if (k === 'CLOUDSDK_ACTIVE_CONFIG_NAME') {
    for (const item of items) {
      if (item.kind === 'gcloud_config' && item.name.trim()) {
        add({
          value: item.name.trim(),
          description: item.detail || 'gcloud configuration',
          badge: 'machine',
          group: 'Google Cloud configs',
        })
      }
    }
  } else if (k === 'GOOGLE_CLOUD_PROJECT') {
    for (const item of items) {
      if (item.kind !== 'gcloud_config') continue
      const proj = /project[=:\s]+([a-z][a-z0-9-]{4,30})/i.exec(item.detail)?.[1]
      if (proj) {
        add({
          value: proj,
          description: `from config ${item.name}`,
          badge: 'machine',
          group: 'From this machine',
        })
      } else if (item.name.trim() && item.name.trim() !== 'default') {
        add({
          value: item.name.trim(),
          description: item.detail || 'gcloud config',
          badge: 'machine',
          group: 'From this machine',
        })
      }
    }
  } else if (k === 'AZURE_SUBSCRIPTION_ID') {
    for (const item of items) {
      if (item.kind !== 'azure') continue
      const uuid = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i.exec(
        `${item.name} ${item.detail}`,
      )?.[0]
      if (uuid) {
        add({
          value: uuid,
          description: item.name,
          badge: 'machine',
          group: 'From this machine',
        })
      } else if (item.name.trim()) {
        add({
          value: item.name.trim(),
          description: item.detail || 'Azure',
          badge: 'machine',
          group: 'From this machine',
        })
      }
    }
  } else if (k === 'DOCKER_HOST') {
    for (const opt of buildSocketOptions(items)) {
      if (opt.value.includes('docker')) {
        add({
          value: opt.value.startsWith('unix://') ? opt.value : `unix://${opt.value}`,
          description: opt.description,
          badge: opt.badge,
          group: opt.group,
        })
      }
    }
  } else if (k === 'GH_HOST') {
    for (const item of items) {
      if (item.kind === 'git_host' && item.name.trim()) {
        add({
          value: item.name.trim(),
          description: item.detail || 'Git host',
          badge: 'machine',
          group: 'From this machine',
        })
      }
    }
  }

  return out
}

const COMMON_FILE_ENVS: readonly { key: string; description: string }[] = [
  { key: 'KUBECONFIG', description: 'Kubernetes client configuration' },
  { key: 'AWS_CONFIG_FILE', description: 'AWS CLI config file' },
  { key: 'AWS_SHARED_CREDENTIALS_FILE', description: 'AWS shared credentials file' },
  { key: 'GOOGLE_APPLICATION_CREDENTIALS', description: 'GCP service account JSON key' },
  { key: 'DOCKER_CONFIG', description: 'Docker CLI config directory/file' },
  { key: 'NPM_CONFIG_USERCONFIG', description: 'npm .npmrc file' },
  { key: 'PGPASSFILE', description: 'PostgreSQL password file' },
  { key: 'SSL_CERT_FILE', description: 'Custom CA bundle PEM' },
  { key: 'NODE_EXTRA_CA_CERTS', description: 'Extra CA certificates for Node.js' },
]

export function buildFileEnvOptions(items: readonly InventoryItem[]): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    if (!opt.value || seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  const hasKind = (k: string) => items.some((i) => i.kind === k)
  if (hasKind('kube_context')) {
    add({ value: 'KUBECONFIG', description: 'Kubernetes client configuration', badge: 'machine', group: 'From this machine' })
  }
  if (hasKind('aws_profile')) {
    add({ value: 'AWS_CONFIG_FILE', description: 'AWS CLI config file', badge: 'machine', group: 'From this machine' })
    add({ value: 'AWS_SHARED_CREDENTIALS_FILE', description: 'AWS shared credentials file', badge: 'machine', group: 'From this machine' })
  }
  if (hasKind('gcloud_config')) {
    add({ value: 'GOOGLE_APPLICATION_CREDENTIALS', description: 'GCP credentials JSON', badge: 'machine', group: 'From this machine' })
  }
  if (hasKind('docker_auth')) {
    add({ value: 'DOCKER_CONFIG', description: 'Docker config file', badge: 'machine', group: 'From this machine' })
  }

  for (const c of COMMON_FILE_ENVS) {
    add({ value: c.key, description: c.description, group: 'Common' })
  }

  return out
}

/** Suggest a sensible default env var when the user chooses a well-known config file. */
export function suggestEnvForFilename(filename: string): string {
  const lower = filename.trim().toLowerCase()
  if (lower.includes('kube')) return 'KUBECONFIG'
  if (lower === 'credentials' || lower.includes('aws') && lower.includes('cred')) return 'AWS_SHARED_CREDENTIALS_FILE'
  if (lower.includes('aws') && lower.includes('config')) return 'AWS_CONFIG_FILE'
  if (lower.endsWith('.json') && (lower.includes('gcp') || lower.includes('gcloud') || lower.includes('service-account'))) {
    return 'GOOGLE_APPLICATION_CREDENTIALS'
  }
  if (lower === '.npmrc' || lower === 'npmrc') return 'NPM_CONFIG_USERCONFIG'
  if (lower === '.pgpass' || lower === 'pgpass') return 'PGPASSFILE'
  return ''
}

export function isPathRecursive(glob: string): boolean {
  return glob.trim().endsWith('/**')
}

export function togglePathRecursive(glob: string, recursive: boolean): string {
  const trimmed = glob.trim()
  if (!trimmed) return ''
  const base = trimmed.replace(/\/\*\*$/, '').replace(/\/+$/, '') || '/'
  if (!recursive) return base
  return base === '/' ? '/**' : `${base}/**`
}

const PROJECT_PATH_KEYS = new Set([
  'cwd',
  'default_cwd',
  'path',
  'root',
  'repo_path',
  'dir',
  'directory',
  'workspace',
  'folder',
])

export function buildPathOptions(
  items: readonly InventoryItem[],
  projects: readonly Project[] = [],
): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    if (!opt.value || seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  for (const proj of projects) {
    if (proj.status === 'archived') continue
    for (const [k, raw] of Object.entries(proj.metadata ?? {})) {
      const val = raw.trim()
      if (!val) continue
      const looksLikePath = PROJECT_PATH_KEYS.has(k.toLowerCase()) || val.startsWith('/') || val.startsWith('~/')
      if (!looksLikePath || /^https?:\/\//i.test(val)) continue
      add({
        value: val,
        label: val,
        description: `Project: ${proj.name}`,
        badge: 'project',
        group: 'Project folders',
        keywords: [proj.name, val, k],
      })
    }
  }

  for (const item of items) {
    for (const rawPath of item.paths) {
      const p = rawPath.trim()
      if (!p) continue
      add({
        value: p,
        label: p,
        description: `${item.name} · ${inventoryKindLabel(item.kind)}`,
        badge: 'machine',
        group: 'From this machine',
        keywords: [p, item.name, item.kind, item.detail],
      })
    }
  }

  return out
}

function extractHostPort(raw: string, defaultPort = 443): string | null {
  const s = raw.trim()
  if (!s) return null
  const urlMatch = /^https?:\/\/([^/\s?#]+)/i.exec(s)
  if (urlMatch?.[1]) {
    const authority = urlMatch[1].replace(/^[^@]+@/, '')
    return authority.includes(':') ? authority : `${authority}:${defaultPort}`
  }
  const hostMatch = /\b((?:[a-z0-9-]+\.)+[a-z]{2,}(?::\d{2,5})?)\b/i.exec(s)
  if (hostMatch?.[1]) {
    const h = hostMatch[1]
    return h.includes(':') ? h : `${h}:${defaultPort}`
  }
  return null
}

const COMMON_HOSTS: readonly { rule: string; description: string }[] = [
  { rule: '*.amazonaws.com:443', description: 'AWS APIs' },
  { rule: '*.googleapis.com:443', description: 'Google Cloud APIs' },
  { rule: 'management.azure.com:443', description: 'Azure Resource Manager' },
  { rule: 'api.github.com:443', description: 'GitHub REST & GraphQL API' },
  { rule: 'github.com:443', description: 'GitHub web & git over HTTPS' },
  { rule: 'ghcr.io:443', description: 'GitHub Container Registry' },
  { rule: 'registry-1.docker.io:443', description: 'Docker Hub registry' },
  { rule: 'registry.npmjs.org:443', description: 'npm package registry' },
  { rule: 'pypi.org:443', description: 'Python Package Index' },
  { rule: 'crates.io:443', description: 'Rust crates registry' },
]

export function buildHostOptions(
  items: readonly InventoryItem[],
  primitives: readonly Primitive[],
): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    const norm = opt.value.trim().toLowerCase()
    if (!norm || seen.has(norm)) return
    seen.add(norm)
    out.push(opt)
  }

  // 1. Implied by other primitives in this environment
  for (const p of primitives) {
    if (p.kind === 'var' || p.kind === 'secret') {
      const k = p.key.toUpperCase()
      const val = p.kind === 'var' ? p.value : ''
      if (k.startsWith('AWS_')) {
        add({
          value: '*.amazonaws.com:443',
          description: `Implied by ${p.key}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
        const region = k.includes('REGION') && val.trim() ? val.trim() : AWS_REGION_RE.exec(val)?.[1]
        if (region) {
          add({
            value: `sts.${region}.amazonaws.com:443`,
            description: `AWS STS for ${region}`,
            badge: 'env',
            group: 'Suggested for this environment',
          })
        }
      } else if (k.startsWith('GOOGLE_') || k.startsWith('CLOUDSDK_')) {
        add({
          value: '*.googleapis.com:443',
          description: `Implied by ${p.key}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      } else if (k.startsWith('AZURE_')) {
        add({
          value: 'management.azure.com:443',
          description: `Implied by ${p.key}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
        add({
          value: 'login.microsoftonline.com:443',
          description: `Azure auth (implied by ${p.key})`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      } else if (k.startsWith('GITHUB_') || k.startsWith('GH_')) {
        const customHost = k === 'GH_HOST' ? extractHostPort(val) : null
        add({
          value: customHost ?? 'api.github.com:443',
          description: `Implied by ${p.key}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      } else if (k === 'VAULT_ADDR' && val) {
        const vh = extractHostPort(val, 8200)
        if (vh) {
          add({
            value: vh,
            description: 'Implied by VAULT_ADDR',
            badge: 'env',
            group: 'Suggested for this environment',
          })
        }
      } else if (k.startsWith('DOCKER_')) {
        add({
          value: 'registry-1.docker.io:443',
          description: `Implied by ${p.key}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
    } else if (p.kind === 'file') {
      const env = (p.env ?? '').toUpperCase()
      if (env === 'KUBECONFIG' || p.filename.toLowerCase().includes('kube')) {
        const serverMatches = p.content.matchAll(/server:\s*(https?:\/\/[^\s'"]+)/gi)
        for (const m of serverMatches) {
          const hp = extractHostPort(m[1] ?? '', 6443)
          if (hp) {
            add({
              value: hp,
              description: `Kubernetes API from ${p.filename}`,
              badge: 'env',
              group: 'Suggested for this environment',
            })
          }
        }
      }
      if (env.startsWith('AWS_')) {
        add({
          value: '*.amazonaws.com:443',
          description: `Implied by ${p.filename}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
      if (env === 'GOOGLE_APPLICATION_CREDENTIALS') {
        add({
          value: '*.googleapis.com:443',
          description: `Implied by ${p.filename}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
    } else if (p.kind === 'login') {
      const cmd = p.command.toLowerCase()
      if (cmd.includes('aws ')) {
        add({
          value: '*.amazonaws.com:443',
          description: `Implied by login ${p.name}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
      if (cmd.includes('gcloud ')) {
        add({
          value: '*.googleapis.com:443',
          description: `Implied by login ${p.name}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
      if (cmd.includes('az ')) {
        add({
          value: 'management.azure.com:443',
          description: `Implied by login ${p.name}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
      if (cmd.includes('gh ')) {
        add({
          value: 'api.github.com:443',
          description: `Implied by login ${p.name}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
      if (cmd.includes('docker ')) {
        add({
          value: 'registry-1.docker.io:443',
          description: `Implied by login ${p.name}`,
          badge: 'env',
          group: 'Suggested for this environment',
        })
      }
    }
  }

  // 2. From machine inventory
  for (const item of items) {
    if (item.kind === 'aws_profile') {
      add({
        value: '*.amazonaws.com:443',
        description: `AWS profile: ${item.name}`,
        badge: 'machine',
        group: 'From this machine',
      })
      const region = AWS_REGION_RE.exec(item.detail)?.[1]
      if (region) {
        add({
          value: `sts.${region}.amazonaws.com:443`,
          description: `AWS STS (${item.name} · ${region})`,
          badge: 'machine',
          group: 'From this machine',
        })
      }
    } else if (item.kind === 'kube_context') {
      const hp = extractHostPort(item.detail, 6443) ?? extractHostPort(item.name, 6443)
      if (hp) {
        add({
          value: hp,
          description: `Kubernetes context: ${item.name}`,
          badge: 'machine',
          group: 'From this machine',
        })
      }
    } else if (item.kind === 'docker_auth') {
      const hp = extractHostPort(item.name, 443) ?? extractHostPort(item.detail, 443)
      if (hp) {
        add({
          value: hp,
          description: `Container registry (${item.name})`,
          badge: 'machine',
          group: 'From this machine',
        })
      }
    } else if (item.kind === 'git_host') {
      const hp = extractHostPort(item.name, 443) ?? extractHostPort(item.detail, 443)
      if (hp) {
        add({
          value: hp,
          description: `Git host (${item.name})`,
          badge: 'machine',
          group: 'From this machine',
        })
      }
    } else if (item.kind === 'gcloud_config') {
      add({
        value: '*.googleapis.com:443',
        description: `Google Cloud config: ${item.name}`,
        badge: 'machine',
        group: 'From this machine',
      })
    } else if (item.kind === 'azure') {
      add({
        value: 'management.azure.com:443',
        description: `Azure: ${item.name}`,
        badge: 'machine',
        group: 'From this machine',
      })
    }
  }

  // 3. Common hosts
  for (const c of COMMON_HOSTS) {
    add({
      value: c.rule,
      description: c.description,
      group: 'Common endpoints',
    })
  }

  return out
}

export function buildMcpOptions(
  status: McpStatusResult | null | undefined,
  items: readonly InventoryItem[] = [],
): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    if (!opt.value || seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  if (status) {
    for (const name of status.connected ?? []) {
      add({
        value: name,
        description: 'Connected MCP server',
        badge: 'connected',
        group: 'Installed MCP servers',
      })
    }
    for (const name of status.connecting ?? []) {
      add({
        value: name,
        description: 'Connecting MCP server',
        badge: 'connecting',
        group: 'Installed MCP servers',
      })
    }
    for (const name of status.failed ?? []) {
      add({
        value: name,
        description: 'Installed (last connect failed)',
        badge: 'failed',
        group: 'Installed MCP servers',
      })
    }
  }

  for (const item of items) {
    if (item.kind === 'mcp_server' && item.name.trim()) {
      add({
        value: item.name.trim(),
        description: item.detail || 'Discovered on this machine',
        badge: 'machine',
        group: 'From this machine',
      })
    }
  }

  return out
}

function slugifyLogin(raw: string): string {
  return (
    raw
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 40) || 'login'
  )
}

export const LOGIN_TEMPLATES: readonly LoginTemplateOption[] = [
  {
    value: 'template:aws-sso',
    label: 'AWS SSO',
    description: 'aws sso login',
    badge: 'AWS',
    group: 'CLI templates',
    slug: 'aws-sso',
    command: 'aws sso login',
    check: 'aws sts get-caller-identity',
    interactive: true,
    device_code: false,
    keywords: ['aws', 'sso', 'amazon'],
  },
  {
    value: 'template:gcloud-auth',
    label: 'Google Cloud (gcloud auth)',
    description: 'gcloud auth login',
    badge: 'GCP',
    group: 'CLI templates',
    slug: 'gcloud-auth',
    command: 'gcloud auth login',
    check: 'gcloud auth list --filter=status:ACTIVE --format="value(account)"',
    interactive: true,
    device_code: false,
    keywords: ['gcloud', 'gcp', 'google'],
  },
  {
    value: 'template:az-login',
    label: 'Azure CLI (az login)',
    description: 'az login',
    badge: 'Azure',
    group: 'CLI templates',
    slug: 'az-login',
    command: 'az login',
    check: 'az account show',
    interactive: true,
    device_code: false,
    keywords: ['azure', 'az', 'microsoft'],
  },
  {
    value: 'template:kubectl-oidc',
    label: 'Kubernetes OIDC (kubelogin)',
    description: 'kubectl oidc-login get-token',
    badge: 'k8s',
    group: 'CLI templates',
    slug: 'kubectl-oidc',
    command: 'kubectl oidc-login get-token',
    check: 'kubectl auth whoami',
    interactive: true,
    device_code: false,
    keywords: ['kubectl', 'kubernetes', 'k8s', 'oidc', 'kubelogin'],
  },
  {
    value: 'template:gh-auth',
    label: 'GitHub CLI (gh auth)',
    description: 'gh auth login',
    badge: 'GitHub',
    group: 'CLI templates',
    slug: 'gh-auth',
    command: 'gh auth login',
    check: 'gh auth status',
    interactive: true,
    device_code: false,
    keywords: ['gh', 'github', 'git'],
  },
  {
    value: 'template:docker-login',
    label: 'Docker registry (docker login)',
    description: 'docker login',
    badge: 'Docker',
    group: 'CLI templates',
    slug: 'docker-login',
    command: 'docker login',
    check: 'docker info',
    interactive: true,
    device_code: false,
    keywords: ['docker', 'registry', 'container'],
  },
  {
    value: 'template:vault-login',
    label: 'HashiCorp Vault (vault login)',
    description: 'vault login',
    badge: 'Vault',
    group: 'CLI templates',
    slug: 'vault-login',
    command: 'vault login',
    check: 'vault token lookup',
    interactive: true,
    device_code: false,
    keywords: ['vault', 'hashicorp'],
  },
] as const

export function buildLoginTemplates(items: readonly InventoryItem[]): LoginTemplateOption[] {
  const out: LoginTemplateOption[] = []
  const seen = new Set<string>()
  const add = (opt: LoginTemplateOption) => {
    if (seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  for (const item of items) {
    const name = item.name.trim()
    if (!name) continue
    if (item.kind === 'aws_profile') {
      const slug = `aws-${slugifyLogin(name)}`
      add({
        value: `inv:${slug}`,
        label: `AWS SSO · ${name}`,
        description: `aws sso login --profile ${name}`,
        badge: 'machine',
        group: 'From this machine',
        slug,
        command: `aws sso login --profile ${name}`,
        check: `aws sts get-caller-identity --profile ${name}`,
        interactive: true,
        device_code: false,
        keywords: ['aws', 'sso', name, item.detail],
      })
    } else if (item.kind === 'gcloud_config') {
      const slug = `gcloud-${slugifyLogin(name)}`
      add({
        value: `inv:${slug}`,
        label: `gcloud · ${name}`,
        description: `gcloud auth login --configuration=${name}`,
        badge: 'machine',
        group: 'From this machine',
        slug,
        command: `gcloud auth login --configuration=${name}`,
        check: `gcloud auth print-access-token --configuration=${name}`,
        interactive: true,
        device_code: false,
        keywords: ['gcloud', 'gcp', name, item.detail],
      })
    } else if (item.kind === 'kube_context') {
      const slug = `kube-${slugifyLogin(name)}`
      add({
        value: `inv:${slug}`,
        label: `kubectl OIDC · ${name}`,
        description: `kubectl --context ${name} oidc-login get-token`,
        badge: 'machine',
        group: 'From this machine',
        slug,
        command: `kubectl --context ${name} oidc-login get-token`,
        check: `kubectl --context ${name} auth whoami`,
        interactive: true,
        device_code: false,
        keywords: ['kubectl', 'kube', 'oidc', name, item.detail],
      })
    } else if (item.kind === 'azure') {
      const slug = `az-${slugifyLogin(name)}`
      add({
        value: `inv:${slug}`,
        label: `Azure · ${name}`,
        description: 'az login',
        badge: 'machine',
        group: 'From this machine',
        slug,
        command: 'az login',
        check: 'az account show',
        interactive: true,
        device_code: false,
        keywords: ['azure', 'az', name, item.detail],
      })
    } else if (item.kind === 'docker_auth') {
      const slug = `docker-${slugifyLogin(name)}`
      add({
        value: `inv:${slug}`,
        label: `Docker · ${name}`,
        description: `docker login ${name}`,
        badge: 'machine',
        group: 'From this machine',
        slug,
        command: `docker login ${name}`,
        check: 'docker info',
        interactive: true,
        device_code: false,
        keywords: ['docker', 'registry', name, item.detail],
      })
    }
  }

  for (const t of LOGIN_TEMPLATES) add(t)
  return out
}

const COMMON_SOCKETS: readonly { path: string; description: string }[] = [
  { path: '$SSH_AUTH_SOCK', description: 'SSH agent socket' },
  { path: '/var/run/docker.sock', description: 'Docker Engine socket' },
  { path: '~/.colima/default/docker.sock', description: 'Colima Docker socket' },
  { path: '~/.orbstack/run/docker.sock', description: 'OrbStack Docker socket' },
  { path: '~/.rd/docker.sock', description: 'Rancher Desktop Docker socket' },
]

export function buildSocketOptions(items: readonly InventoryItem[]): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  const add = (opt: PickerOption) => {
    if (!opt.value || seen.has(opt.value)) return
    seen.add(opt.value)
    out.push(opt)
  }

  for (const item of items) {
    if (item.kind === 'socket') {
      const candidates = item.paths.length > 0 ? item.paths : [item.name]
      for (const c of candidates) {
        if (!c.trim()) continue
        add({
          value: c.trim(),
          description: item.detail || item.name || 'Detected socket',
          badge: 'machine',
          group: 'From this machine',
        })
      }
      continue
    }
    for (const p of item.paths) {
      const trimmed = p.trim()
      if (trimmed.endsWith('.sock') || trimmed === '$SSH_AUTH_SOCK') {
        add({
          value: trimmed,
          description: `${item.name} · ${inventoryKindLabel(item.kind)}`,
          badge: 'machine',
          group: 'From this machine',
        })
      }
    }
  }

  for (const c of COMMON_SOCKETS) {
    add({
      value: c.path,
      description: c.description,
      group: 'Common sockets',
    })
  }

  return out
}

/** Metadata-only keychain entries reported by the machine inventory (never reads keychain contents). */
export function buildKeychainOptions(items: readonly InventoryItem[]): PickerOption[] {
  const out: PickerOption[] = []
  const seen = new Set<string>()
  for (const item of items) {
    if (item.kind !== 'keychain') continue
    const name = item.name.trim()
    if (!name || seen.has(name)) continue
    seen.add(name)
    out.push({
      value: name,
      description: item.detail || 'OS keychain item (metadata only)',
      badge: 'machine',
      group: 'From this machine',
    })
  }
  return out
}

/* -------------------------------------------------------------------------- */
/* Shared Liquid Glass Popover + Command combobox & helpers                   */
/* -------------------------------------------------------------------------- */

export interface SearchablePickerProps<T extends PickerOption = PickerOption> {
  value: string
  onChange: (value: string) => void
  onSelectOption?: (option: T) => void
  options: readonly T[]
  placeholder: string
  searchPlaceholder?: string
  emptyText?: string
  /** Show a "Type it instead" toggle + allow entering a custom value from search. Defaults to `true`. */
  allowCustom?: boolean
  customPlaceholder?: string
  customHint?: string
  /** Allow clearing the current selection back to `''`. */
  allowClear?: boolean
  clearLabel?: string
  id?: string
  ariaLabel?: string
  mono?: boolean
  disabled?: boolean
  className?: string
  testId?: string
}

/**
 * Shared pick-first searchable combobox built on the app's Liquid Glass `Popover` + `Command`.
 * Shows any existing value as selected (even if not in `options`), and provides a compact
 * "Type it instead" escape hatch for custom entries.
 */
export function SearchablePicker<T extends PickerOption = PickerOption>({
  value,
  onChange,
  onSelectOption,
  options,
  placeholder,
  searchPlaceholder = 'Filter options…',
  emptyText = 'No matching options.',
  allowCustom = true,
  customPlaceholder,
  customHint,
  allowClear = false,
  clearLabel = 'Clear selection',
  id,
  ariaLabel,
  mono = true,
  disabled = false,
  className,
  testId,
}: SearchablePickerProps<T>) {
  const [open, setOpen] = useState(false)
  const [typingMode, setTypingMode] = useState(false)
  const [search, setSearch] = useState('')

  const selectedOption = useMemo(
    () => (value ? options.find((o) => o.value === value) : undefined),
    [options, value],
  )

  const groups = useMemo(() => {
    const map = new Map<string, T[]>()
    for (const opt of options) {
      const g = opt.group ?? ''
      const arr = map.get(g)
      if (arr) arr.push(opt)
      else map.set(g, [opt])
    }
    return [...map.entries()]
  }, [options])

  const trimmedSearch = search.trim()
  const exactMatch = useMemo(
    () => Boolean(trimmedSearch && options.some((o) => o.value.toLowerCase() === trimmedSearch.toLowerCase())),
    [options, trimmedSearch],
  )

  const handleSelect = (opt: T) => {
    onChange(opt.value)
    onSelectOption?.(opt)
    setOpen(false)
    setSearch('')
  }

  const handleCustomUse = (raw: string) => {
    const next = raw.trim()
    if (!next) return
    onChange(next)
    setOpen(false)
    setSearch('')
  }

  if (typingMode) {
    return (
      <div className={cn('flex flex-col gap-1', className)} data-testid={testId}>
        <div className="flex items-center gap-1.5">
          <Input
            id={id}
            aria-label={ariaLabel ?? placeholder}
            placeholder={customPlaceholder ?? placeholder}
            disabled={disabled}
            className={cn('h-9 flex-1 md:text-xs', mono && 'font-mono')}
            value={value}
            onChange={(e) => onChange(e.target.value)}
          />
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-9 shrink-0 gap-1 px-2 text-[11px] text-fg-secondary"
            onClick={() => setTypingMode(false)}
          >
            <ListFilter className="size-3" />
            Pick from list
          </Button>
        </div>
        {customHint && <p className="text-[11px] text-fg-tertiary">{customHint}</p>}
      </div>
    )
  }

  const triggerText = selectedOption ? (selectedOption.label ?? selectedOption.value) : value

  return (
    <div className={cn('flex flex-col gap-1', className)} data-testid={testId}>
      <div className="flex items-center gap-1">
        <Popover
          open={open}
          onOpenChange={(next) => {
            setOpen(next)
            if (!next) setSearch('')
          }}
          modal
        >
          <PopoverTrigger asChild>
            <Button
              id={id}
              type="button"
              variant="outline"
              role="combobox"
              aria-expanded={open}
              aria-label={ariaLabel ?? placeholder}
              disabled={disabled}
              className={cn(
                'h-9 min-w-0 flex-1 justify-between gap-2 px-3 text-left text-xs font-normal',
                mono && triggerText && 'font-mono',
                !triggerText && 'text-muted-foreground',
              )}
            >
              <span className="min-w-0 truncate">{triggerText || placeholder}</span>
              <ChevronsUpDown className="size-3.5 shrink-0 opacity-50" />
            </Button>
          </PopoverTrigger>
          {/* Liquid Glass rule: never put overflow-y-auto / overflow-hidden on PopoverContent; CommandList scrolls. */}
          <PopoverContent
            align="start"
            sideOffset={4}
            collisionPadding={8}
            className="w-[min(22rem,calc(100vw-2rem))] p-0"
          >
            <Command>
              <CommandInput
                placeholder={searchPlaceholder}
                value={search}
                onValueChange={setSearch}
              />
              <CommandList className="max-h-[min(18rem,calc(var(--visible-band,100dvh)-10rem))]">
                <CommandEmpty>{emptyText}</CommandEmpty>

                {value && !selectedOption && (
                  <>
                    <CommandGroup heading="Current">
                      <CommandItem
                        value={`__current__ ${value}`}
                        onSelect={() => {
                          onChange(value)
                          setOpen(false)
                        }}
                      >
                        <Check className="size-3.5 shrink-0 opacity-100" />
                        <span className={cn('min-w-0 flex-1 truncate text-xs', mono && 'font-mono')}>
                          {value}
                        </span>
                        <span className="shrink-0 rounded bg-layer-2 px-1.5 py-0.5 text-[10px] text-fg-tertiary">
                          custom
                        </span>
                      </CommandItem>
                    </CommandGroup>
                    {groups.length > 0 && <CommandSeparator />}
                  </>
                )}

                {groups.map(([heading, groupItems], idx) => (
                  <div key={heading || `group-${idx}`}>
                    {idx > 0 && <CommandSeparator />}
                    <CommandGroup heading={heading || undefined}>
                      {groupItems.map((opt) => {
                        const isSelected = opt.value === value
                        const label = opt.label ?? opt.value
                        return (
                          <CommandItem
                            key={opt.value}
                            value={`${label} ${opt.value} ${opt.description ?? ''} ${(opt.keywords ?? []).join(' ')}`}
                            onSelect={() => handleSelect(opt)}
                            className="items-start py-1.5"
                          >
                            <Check
                              className={cn(
                                'mt-0.5 size-3.5 shrink-0',
                                isSelected ? 'opacity-100' : 'opacity-0',
                              )}
                            />
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1.5">
                                <span
                                  className={cn(
                                    'min-w-0 flex-1 truncate text-xs font-medium text-foreground',
                                    mono && 'font-mono',
                                  )}
                                >
                                  {label}
                                </span>
                                {opt.badge && (
                                  <span className="shrink-0 rounded border border-border-subtle bg-layer-2/80 px-1.5 py-0.5 text-[10px] font-normal text-fg-secondary">
                                    {opt.badge}
                                  </span>
                                )}
                              </div>
                              {opt.description && opt.description !== label && (
                                <div className="truncate text-[11px] text-fg-tertiary">
                                  {opt.description}
                                </div>
                              )}
                            </div>
                          </CommandItem>
                        )
                      })}
                    </CommandGroup>
                  </div>
                ))}

                {allowCustom && trimmedSearch && !exactMatch && (
                  <>
                    <CommandSeparator />
                    <CommandGroup>
                      <CommandItem
                        value={`__custom__ ${trimmedSearch}`}
                        onSelect={() => handleCustomUse(trimmedSearch)}
                      >
                        <Keyboard className="size-3.5 shrink-0 opacity-70" />
                        <span className="min-w-0 flex-1 truncate text-xs">
                          Use <span className="font-mono font-medium">“{trimmedSearch}”</span>
                        </span>
                      </CommandItem>
                    </CommandGroup>
                  </>
                )}

                {allowClear && value && (
                  <>
                    <CommandSeparator />
                    <CommandGroup>
                      <CommandItem
                        value="__clear__"
                        onSelect={() => {
                          onChange('')
                          setOpen(false)
                        }}
                      >
                        <X className="size-3.5 shrink-0 opacity-70" />
                        <span className="text-xs text-fg-secondary">{clearLabel}</span>
                      </CommandItem>
                    </CommandGroup>
                  </>
                )}
              </CommandList>
            </Command>
          </PopoverContent>
        </Popover>

        {allowClear && value && (
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-9 shrink-0 text-fg-tertiary hover:text-foreground"
            aria-label={clearLabel}
            onClick={() => onChange('')}
          >
            <X className="size-3.5" />
          </Button>
        )}
      </div>

      {allowCustom && (
        <div className="flex items-center justify-between gap-2">
          {customHint ? (
            <span className="text-[11px] text-fg-tertiary">{customHint}</span>
          ) : (
            <span />
          )}
          <button
            type="button"
            onClick={() => setTypingMode(true)}
            className="inline-flex shrink-0 items-center gap-1 text-[11px] text-fg-tertiary hover:text-foreground"
          >
            <Keyboard className="size-3" />
            Type it instead
          </button>
        </div>
      )}
    </div>
  )
}

/**
 * Compact "Insert secret…" button for inserting a `{{secret:...}}` reference at the cursor
 * (used by the `file` content textarea and `mcp` env override rows).
 */
export function SecretInsertButton({
  options,
  onInsert,
  label = 'Insert secret…',
  size = 'sm',
}: {
  options: readonly SecretPickerOption[]
  onInsert: (ref: string) => void
  label?: string
  size?: 'sm' | 'xs'
}) {
  const [open, setOpen] = useState(false)
  const [search, setSearch] = useState('')

  const groups = useMemo(() => {
    const map = new Map<string, SecretPickerOption[]>()
    for (const opt of options) {
      const g = opt.group ?? 'Vault secrets'
      const arr = map.get(g)
      if (arr) arr.push(opt)
      else map.set(g, [opt])
    }
    return [...map.entries()]
  }, [options])

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (!next) setSearch('')
      }}
      modal
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="outline"
          size={size}
          className={cn('gap-1.5 text-xs', size === 'xs' && 'h-7 px-2 text-[11px]')}
        >
          <KeyRound className="size-3" />
          {label}
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        sideOffset={4}
        collisionPadding={8}
        className="w-[min(22rem,calc(100vw-2rem))] p-0"
      >
        <Command>
          <CommandInput
            placeholder="Search secrets…"
            value={search}
            onValueChange={setSearch}
          />
          <CommandList className="max-h-[min(16rem,calc(var(--visible-band,100dvh)-10rem))]">
            <CommandEmpty>No secrets found in vault.</CommandEmpty>
            {groups.map(([heading, groupItems], idx) => (
              <div key={heading}>
                {idx > 0 && <CommandSeparator />}
                <CommandGroup heading={heading}>
                  {groupItems.map((opt) => (
                    <CommandItem
                      key={opt.value}
                      value={`${opt.label ?? opt.value} ${opt.value} ${opt.description ?? ''}`}
                      onSelect={() => {
                        onInsert(opt.value)
                        setOpen(false)
                        setSearch('')
                      }}
                      className="items-start py-1.5"
                    >
                      <KeyRound className="mt-0.5 size-3.5 shrink-0 text-fg-tertiary" />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5">
                          <span className="min-w-0 flex-1 truncate font-mono text-xs font-medium text-foreground">
                            {opt.label ?? opt.value}
                          </span>
                          {opt.badge && (
                            <span className="shrink-0 rounded border border-border-subtle bg-layer-2/80 px-1.5 py-0.5 text-[10px] text-fg-secondary">
                              {opt.badge}
                            </span>
                          )}
                        </div>
                        {opt.description && (
                          <div className="truncate text-[11px] text-fg-tertiary">{opt.description}</div>
                        )}
                      </div>
                    </CommandItem>
                  ))}
                </CommandGroup>
              </div>
            ))}
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  )
}

export function InventoryScanHint({ isScanned }: { isScanned: boolean }) {
  if (isScanned) return null
  return (
    <p className="flex items-center gap-1.5 text-[11px] text-fg-tertiary" data-testid="inventory-scan-hint">
      <Sparkles className="size-3 shrink-0" />
      <span>{SCAN_MACHINE_HINT}</span>
    </p>
  )
}
