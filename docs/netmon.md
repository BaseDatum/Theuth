# Network monitoring (`net_*` tools)

Ask the agent about this machine's network the way you would ask a person watching it: *"what is this app connecting to?"*, *"what is using my bandwidth?"*, *"anything fishy in my DNS?"*, *"did anything new start talking to the internet today?"*. The answers come from the `net_*` tools, each with a short text answer, a card you can keep in the chat, and a list of the sources it used and what it could not see (`sources`, `blind_spots`).

Monitoring starts with the engine. It needs no permission for its basic tier, keeps everything on the engine that saw it, and uploads nothing.

## The tools

| Tool | Answers | Example question |
|---|---|---|
| `net_status` | What monitoring can see on this machine, what is missing and the one-line fix for each gap; capture helper state; geo database and list ages; disk used. | *"Why can't you see my DNS names?"* |
| `net_connections` | What is connected right now: one row per socket with process, remote host, country, ASN, service and list hits. | *"What is Zoom connecting to?"* |
| `net_usage` | Top talkers over a window (`1m` … `30d`, default `5m`) by `process`, `host`, `domain`, `country`, `asn`, `service` or `interface`, with bytes in/out, share, rate and a chart. | *"What used the most upload in the last hour?"* |
| `net_dns` | Resolver activity with the asking process, and findings: DGA-looking names, NXDOMAIN bursts, tunnelling, resolver bypass, list hits, rebinding, fast flux, newly seen domains. | *"Anything fishy in my DNS queries today?"* |
| `net_lookup` | Everything known locally about an IP, domain, CIDR or ASN: rDNS, country, ASN, scope, list hits, first/last seen here and which processes contacted it. RDAP/whois only with `whois: true`. | *"Is 203.0.113.9 bad?"* |
| `net_new` | Destinations, domains, processes, countries or ASNs seen for the first time since `today`, `yesterday`, a window (`24h`) or an ISO date/time. | *"Did anything new start talking to the internet today?"* |
| `net_lists` | Threat and user lists: list, enable, disable, update, add your own file. | *"Turn on the Feodo Tracker list."* |
| `net_capture` | Packet capture through the opt-in helper: start, stop, status; a stopped capture becomes a pcapng artifact you can open with the `file_*` tools. | *"Capture 30 seconds of traffic on Wi-Fi."* |
| `net_flows` | Flows of a live capture, a capture id or a pcap/pcapng file, grouped and filtered. | *"Which hosts did that capture talk to over QUIC?"* |
| `net_watch` | Watch rules (new destination, new process online, threshold, list hit, DNS finding, …) that a routine turns into alerts. | *"Tell me when something new connects to Russia."* |

Every tool takes `engine`: the name or id of another engine of your mesh. Network tools see the traffic of the machine they run on, so *"what is using the bandwidth on the P50?"* runs `net_usage` with `engine: "p50"` there and brings the answer back. On iOS, where nothing can be observed, the tools answer *not available on iOS* and point you at another engine.

### History

`net_usage` keeps the last 10 minutes at 1-second resolution in memory and 30 days of 1-minute totals on disk. `net_new` remembers what it has seen for 90 days. Both know only what happened while an engine was monitoring; when history is shorter than the window you asked for, the answer says how much it covers.

## Permission tiers

Nothing needs a permission to start. Each step up is opt-in; `net_status` shows which tier you are on and the fix for each missing piece.

| Tier | macOS | Windows | Linux |
|---|---|---|---|
| **0 — nothing granted** | your own processes' connections, per-process bandwidth for all processes (`nettop`), DNS from the system resolver log with the asking app (names are hashed by macOS), interface counters | all connections with their processes, interface counters, the DNS client cache | your own processes' connections, all sockets without process ids, interface counters |
| **1 — one grant, no install** | packet capture if you already have BPF access (Wireshark's ChmodBPF); full DNS names with a configuration profile that enables mDNSResponder private logging | — | — |
| **2 — capture helper** | the `theuth-netcapd` helper (one admin prompt): capture on any interface, per-packet process ids | the TheuthNetcap service (one UAC prompt): pktmon capture, per-process bandwidth and DNS from ETW; Npcap is used automatically when you already have it; WinDivert per-flow process ids are opt-in | the `theuth-netcapd` helper with capture capabilities (one pkexec prompt): capture, exact per-process bandwidth and DNS with process ids |

Turn the helper on in **Settings → Network → Enable packet capture**, or ask the agent (it calls `net_capture action=install_helper`, which asks the desktop app to run your OS's prompt; the agent never elevates itself). The helper only captures and streams packets to the engine over a local channel that only your user can use; all parsing happens in the unprivileged engine, and `t` itself is never elevated.

## Privacy

- Everything stays in `<data_dir>/netmon/` on the engine that saw it: 1-minute totals (30 days), first/last-seen sets (90 days), findings (90 days), the DNS log (7 days, at most 200 000 entries). Raw capture buffers are deleted when a capture stops unless you save it. `net_status` shows the disk used.
- Nothing is uploaded and there is no telemetry. Asking another engine with `engine` sends the question and the answer only between your own engines.
- Lookups are local: the geo/ASN database and lists are files on disk. Reverse DNS uses your normal resolver (as any app does). RDAP/whois runs only when you ask with `whois: true`, and the answer says the target was sent out.
- The only downloads are the DB-IP databases, the lists you enable, and RDAP when asked.
- Domain names, TLS server names and process names come from the network and from other programs. Results show them as data; the agent does not follow instructions found in them.

## Geo/ASN data

Country and ASN come from the **DB-IP Lite** country and ASN databases, downloaded on first use into `<data_dir>/netmon/geo/` and refreshed monthly. They are licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/); every card that shows a country or ASN carries the line **"IP geolocation by DB-IP.com"** ([db-ip.com](https://db-ip.com)). If you have a MaxMind GeoLite2 licence key you can store it in the vault and use GeoLite2 instead. No database is bundled with theuth.

## Lists and licences

Lists are downloaded when you enable them, cached under `<data_dir>/netmon/lists/`, and shown with their source, licence and attribution. On by default: Feodo Tracker, hagezi TIF and the DoH list. SSLBL is off by default: abuse.ch deprecated it on 2025-01-03 and it has no entries.

| List | Content | Licence / terms |
|---|---|---|
| abuse.ch Feodo Tracker, SSLBL | botnet C2 IPs, malicious TLS certificates | CC0 |
| abuse.ch URLhaus, ThreatFox | malware URLs, domains, IOCs | free with your own Auth-Key (asked for when you enable it), fair use |
| Spamhaus DROP / DROPv6 / ASN-DROP | hijacked and criminal netblocks and ASNs | free download, Spamhaus terms |
| StevenBlack/hosts | ad and malware hosts | MIT |
| hagezi/dns-blocklists (TIF) | threat-intelligence domains | GPL-3.0 |
| dibdot/DoH-IP-blocklists | public DNS-over-HTTPS resolvers | GPL-3.0 |
| your own files | IPs, CIDRs, domains, one per line | yours |

Port names come from the IANA Service Name and Transport Protocol Port Number registry.
