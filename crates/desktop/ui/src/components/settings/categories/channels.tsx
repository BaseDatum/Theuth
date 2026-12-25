import { Hash, Mail, MessageCircle, MessageSquare, MessagesSquare, Phone, Send } from 'lucide-react'
import { MailSettings } from '@/components/mail/MailSettings'
import { IMessage } from '@/components/settings/IMessage'
import { Signal } from '@/components/settings/Signal'
import { Slack } from '@/components/settings/Slack'
import { Telegram } from '@/components/settings/Telegram'
import { WhatsApp } from '@/components/settings/WhatsApp'
import type { SettingsCategory } from '@/components/settings/types'

// 188: one component per channel (docs/design/188-settings-full-page.md).
export const channels: SettingsCategory = {
  id: 'channels',
  label: 'Channels',
  icon: MessageSquare,
  tabs: [
    { required: {"methods":["signal_allow","signal_link","signal_remove_allowed","signal_status","signal_unlink"],"topics":["signal.events@1"]}, id: 'signal', scope: 'hub', copyable: false, label: 'Signal', icon: MessageCircle, Component: Signal },
    { required: {"methods":["slack_allow","slack_allow_channel","slack_manifest","slack_remove_allowed","slack_remove_channel","slack_status"],"topics":["slack.events@1"]}, id: 'slack', scope: 'hub', copyable: false, label: 'Slack', icon: Hash, Component: Slack },
    { required: {"methods":["set_secret","telegram_allow","telegram_allow_group","telegram_link","telegram_remove_allowed","telegram_remove_group","telegram_status"],"topics":["telegram.events@1","telegram.events@1"]}, id: 'telegram', scope: 'hub', copyable: false, label: 'Telegram', icon: Send, Component: Telegram },
    { required: {"methods":["whatsapp_allow","whatsapp_link","whatsapp_remove_allowed","whatsapp_status","whatsapp_unlink"],"topics":["whatsapp.events@1"]}, id: 'whatsapp', scope: 'hub', copyable: false, label: 'WhatsApp', icon: Phone, Component: WhatsApp },
    { required: {"methods":["imessage_allow","imessage_baa_signer_set","imessage_owner_set","imessage_register","imessage_remove_allowed","imessage_sign_in","imessage_sign_out","imessage_status","imessage_submit_twofa","imessage_verify"],"topics":["imessage.events@1"]}, id: 'imessage', scope: 'hub', copyable: false, label: 'iMessage', icon: MessagesSquare, Component: IMessage },
    // T-83: the user's own mail accounts (crates/mail CONTRACT §5); config.yaml and the vault are this machine's.
    { required: {"methods":["mail_account_delete","mail_account_list","mail_account_put","mail_account_test","set_secret"],"topics":[]}, id: 'mail', scope: 'machine', copyable: false, copyNote: "Mail accounts live in this machine's config and vault.", label: 'Mail', icon: Mail, Component: MailSettings },
  ],
}
