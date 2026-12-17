# Agent-Made iOS Widgets — TestFlight Live-Check Checklist

End-to-end verification runbook for agent-made iPhone/iPad Home Screen widgets across `theuth` engine, `theuth-relay`, and the iOS TestFlight app.

> **APNs key note (`9D5S96C49W`):** The relay's configured APNs key `9D5S96C49W` is **production-only**. TestFlight and App Store builds register production WidgetKit tokens (`sandbox: false`) and work against it directly. Local Xcode `DEBUG` builds mint sandbox tokens (`sandbox: true`) and will fail APNs delivery unless a separate sandbox `.p8` key is provisioned via `THEUTH_RELAY_APNS_SANDBOX_KEY_FILE` and `THEUTH_RELAY_APNS_SANDBOX_KEY_ID`.

---

## 1. Deploy the Relay

1. **Build and publish the relay image** (`ghcr.io/basedatum/theuth-relay`) via GitHub Actions (`.github/workflows/release.yml`):
   - Either push a release tag (`git tag vX.Y.Z && git push bd vX.Y.Z`), **or**
   - Trigger `workflow_dispatch` on `release.yml` (optionally passing `tag`) and wait for the `relay` container job to finish.
2. **Deploy to the DigitalOcean host** with `deploy/do/scripts/deploy.sh`:
   ```bash
   # Ensure required env vars are exported (PORKBUN_TUNZIP_APIKEY, PORKBUN_TUNZIP_SECRET,
   # THEUTH_RELAY_COOKIE_SECRET, plus THEUTH_RELAY_APNS_* / RELAY_IMAGE if updating pins).
   deploy/do/scripts/deploy.sh <reserved-ip>
   ```
3. **Verify relay health and widget/push endpoints**:
   ```bash
   curl -fsS https://relay.theuth.io/healthz        # -> ok
   curl -fsS https://relay.theuth.io/push/v1 | jq . # -> widget_push: true, routes includes apns:io.theuth.ios
   ```
4. **Confirm engine + TestFlight build**:
   - Engine (`t`) is running the integrated build with `link.enabled = true` and `link.push = true`, connected to `wss://relay.theuth.io`.
   - iPhone has the TestFlight build installed (production APNs) and is paired to the engine (or mesh). Open the iOS app once in foreground so the host bridge syncs Keychain mailbox credentials (`widget_credentials_sync`) and registers the WidgetKit push token (`widget_push_register`).

---

## 2. Add the Widget on the Phone & Check Edit Widget Picker

1. On the iPhone Home Screen, long-press → **+** → search **theuth** → add a Small or Medium widget.
2. Long-press the widget → **Edit Widget** → tap **Widget**.
3. **Expected:** The picker lists any existing widgets (synced via `widget_list` in foreground and/or encrypted `GET /widgets/v1/mailbox/<device_id>/specs` from the relay mailbox).

---

## 3. Agent Creates a Widget

1. In chat (desktop or iOS), ask an agent to create a widget bound to a live Deck with a `Button` (`deck_action`), e.g.:
   > "Create a Medium widget called CI Counter bound to my counter deck showing `{{counter}}` and a +1 button that runs the `bump` deck action."
2. **Verify on Desktop:** Open **Settings → General → Widgets**.
   - The new widget card renders its live preview, bound deck link, `min` interval, `Pushed just now`, and `X/48 pushes today` with no red error banner.
3. **Verify on Phone:** Long-press the Home Screen widget → **Edit Widget** → confirm the newly created widget appears in the picker (the engine uploads `"specs"` on every create/update/delete/sync). Select it.
4. **Verify snapshot render:** The Home Screen widget renders the resolved layout and live Deck data (no placeholder `{{...}}` tokens).

---

## 4. Deck Frame Updates the Home Screen Within Push Budget

1. Trigger a new frame on the bound Deck (either via its schedule/step or a manual run) after `refresh.min_interval_secs` has elapsed (or with a widget whose `min_interval_secs` is `60`).
2. **Expected:**
   - The engine rebuilds the snapshot, encrypts it (`0x01 || nonce12 || ct || tag16`, AAD = `widget_id`), and `PUT`s it to `/widgets/v1/mailbox/<device_id>/<widget_id>`.
   - `link` sends `0x05 PUSH` (`EVENT_WIDGET_RELOAD = 4`) over the relay uplink, respecting Apple's budget (`60s` trailing-edge coalesce, `6/hr`, `48/24h`).
   - The relay forwards `apns-push-type: widgets` (`apns-topic: io.theuth.ios.push-type.widgets`, `apns-priority: 5`, `apns-collapse-id: w`) to production APNs.
   - Within seconds (or at the end of the 60s coalesce window if triggered right after create), WidgetKit fetches and decrypts the new snapshot and updates the Home Screen.
