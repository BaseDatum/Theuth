import { Box, Cloud, Server } from 'lucide-react'
import { CloudNodesSettings } from '@/components/cloud/CloudNodesSettings'
import { CLOUD_REQUIRED } from '@/components/cloud/queries'
import { SandboxVms } from '@/components/settings/SandboxVms'
import type { SettingsCategory } from '@/components/settings/types'

// Sandbox VMs and Cloud nodes live in their own Compute category, adjacent to Network.
// Visibility follows capability discovery (active engine or paired hub) rather than a platform gate, so a paired
// phone, iPad, or web client manages its hub's VMs and cloud nodes here while an unpaired client hides Compute
// unless its own engine supports one of them.
export const compute: SettingsCategory = {
  id: 'compute',
  label: 'Compute',
  icon: Server,
  tabs: [
    { required: {"methods":["handoffs_list","list_sessions","mesh_status","sandbox_create","sandbox_destroy","sandbox_install_runtime","sandbox_pause","sandbox_preflight","sandbox_resize","sandbox_restore","sandbox_resume","sandbox_retry","sandbox_set_shares","sandbox_snapshot","sandbox_start","sandbox_stop","sandbox_terminal","sandboxes_list"],"topics":[]}, id: 'vms', scope: 'machine', copyable: false, copyNote: "VMs run on this machine.", label: 'Sandbox VMs', icon: Box, Component: SandboxVms },
    { get required() { return CLOUD_REQUIRED }, id: 'cloud-nodes', scope: 'everywhere', copyable: false, label: 'Cloud nodes', icon: Cloud, Component: CloudNodesSettings },
  ],
}
