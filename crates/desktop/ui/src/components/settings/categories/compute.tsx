import { Box, Cloud, Download, HardDrive, Server } from 'lucide-react'
import { CloudNodesSettings } from '@/components/cloud/CloudNodesSettings'
import { CLOUD_REQUIRED } from '@/components/cloud/queries'
import { NodesTab } from '@/components/settings/ComputeNodes'
import { UpdatesTab } from '@/components/settings/NodeUpdates'
import { SandboxVms } from '@/components/settings/SandboxVms'
import type { SettingsCategory } from '@/components/settings/types'

// Sandbox VMs, Cloud nodes, every node of the mesh and their updates live in their own Compute category, adjacent to
// Network (Nodes and Updates moved here from Network › Mesh on 2026-12-17). Visibility follows capability discovery
// (active engine or paired hub) rather than a platform gate, so a paired phone, iPad, or web client manages its hub's
// VMs, cloud nodes and mesh nodes here while an unpaired client hides Compute unless its own engine supports one of them.
export const compute: SettingsCategory = {
  id: 'compute',
  label: 'Compute',
  icon: Server,
  tabs: [
    { required: {"methods":["handoffs_list","list_sessions","mesh_status","sandbox_create","sandbox_destroy","sandbox_install_runtime","sandbox_pause","sandbox_preflight","sandbox_resize","sandbox_restore","sandbox_resume","sandbox_retry","sandbox_set_shares","sandbox_snapshot","sandbox_start","sandbox_stop","sandbox_terminal","sandboxes_list"],"topics":[]}, id: 'vms', scope: 'machine', copyable: false, copyNote: "VMs run on this machine.", label: 'Sandbox VMs', icon: Box, Component: SandboxVms },
    { get required() { return CLOUD_REQUIRED }, id: 'cloud-nodes', scope: 'everywhere', copyable: false, label: 'Cloud nodes', icon: Cloud, Component: CloudNodesSettings },
    { required: {"methods":["mesh_confirm_peer","mesh_remove","mesh_rename","mesh_set_messaging","mesh_status","mesh_unpair_preview"],"topics":[]}, id: 'nodes', scope: 'everywhere', copyable: false, label: 'Nodes', icon: HardDrive, Component: NodesTab },
    { required: {"methods":["mesh_status","node_update_status_all","update_apply"],"topics":[]}, id: 'updates', scope: 'everywhere', copyable: false, label: 'Updates', icon: Download, Component: UpdatesTab },
  ],
}
