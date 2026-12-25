// 172 D6: channel brand marks. Paths from Simple Icons (https://simpleicons.org, CC0-1.0), 24×24 viewBox: `signal` and
// `telegram` from 16.36.0, `slack` from 15.22.0 (removed in 16.0.0 at the brand owner's request; the path is CC0 as
// published). Brand colours, not `currentColor`: the colour is what makes a 14 px mark readable
// (docs/design/172-channel-origin-ui.md). Slack's single path is split into its four two-piece lobes, each in its colour.
import { Puzzle } from 'lucide-react'
import type { SVGProps } from 'react'
import type { ChannelVia } from "@/rpc/bindings/method.agent.output"

type Props = Omit<SVGProps<SVGSVGElement>, 'children'>

const svg = (props: Props) => ({ viewBox: '0 0 24 24', 'aria-hidden': true, focusable: false, ...props }) as const

const SLACK: [string, string][] = [
  [
    '#E01E5A',
    'M5.042 15.165a2.528 2.528 0 0 1-2.52 2.523A2.528 2.528 0 0 1 0 15.165a2.527 2.527 0 0 1 2.522-2.52h2.52v2.52zM6.313 15.165a2.527 2.527 0 0 1 2.521-2.52 2.527 2.527 0 0 1 2.521 2.52v6.313A2.528 2.528 0 0 1 8.834 24a2.528 2.528 0 0 1-2.521-2.522v-6.313z',
  ],
  [
    '#36C5F0',
    'M8.834 5.042a2.528 2.528 0 0 1-2.521-2.52A2.528 2.528 0 0 1 8.834 0a2.528 2.528 0 0 1 2.521 2.522v2.52H8.834zM8.834 6.313a2.528 2.528 0 0 1 2.521 2.521 2.528 2.528 0 0 1-2.521 2.521H2.522A2.528 2.528 0 0 1 0 8.834a2.528 2.528 0 0 1 2.522-2.521h6.312z',
  ],
  [
    '#2EB67D',
    'M18.956 8.834a2.528 2.528 0 0 1 2.522-2.521A2.528 2.528 0 0 1 24 8.834a2.528 2.528 0 0 1-2.522 2.521h-2.522V8.834zM17.688 8.834a2.528 2.528 0 0 1-2.523 2.521 2.527 2.527 0 0 1-2.52-2.521V2.522A2.527 2.527 0 0 1 15.165 0a2.528 2.528 0 0 1 2.523 2.522v6.312z',
  ],
  [
    '#ECB22E',
    'M15.165 18.956a2.528 2.528 0 0 1 2.523 2.522A2.528 2.528 0 0 1 15.165 24a2.527 2.527 0 0 1-2.52-2.522v-2.522h2.52zM15.165 17.688a2.527 2.527 0 0 1-2.52-2.523 2.526 2.526 0 0 1 2.52-2.52h6.313A2.527 2.527 0 0 1 24 15.165a2.528 2.528 0 0 1-2.522 2.523h-6.313z',
  ],
]

export const SlackIcon = (props: Props) => (
  <svg {...svg(props)}>
    {SLACK.map(([fill, d]) => (
      <path key={fill} fill={fill} d={d} />
    ))}
  </svg>
)

export const SignalIcon = (props: Props) => (
  <svg {...svg(props)}>
    <path
      fill="#3B45FD"
      d="M12 0q-.934 0-1.83.139l.17 1.111a11 11 0 0 1 3.32 0l.172-1.111A12 12 0 0 0 12 0M9.152.34A12 12 0 0 0 5.77 1.742l.584.961a10.8 10.8 0 0 1 3.066-1.27zm5.696 0-.268 1.094a10.8 10.8 0 0 1 3.066 1.27l.584-.962A12 12 0 0 0 14.848.34M12 2.25a9.75 9.75 0 0 0-8.539 14.459c.074.134.1.292.064.441l-1.013 4.338 4.338-1.013a.62.62 0 0 1 .441.064A9.7 9.7 0 0 0 12 21.75c5.385 0 9.75-4.365 9.75-9.75S17.385 2.25 12 2.25m-7.092.068a12 12 0 0 0-2.59 2.59l.909.664a11 11 0 0 1 2.345-2.345zm14.184 0-.664.909a11 11 0 0 1 2.345 2.345l.909-.664a12 12 0 0 0-2.59-2.59M1.742 5.77A12 12 0 0 0 .34 9.152l1.094.268a10.8 10.8 0 0 1 1.269-3.066zm20.516 0-.961.584a10.8 10.8 0 0 1 1.27 3.066l1.093-.268a12 12 0 0 0-1.402-3.383M.138 10.168A12 12 0 0 0 0 12q0 .934.139 1.83l1.111-.17A11 11 0 0 1 1.125 12q0-.848.125-1.66zm23.723.002-1.111.17q.125.812.125 1.66c0 .848-.042 1.12-.125 1.66l1.111.172a12.1 12.1 0 0 0 0-3.662M1.434 14.58l-1.094.268a12 12 0 0 0 .96 2.591l-.265 1.14 1.096.255.36-1.539-.188-.365a10.8 10.8 0 0 1-.87-2.35m21.133 0a10.8 10.8 0 0 1-1.27 3.067l.962.584a12 12 0 0 0 1.402-3.383zm-1.793 3.848a11 11 0 0 1-2.345 2.345l.664.909a12 12 0 0 0 2.59-2.59zm-19.959 1.1L.357 21.48a1.8 1.8 0 0 0 2.162 2.161l1.954-.455-.256-1.095-1.953.455a.675.675 0 0 1-.81-.81l.454-1.954zm16.832 1.769a10.8 10.8 0 0 1-3.066 1.27l.268 1.093a12 12 0 0 0 3.382-1.402zm-10.94.213-1.54.36.256 1.095 1.139-.266c.814.415 1.683.74 2.591.961l.268-1.094a10.8 10.8 0 0 1-2.35-.869zm3.634 1.24-.172 1.111a12.1 12.1 0 0 0 3.662 0l-.17-1.111q-.812.125-1.66.125a11 11 0 0 1-1.66-.125"
    />
  </svg>
)

