import { AppWindow, Bell, Keyboard, LayoutGrid, Palette, Settings2 } from 'lucide-react'
import { App } from '@/components/settings/App'
import { Appearance } from '@/components/settings/Appearance'
import { Notifications } from '@/components/settings/Notifications'
import { Shortcuts } from '@/components/settings/Shortcuts'
import { WidgetsTab } from '@/components/widgets/WidgetsSettingsTab'
import type { SettingsCategory } from '@/components/settings/types'
import { notificationsVisible } from '@/components/settings/tab-meta'

// 188: tab ids, labels, icons and order are frozen by C0 (docs/design/188-settings-full-page.md, Contract).
export const general: SettingsCategory = {
  id: 'general',
  label: 'General',
  icon: Settings2,
  tabs: [
    { id: 'appearance', scope: 'device', copyable: false, label: 'Appearance', icon: Palette, Component: Appearance },
    { required: {"methods":["documents_status","update_status"],"topics":[]}, id: 'app', scope: 'machine', copyable: false, copyNote: "Shows this install's status.", label: 'App', icon: AppWindow, Component: App },
    { required: {"methods":["widget_list","widget_delete"],"topics":[]}, id: 'widgets', scope: 'everywhere', copyable: false, label: 'Widgets', icon: LayoutGrid, Component: WidgetsTab },
    { id: 'shortcuts', scope: 'device', copyable: false, label: 'Shortcuts', icon: Keyboard, Component: Shortcuts },
    { id: 'notifications', scope: 'device', copyable: false, visible: notificationsVisible, label: 'Notifications', icon: Bell, Component: Notifications },
  ],
}
