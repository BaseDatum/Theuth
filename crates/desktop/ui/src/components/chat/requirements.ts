import type { MethodMap } from '@/rpc/bindings/client'
import type { Requirements } from '@/rpc/discovery'

export const broadcastRequirements = { methods: ['broadcast', 'list_sessions'] } as const satisfies Requirements
// 183 §12.10: what ⋯ Share with contact…, its dialog and Stop sharing call (any engine that offers them, phone or iPad included).
export const shareRequirements = { methods: ['a2a_exports', 'a2a_export_put', 'contact_list', 'contact_update'] } as const satisfies Requirements
export const terminalRequirements = {"methods":["cell_attach","cell_detach","cell_input","list_terminals","mesh_status","pty_input","pty_resize","subscribe_pty","unsubscribe_pty"],"topics":[]} as const satisfies Requirements
export const privateRequirements = { fields: [{ method: 'create_session', parameter: 'options', path: ['retention'], value: 'private' }, { method: 'create_session', parameter: 'options', path: ['view'] }] } as const satisfies Requirements
export const endlessRequirements = { methods: ['endless_settings_get', 'session_memory'], topics: ['agent.endless-progress@1'], fields: [{ method: 'create_session', parameter: 'options', path: ['memory'], value: 'endless' }] } as const satisfies Requirements
export const logRequirements = { methods: ['log_index_status', 'log_settings_get', 'session_memory', 'set_session_memory'], fields: [{ method: 'create_session', parameter: 'options', path: ['memory'], value: 'log' }] } as const satisfies Requirements

export const memoryRequirements = {"methods":["endless_fold","endless_pause","endless_recall","endless_retry","endless_settings_get","endless_zoom","list_models","session_memory","set_model_favorite","set_session_compactor_effort","set_session_compactor_model","set_session_memory","set_session_view_bytes","test_summary_call"],"topics":["agent.endless-progress@1"]} as const satisfies Requirements
export const sessionCostRequirements = {"methods":["session_cost"],"topics":[]} as const satisfies Requirements
export const messagingRequirements = {"methods":["answer_peer_request","get_communication","list_peer_messages","list_peers","peer_message","set_peer_scope"],"topics":["agent.communication@1","agent.peer-message@1","agent.peer-delivered@1"]} as const satisfies Requirements
export const toolsRequirements = {"methods":["add_mcp_server","list_mcp","mcp_login","mcp_logout","mcp_status","remove_mcp_server","set_mcp_gate","set_mcp_hidden","set_mcp_home"],"topics":["tools.mcp-progress@1"]} as const satisfies Requirements
// The composer popover's harness-wide server switch: on (`mcp_start`, after clearing an `off` gate) and off. An engine
// with `set_mcp_gate` alone keeps the off direction.
export const mcpPowerRequirements = { methods: ['mcp_start', 'set_mcp_gate'] } as const satisfies Requirements
export const contextRequirements = {"methods":["list_models"],"topics":[]} as const satisfies Requirements
export const browserRequirements = {"methods":["browser_screenshot"],"topics":["browser.events@1"]} as const satisfies Requirements
export const approvalsRequirements = {"methods":["list_sessions","resolve_approval"],"topics":[]} as const satisfies Requirements
export const modelRequirements = {"methods":["advisor_status","list_models","list_sessions","set_advisor","set_effort","set_model","set_model_favorite"],"topics":["agent.events@1"]} as const satisfies Requirements
export const sessionMenuRequirements = {"methods":["cancel_job","get_approvals","get_communication","get_prompt","list_jobs","list_sessions","load_session","rename_session","set_approvals","set_communication"],"topics":[]} as const satisfies Requirements
// 240 §5: window RPCs are cast until Lane 7 regenerates `src/rpc/bindings/**`.
export const windowRequirements = {
  methods: ['window_open', 'window_input', 'window_resize', 'window_focus', 'window_control_mode'] as unknown as readonly (keyof MethodMap)[],
  topics: [],
} as const satisfies Requirements