export const TelegramIcon = (props: Props) => (
  <svg {...svg(props)}>
    <path
      fill="#26A5E4"
      d="M11.944 0A12 12 0 0 0 0 12a12 12 0 0 0 12 12 12 12 0 0 0 12-12A12 12 0 0 0 12 0a12 12 0 0 0-.056 0zm4.962 7.224c.1-.002.321.023.465.14a.506.506 0 0 1 .171.325c.016.093.036.306.02.472-.18 1.898-.962 6.502-1.36 8.627-.168.9-.499 1.201-.82 1.23-.696.065-1.225-.46-1.9-.902-1.056-.693-1.653-1.124-2.678-1.8-1.185-.78-.417-1.21.258-1.91.177-.184 3.247-2.977 3.307-3.23.007-.032.014-.15-.056-.212s-.174-.041-.249-.024c-.106.024-1.793 1.14-5.061 3.345-.48.33-.913.49-1.302.48-.428-.008-1.252-.241-1.865-.44-.752-.245-1.349-.374-1.297-.789.027-.216.325-.437.893-.663 3.498-1.524 5.83-2.529 6.998-3.014 3.332-1.386 4.025-1.627 4.476-1.635z"
    />
  </svg>
)

/** Simple original speech-bubble and handset glyph for WhatsApp in its brand green. */
export const WhatsAppIcon = (props: Props) => (
  <svg {...svg(props)}>
    <path
      fill="#25D366"
      fillRule="evenodd"
      clipRule="evenodd"
      d="M4.22 16.95A9.5 9.5 0 1 1 7.99 20.11L3 21.5Zm4.68-9.55c.4-.4 1-.3 1.3.2l.9 1.5c.2.4.2.9-.1 1.3l-.6.7c.6 1.2 1.6 2.2 2.8 2.8l.7-.6c.4-.3.9-.3 1.3-.1l1.5.9c.5.3.6.9.2 1.3l-.8.8c-.7.7-1.8.9-2.8.4-2.5-1.2-4.6-3.3-5.8-5.8-.5-1-.3-2.1.4-2.8Z"
    />
  </svg>
)

/** Simple original blue speech-bubble glyph for built-in iMessage (macOS). */
export const IMessageIcon = (props: Props) => (
  <svg {...svg(props)}>
    <path
      fill="#007AFF"
      d="M12 2.5C6.48 2.5 2 6.45 2 11.33c0 2.75 1.43 5.21 3.68 6.83-.19 1.28-.85 2.52-1.84 3.34 1.88-.08 3.67-.7 5.08-1.69.98.24 2.02.36 3.08.36 5.52 0 10-3.95 10-8.84S17.52 2.5 12 2.5Z"
    />
  </svg>
)

/** 216 §10.3: a plugin's `input` request carries `via: plugin`; no brand mark, the generic plugin glyph. */
export const PluginChannelIcon = (props: Props) => <Puzzle aria-hidden focusable={false} {...props} />

const ICONS = { slack: SlackIcon, signal: SignalIcon, telegram: TelegramIcon, whatsapp: WhatsAppIcon, imessage: IMessageIcon, plugin: PluginChannelIcon } satisfies Record<ChannelVia, unknown>

export const ChannelIcon = ({ via, ...props }: Props & { via: ChannelVia }) => {
  const Icon = ICONS[via]
  return <Icon {...props} />
}