3. **Verify burst coalescing:** Emit 3 frames quickly — the mailbox holds the latest snapshot immediately while APNs pushes coalesce rather than burning the 48/day budget.

---

## 5. Button Tap Runs the Deck Action

1. Tap the interactive `Button` (`kind: "deck_action"`) on the Home Screen widget.
2. **Expected:**
   - Relay `POST /actions` returns `404` by design; the widget extension queues the tap in the App Group (`pending-actions/`).
   - When the iOS app wakes/foregrounds (or receives the Darwin notification while active), `ios-widgets.ts` drains the queue by calling `widget_action(widget_id, deck_id, action, args)` over the pairing RPC channel.
   - The engine verifies the widget spec declares that `Button` intent, executes `deck_interact`, and immediately rebuilds and pushes the updated snapshot.
   - The Deck reflects the action side-effect and the Home Screen widget updates to the new frame value.

---

## 6. Diagnosing Failures via Relay `/metrics`

Fetch `/metrics` from the relay (e.g., from the droplet: `curl -s http://172.30.0.12:8787/metrics | grep -E '^(widget_mailbox_|push_)'`):

### Mailbox Metrics (`widget_mailbox_*`)
| Metric | Healthy behavior | What a mismatch means |
| --- | --- | --- |
| `widget_mailbox_puts` | Increments on every widget create/update/delete (`specs` + widget snapshot) and every allowed Deck frame | Staying at `0`: engine `link` is disabled/disconnected, no paired device row in `link.sqlite`, or engine HTTP `PUT` is failing (check engine logs and Settings `last_error`). |
| `widget_mailbox_mailboxes` / `widget_mailbox_snapshots` | `>= 1` active mailbox and `>= 2` snapshots (`specs` + widget) within the 24h TTL | `0` after create: `PUT` rejected (`401`/`400`/`413`) or relay restarted (in-memory 24h store cleared until next engine push). |
| `widget_mailbox_gets` / `widget_mailbox_not_modified` | Increments when WidgetKit refreshes timelines (`200` on new ETag, `304` on unchanged) | `puts > 0` but `gets == 0`: WidgetKit isn't waking (check APNs metrics below), Keychain credentials missing/stale, or `device_id`/`engine_id`/auth token mismatch (Relay returns `404` on wrong slot key). |
| `widget_mailbox_deletes` | Increments when a widget is deleted | Staying at `0` after delete: engine `link::widgets::delete_snapshot` didn't reach relay. |

### Push Metrics (`push_*`)
| Metric | Healthy behavior | What a mismatch means |
| --- | --- | --- |
| `push_frames` | Increments when engine sends `0x05 PUSH` over uplink | `0` while `widget_mailbox_puts > 0`: device never registered a WidgetKit push token via `widget_push_register`, `link.push` is `false`, or uplink lacks `CAP_PUSH`. |
| `push_sent_apns_widgets` | Increments for each `apns-push-type: widgets` accepted (`200`) by Apple | `0` while `push_frames > 0`: check `push_failed`, `push_gone`, `push_no_route`, or `push_widget_coalesced`/`push_widget_budget_dropped`. |
| `push_widget_coalesced` | Non-zero during rapid frame bursts (normal) | Expected when updates arrive inside the 60s coalesce window; latest snapshot is still in the mailbox. |
| `push_widget_budget_dropped` | `0` under normal load | Per-token rolling 24h cap (or APNs `429` cooldown) was hit; snapshots keep updating in the mailbox for the next scheduled timeline refresh. |
| `push_gone` | `0` | Apple rejected the token (`410 Unregistered`, `400 BadDeviceToken`, or `400 DeviceTokenNotForTopic`). Most common cause: **using an Xcode debug build (sandbox token) against the production-only `9D5S96C49W` APNs key**. Relay sends `0x06 PUSH_GONE` back to engine, which clears `widget_push` until the phone re-registers. |
| `push_failed` | `0` | APNs `403` (bad key/team/kid or prod-only key used on sandbox host), `5xx`, or TLS/network error. Check `docker compose logs relay` for `apns:` lines. |
| `push_no_route` | `0` | `THEUTH_RELAY_APNS_KEY` file missing/unreadable in `/srv/theuth/secrets/relay/apns.p8` or `THEUTH_RELAY_APNS_TOPICS` does not include `io.theuth.ios`. |
| `push_rate_limited` | `0` | Apple returned `429` (triggers relay cooldown) or relay global rate limit was hit. |
