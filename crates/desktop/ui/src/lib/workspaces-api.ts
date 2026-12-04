// 233: Typed JSON-RPC wrapper for Workspaces (Spaces) endpoints and `agent.workspaces` events.
// Calls through `RpcClient.call` using exact Rust method names, positional parameter order, and snake_case fields.

import type { RpcClient } from '@/rpc/client'
import type { WorkspacesChanged } from '@/rpc/bindings/event.agent_2eworkspaces.output'
import type {
  NewItemDefaults,
  Workspace,
  WorkspaceArchived,
  WorkspaceDeleted,
  WorkspaceEnvEntry,
  WorkspaceEnvironments,
} from '@/rpc/bindings/method.agent.output'
import { supports, type Discovery } from '@/rpc/discovery'
import { active } from '@/store/engine-scope'
import { onTopic } from '@/store/sessions'

export type {
  NewItemDefaults,
  Workspace,
  WorkspaceArchived,
  WorkspaceDeleted,
  WorkspaceEnvEntry,
  WorkspaceEnvironments,
  WorkspacesChanged,
}

export type RpcCaller = Pick<RpcClient, 'call'>

/** Event topic for workspace mutations and replica updates (`WorkspacesChanged {}`). */
export const WORKSPACES_TOPIC = 'agent.workspaces@1' as const

export type WorkspacesApi = {
  workspaces_list(include_archived?: boolean | null): Promise<Workspace[]>
  workspace_create(
    name: string,
    projects?: string[] | null,
    color?: string | null,
    icon?: string | null,
    sort_key?: string | null,
    id?: string | null,
  ): Promise<Workspace>
  workspace_update(
    id: string,
    name?: string | null,
    color?: string | null,
    icon?: string | null,
    sort_key?: string | null,
    status?: string | null,
  ): Promise<Workspace>
  workspace_set_projects(
    id: string,
    add?: string[] | null,
    remove?: string[] | null,
  ): Promise<Workspace>
  workspace_archive(id: string): Promise<WorkspaceArchived>
  workspace_restore(id: string): Promise<Workspace>
  workspace_delete(id: string): Promise<WorkspaceDeleted>
  get_workspace_environments(workspace: string): Promise<WorkspaceEnvironments>
  set_workspace_environments(
    workspace: string,
    env: string,
    on: boolean,
    mode?: string | null,
  ): Promise<WorkspaceEnvironments>
  new_item_defaults(
    workspace?: string | null,
    project?: string | null,
    last_project?: string | null,
  ): Promise<NewItemDefaults>
  workspace_focus(
    workspace?: string | null,
    last_project?: string | null,
  ): Promise<void>
}

/** Build a typed workspaces RPC wrapper over any `RpcCaller` (`RpcClient` or mock). */
export function createWorkspacesApi(caller: RpcCaller): WorkspacesApi {
  return {
    workspaces_list: (include_archived = null) =>
      caller.call<Workspace[]>('workspaces_list', [include_archived]),
    workspace_create: (name, projects = null, color = null, icon = null, sort_key = null, id = null) =>
      caller.call<Workspace>('workspace_create', [name, projects, color, icon, sort_key, id]),
    workspace_update: (id, name = null, color = null, icon = null, sort_key = null, status = null) =>
      caller.call<Workspace>('workspace_update', [id, name, color, icon, sort_key, status]),
    workspace_set_projects: (id, add = null, remove = null) =>
      caller.call<Workspace>('workspace_set_projects', [id, add, remove]),
    workspace_archive: (id) =>
      caller.call<WorkspaceArchived>('workspace_archive', [id]),
    workspace_restore: (id) =>
      caller.call<Workspace>('workspace_restore', [id]),
    workspace_delete: (id) =>
      caller.call<WorkspaceDeleted>('workspace_delete', [id]),
    get_workspace_environments: (workspace) =>
      caller.call<WorkspaceEnvironments>('get_workspace_environments', [workspace]),
    set_workspace_environments: (workspace, env, on, mode = null) =>
      caller.call<WorkspaceEnvironments>('set_workspace_environments', [workspace, env, on, mode]),
    new_item_defaults: (workspace = null, project = null, last_project = null) =>
      caller.call<NewItemDefaults>('new_item_defaults', [workspace, project, last_project]),
    workspace_focus: (workspace = null, last_project = null) =>
      caller.call<void>('workspace_focus', [workspace, last_project]),
  }
}

/** Whether the connected engine advertises the Workspaces RPC family. */
export function supportsWorkspaces(discovery: Discovery): boolean {
  if (discovery.phase === 'connecting' || discovery.phase === 'discovering' || discovery.phase === 'failed') {
    return false
  }
  return supports(discovery, { methods: ['workspaces_list'] })
}

/** Get a `WorkspacesApi` bound to the active engine's connected `RpcClient`, or `null` when unavailable. */
export function getActiveWorkspacesApi(): WorkspacesApi | null {
  const conn = active().connection.getState()
  if (conn.state !== 'open' || !conn.client || typeof conn.client.call !== 'function') return null
  if (!supportsWorkspaces(conn.discovery)) return null
  return createWorkspacesApi(conn.client)
}

/** Subscribe to `WorkspacesChanged` events on topic `agent.workspaces`. */
export function onWorkspacesChanged(cb: (event: WorkspacesChanged) => void): () => void {
  return onTopic(WORKSPACES_TOPIC, cb)
}
