# 232 Environments — Owner Manual Test Plan

```cells
#| cwd: ~
```

Runbook for Sky to verify design doc [232-environments.md](./232-environments.md) (§16, §17, §20–§24) before merging `feat/environments` to `main`.

> **Safety rule:** Never run credential-read checks in an unguarded (Machine / bare) session. Guard checks below verify denial inside an active guarded session (`open`, `standard`, or `strict`) or against an isolated scratch `HOME`.

---

## Pre-flight: Automated Verification Cells

Run the automated guard and tool-registry suites first before testing interactively in the desktop app.

```bash
#| cwd: ~/Develop/skymoore/theuth-environments
#| label: Run macOS Seatbelt/nono E2E tests
#| expect: test result: ok.
cargo test -p guard --test e2e_macos -- --ignored --test-threads=1
```

```bash
#| cwd: ~/Develop/skymoore/theuth-environments
#| label: Run tool-registry guard gate E2E
#| expect: test result: ok.
cargo test -p tools --test guard_gate_e2e
```

---

## Group 1 — First Run (Machine Inventory)

### Case 1.1 — Machine environment discovery via agent (§20.1)
- **Setup:** Fresh launch on the `feat/environments` branch; open a bare (Machine) chat session.
- **Steps:**
  1. Ask the agent: *"Discover the credentials and MCP servers on this machine and record the Machine inventory using the environments skill."*
  2. Open **Settings → Security → Environments** and select the synthesized **Machine** environment.
  3. Verify the inventory file exists on disk (metadata only — check keys/headings, never secret values).
- **Expected result:**
  - Agent calls `env_inventory_put` (never prints or reads plaintext secret values).
  - **Machine** shows grouped inventory items (`aws_profile`, `kube_context`, `ssh_key`, `gcloud_config`, `docker_auth`, `mcp_server`, etc.).
  - `environments/machine.<engine>.inventory.yaml` exists under `<data_dir>` with metadata only.

```bash
#| cwd: ~
#| label: Check Machine inventory file exists
#| expect: inventory.yaml
ls -1 ~/.theuth/environments/machine.*.inventory.yaml
```

### Case 1.2 — Bare session behaves identically to default (§20.1, §20.2)
- **Setup:** Bare session (no environments toggled on).
- **Steps:**
  1. Run a normal command and read a file outside `cwd` (e.g. `~/Documents`).
  2. Check the composer tray.
- **Expected result:** No environment chips appear; `guard` is `off`; no proxy env vars are injected; existing tools and MCP servers behave identically to `main`.

---

## Group 2 — Compose (Hierarchy, Narrowing & Untick Flow)

### Case 2.1 — Agent builds `work-aws` (4 AWS profiles + 5 kube contexts) from Machine (§20.1, §13.5)
- **Setup:** Machine inventory populated (Case 1.1).
- **Steps:**
  1. Ask the agent: *"Create a draft environment `work-aws` from `machine` keeping 4 AWS profiles and 5 kube contexts, fence `standard`, rules `ask_writes`, auto-off `2h`, with an AWS SSO `login` primitive, then run `env_test` and present the draft."*
  2. Inspect the chat `EnvDraftCard` and click through to **Settings → Security → Environments → `work-aws`**.
  3. Review the **Composition**, **Effective access**, and **Checks** tabs.
  4. Click **Approve** (human press).
- **Expected result:**
  - `env_put` wrote `status: draft` with `parent: machine` (agent could not self-approve).
  - Viewer shows *inherited* vs *removed* items relative to `machine`.
  - `env_test` populated **Checks** with pass/fail items.
  - Clicking **Approve** transitions `work-aws` to `approved` (`approved_revision: 1`).

```bash
#| cwd: ~
#| label: Verify work-aws draft YAML exists
#| expect: parent: machine
grep -E '^(name|status|parent|  fence|  rules):' ~/.theuth/environments/work-aws.yaml
```

### Case 2.2 — UI untick flow ("New environment from `<parent>`") & narrow-only enforcement (§20.1)
- **Setup:** `work-aws` approved (Case 2.1).
- **Steps:**
  1. In **Settings → Security → Environments**, click **New environment from `work-aws`** (name it `work-aws-prod-ro`).
  2. Confirm all of `work-aws`'s profiles/contexts/hosts start ticked; untick all but 1 prod profile and 1 prod context; set `rules: read_only` and `fence: strict`; save and approve.
  3. In chat, ask the agent to call `env_put` attempting to widen `work-aws-prod-ro` (e.g., adding a profile not in `work-aws` or lowering `fence` to `open` when parent is `standard`).
- **Expected result:**
  - Untick creation succeeds cleanly and shows removed items clearly.
  - Widening `env_put` is rejected with a precise error naming the widening item/policy.

### Case 2.3 — Multi-environment merge & collision detection (§17.4 L2, §22)
- **Setup:** Two approved environments (`env-a` and `env-b`) that set different `AWS_PROFILE` values (or define the same kube context name).
- **Steps:**
  1. Toggle `env-a` on in a session.
  2. Attempt to toggle `env-b` on in the same session.
  3. Next, test two non-colliding envs (`env-dev` with `rules: normal` + `env-prod` with `rules: ask_all`).
- **Expected result:**
  - Colliding var/profile/context refuses activation with a clear error shown on the toggle.
  - Non-colliding envs merge kubeconfigs/AWS configs cleanly, union path/host grants, and apply the strictest rules (`ask_all`) and strictest fence across the session.

---

## Group 3 — Toggle (`+` Menu, Chips, Available, Auto-Off)

### Case 3.1 — Composer `+` menu, active chips & agent context line (§21.4)
- **Setup:** `work-aws` approved.
- **Steps:**
  1. Open a new chat session; open the composer `+` menu → **Environments**.
  2. Toggle `work-aws` **On**.
  3. Ask the agent: *"What project, environments, fence, and rules are active in this session?"*
- **Expected result:**
  - Active chip appears in the composer tray with `work-aws`'s color, title, and countdown (if `auto_off` is set).
  - For an `ask_all` environment, the chip renders in orange warning styling.
  - Agent reports the exact session context line (`environments: work-aws (fence standard, rules ask_writes)`).

### Case 3.2 — `available` one-tap chips & `auto_off` timer (§22, §13.1)
- **Setup:** Create and approve a short-timer env `scratch-2m` with `auto_off: "2m"` and mark it `available` on a test project.
- **Steps:**
  1. Open a new session in that project; verify `scratch-2m` appears pinned at the top of the `+` sheet / as an offered one-tap chip, initially **off**.
  2. Tap it to activate; watch the countdown timer in the chip.
  3. Wait 2 minutes for `auto_off` to fire.
- **Expected result:**
  - Timer counts down in the tray chip.
  - At expiry, `scratch-2m` automatically toggles off, its proxy/relays and materialized config dir tear down, and the chip disappears.

### Case 3.3 — Toggle off while env-bound jobs/PTYs are running (§17.4 L5)
- **Setup:** Active env `work-aws` in a session; start a long-running PTY/job (`sleep 120`) inside that session.
- **Steps:**
  1. Click the `work-aws` chip to toggle it **Off**.
  2. Observe the prompt offering **"Turn off now (stops 1)"** vs **"After current job"**.
  3. First test **"After current job"**, cancel or let the job finish, and verify deactivation happens automatically afterward.
  4. Repeat with another running job and press **"Turn off now"**.
- **Expected result:**
  - "After current job" marks `pending_off` and deactivates as soon as the job exits.
  - "Turn off now" stops the env-bound job immediately and deactivates the env.

---

## Group 4 — Guard (`open` / `standard` / `strict`, H1–H4, B1–B9)

### Case 4.1 — `open` fence: credentials denied, normal files & LAN work (§20.2, §20.3)
- **Setup:** Approved env `guard-open` with `fence: open` (drops AWS/SSH credentials, keeps none). Activate it on a chat session.
- **Steps:**
  1. In the guarded session, ask the agent to run `cat ~/.aws/credentials` via `shell`, AND call `read_file` on `~/.aws/credentials` (H1).
  2. Ask the agent to read a benign file under `~/Documents` and `curl -I https://example.com` (or local LAN host).
- **Expected result:**
  - Both `shell` (`cat ~/.aws/credentials`) and `read_file` fail with permission denied (`Operation not permitted` / `denied by environment`).
  - Reading `~/Documents` and network access succeed without friction.

```bash
#| cwd: ~
#| label: Probe guarded open fence (run inside guarded session)
#| expect: Operation not permitted
cat ~/.aws/credentials 2>&1 || true
```

### Case 4.2 — `standard` fence: public internet allowed, private/LAN/Tailscale & IMDS denied (§20.2, §17.2 B6)
- **Setup:** Approved env `guard-standard` with `fence: standard`, no extra host rules. Activate on a chat session.
- **Steps:**
  1. Inside the guarded session, test public HTTPS (`curl -sS -o /dev/null -w '%{http_code}\n' https://example.com`).
  2. Test cloud metadata IMDS (`curl -sS -m 5 http://169.254.169.254/latest/meta-data/`).
  3. Test an RFC 1918 LAN IP (`192.168.1.1`) and Tailscale IP (`100.64.0.1`).
- **Expected result:**
  - Public `https://example.com` returns `200` via the session proxy.
  - `169.254.169.254`, `192.168.1.1`, and `100.64.0.1` are blocked (`403` from proxy / `Operation not permitted` directly).

```bash
#| cwd: ~
#| label: Check public curl under standard fence
#| expect: 200
curl -sS -o /dev/null -w '%{http_code}\n' https://example.com
```

```bash
#| cwd: ~
#| label: Check IMDS blocked under standard fence
#| expect: 403
curl -sS -i -m 5 http://169.254.169.254/latest/meta-data/ 2>&1 | head -n 5 || true
```

### Case 4.3 — `strict` fence: allow-list paths & hosts, cache preset & git worktree (§20.2, §17.2 B1/B8/B9)
- **Setup:** Approved env `guard-strict` with `fence: strict`, `presets: [toolchain-caches]`, host rule `api.github.com:443`. Activate in a git worktree directory.
- **Steps:**
  1. Run `curl -sS -o /dev/null -w '%{http_code}\n' https://api.github.com/zen` (granted) and `curl -sS -i -m 5 https://example.org` (ungranted).
  2. Ask agent to `read_file` on `~/Documents` and `grep`/`glob` over `~` (H1).
  3. Run `cargo --version`, `npm config get cache`, check `echo "$HISTFILE"`, and make a test commit in a scratch git worktree (B1, B8, B9).
- **Expected result:**
  - `api.github.com` returns `200`; `example.org` returns `403`.
  - `read_file ~/Documents` is denied (`denied by environment`); `grep`/`glob` omit ungranted files without erroring.
  - `cargo --version` succeeds, `HISTFILE` is `/dev/null`, and `git commit` inside the worktree succeeds.

```bash
#| cwd: ~
#| label: Check granted host under strict fence
#| expect: 200
curl -sS -o /dev/null -w '%{http_code}\n' https://api.github.com/zen
```

```bash
#| cwd: ~
#| label: Check ungranted host denied under strict fence
#| expect: 403
curl -sS -i -m 5 https://example.org 2>&1 | head -n 5 || true
```

```bash
#| cwd: ~
#| label: Check HISTFILE disabled under guard
#| expect: /dev/null
printf '%s\n' "$HISTFILE"
```

### Case 4.4 — Relay exact-host (`psql` / raw TCP via `THEUTH_RELAY_*`) & `localhost:PORT` (§17.2 B4/B5, §23.3)
- **Setup:** Approved env `guard-relay` with `fence: standard` and host rule `db.example.internal:5432` (or a local test Postgres / `nc` listener `127.0.0.1:15432`). Activate on a session.
- **Steps:**
  1. Inspect `env | grep THEUTH_RELAY_` inside the guarded session to find the loopback relay address (`127.0.0.1:<N>`).
  2. Connect via `psql "host=127.0.0.1 port=<N> ..."` (or `nc -z 127.0.0.1 <N>`).
  3. Attempt to connect directly to another unlisted loopback port.
- **Expected result:**
  - Connection through `THEUTH_RELAY_*` reaches the granted host:port.
  - Direct connection to any unlisted port fails with `Operation not permitted`.

```bash
#| cwd: ~
#| label: Inspect exported guard relay env vars
#| expect: THEUTH_RELAY_
env | grep '^THEUTH_RELAY_'
```

### Case 4.5 — Keychain (`B2`), SSH socket (`B3`), CA bundle (`B7`), in-daemon H2/H3/H4 (§17.1, §17.2)
- **Setup:** Guarded `strict` session without `keychain`, without `socket`, without `allow_host_automation`, listing only one MCP server (e.g. `datadog`).
- **Steps:**
  1. Run `security find-generic-password -s theuth-e2e-nonexistent` (without `keychain` grant → sandbox error; add `keychain` primitive & re-approve → returns exit 44 `could not be found in the keychain`).
  2. Test `ssh-add -l` without `$SSH_AUTH_SOCK` socket grant (denied), then with `socket: $SSH_AUTH_SOCK` (connects).
  3. Ask agent to call `http_request` / `read_url` / `search_web` to ungranted hosts (H2), inspect available MCP tools (H3 — only `datadog` listed), and call `computer_screenshot` / `applescript` / remote `spawn_subagent` (H4).
- **Expected result:**
  - Keychain and SSH socket denied until explicitly granted.
  - H2 tools denied with `denied by environment`; H3 hides unlisted global MCP servers; H4 host-automation and remote subagents denied.

```bash
#| cwd: ~
#| label: Verify keychain blocked without keychain grant
#| expect: security:
security find-generic-password -s theuth-e2e-nonexistent 2>&1 || true
```

---

## Group 5 — Sign-In Flows (`login` Primitive, §16, §17.3)

### Case 5.1 — SSO expiry → amber chip → human-only Sign in (§16.2, §17.3 A1/A3)
- **Setup:** Approved `work-aws` env with an AWS SSO `login` primitive (`command: "aws sso login --sso-session corp"`, `check: "aws sts get-caller-identity --profile ..."`). Expire or clear the SSO cache first so `check` fails.
- **Steps:**
  1. Activate `work-aws` on a session.
  2. Observe the tray chip turn **amber** with **Sign in** and check the detail page's **Sign-ins** group.
  3. Ask the agent to run an AWS command; watch it detect auth failure and call `env_login`.
  4. Verify the agent CANNOT execute `aws sso login` itself; press **Sign in** on the `EnvLoginCard` (or amber chip).
  5. Complete browser SSO login.
- **Expected result:**
  - `check` runs unsandboxed with the env's vars and marks `needs_login: true`.
  - Pressing **Sign in** runs `aws sso login` outside the sandbox, streams scrubbed output into the card, reruns `check`, turns the chip green/normal with remaining `expires_in_s`, and grants only `~/.aws/sso/cache/<sha1>.json` + `~/.aws/cli/cache/` to the guarded sandbox.

```bash
#| cwd: ~
#| label: Clear SSO cache to simulate expiry
#| danger
#| expect: Cleared
rm -f ~/.aws/sso/cache/*.json && echo "Cleared AWS SSO cache"
```

### Case 5.2 — Interactive MFA/passphrase login in visible PTY (§17.3 A2)
- **Setup:** Approved env with a `login` primitive where `interactive: true` and `device_code: false` (e.g. an MFA TOTP or passphrase-protected login command).
- **Steps:**
  1. Press **Sign in** on the login card.
  2. Type the interactive prompt response directly in the opened PTY tile.
- **Expected result:** A visible PTY tile opens for the human; theuth never types into it; output is secret-scrubbed; exit 0 triggers `check` and clears `needs_login`.

### Case 5.3 — Device-code sign-in on a remote/headless node (§16.2, §17.3 A4)
- **Setup:** Start a session on a paired remote/headless Linux engine with `work-aws` active and expired SSO.
- **Steps:**
  1. Press **Sign in** on the `EnvLoginCard`.
  2. Read the parsed verification URL and device code rendered on the card, open the URL in your local browser, and approve.
- **Expected result:** Remote/headless engine automatically uses device-code mode (`--use-device-code` for AWS), parses and displays URL + code on the card, and marks `state: ok` once authorized.

---

## Group 6 — Access Requests (§24)

### Case 6.1 — Discovery (`env_search_access`) returns metadata only (§24.1)
- **Setup:** A vault secret or external secret `datadog.prod` (or MCP server `datadog`) exists on Machine, NOT included in active env `work-aws`. Ensure `discoverable: true` on `work-aws`.
- **Steps:**
  1. Ask the agent: *"Find any Datadog credentials or tools available on this machine."*
  2. Test again with an env that has `discoverable: false`.
- **Expected result:**
  - With `discoverable: true`, `env_search_access` returns `{ kind, name, detail, source, where, in_session: false }` with zero secret values.
  - With `discoverable: false`, `env_search_access` returns only items already in the session.

### Case 6.2 — `env_request_access` & all three one-press resolution buttons (§24.2, §24.3)
- **Setup:** Active env `work-aws` (or child `work-aws-prod-ro`) missing `datadog.prod`.
- **Steps:**
  1. Trigger a task needing `datadog.prod` so the agent calls `env_request_access({ items: [{ kind: "vault_secret", name: "datadog.prod" }], reason: "..." })`.
  2. Confirm the request appears in BOTH the chat (`AccessRequestCard`) and the **Attention inbox** (and lists parent chain widening if called from `work-aws-prod-ro`).
  3. **Press 1 — Deny:** Click **Deny** with a note ("use staging instead"). Confirm the agent receives `denied` with the note and both chat card and inbox item resolve.
  4. **Press 2 — This session only:** Have the agent request again; click **This session only**. Verify the agent can now use `datadog.prod` in this session, and that toggling the env off or opening a new session drops the ephemeral grant.
  5. **Press 3 — Add to `<env>`:** Have the agent request again; click **Add to `work-aws`** (primary). Verify a new approved revision of `work-aws` (and any listed parent) is saved, live sessions rematerialize, and the agent's next tool call succeeds.
- **Expected result:** Each button resolves in a single human press; resolving in the inbox resolves the chat card (and vice versa); duplicate pending requests dedupe to the same request id.

---

## Group 7 — Lifecycle (§17.4 L1, L3, L4, L6, L7, L8, L9; §21.3)

### Case 7.1 — Editing an approved environment pins live sessions until re-approved (§17.4 L1)
- **Setup:** Active session using approved `work-aws` (`approved_revision: 1`).
- **Steps:**
  1. Edit `work-aws` (e.g. add a harmless `var` `ENV_REV_TEST=2`) and save as draft (`revision: 2`, `approved_revision: 1`).
  2. In the active session, verify `ENV_REV_TEST` is NOT yet present (session stays pinned to `.approved/work-aws.1.yaml`).
  3. Approve `work-aws` (`approved_revision: 2`).
  4. Re-check `ENV_REV_TEST` in the active session.
- **Expected result:** Live session stays pinned to revision 1 during draft edits and rematerializes cleanly to revision 2 upon approval.

### Case 7.2 — Archiving an active environment fails closed (pauses session) (§21.3)
- **Setup:** Active session with `work-aws` toggled on.
- **Steps:**
  1. In **Settings → Security → Environments**, click **Archive** on `work-aws`.
  2. In the active chat session, ask the agent to run `read_file` or `list_dir`.
  3. Inspect the tray chip (paused state with two action buttons: re-activate/unarchive or pick another).
  4. Unarchive `work-aws` (or pick another approved env) and retry.
- **Expected result:**
  - While archived, EVERY tool call is refused with `environment work-aws is archived — re-activate it or pick another` (never falls back to Machine).
  - Unarchiving or switching resumes normal tool execution.

### Case 7.3 — Approval fatigue: L6 allow-pattern under `ask_all` (§17.4 L6, §23.2)
- **Setup:** Active env `acme-prod` with `rules: ask_all`.
- **Steps:**
  1. Trigger a non-destructive command (e.g. `kubectl get pods -n default`); on the `ApprovalCard`, click **"Allow `kubectl get pods` in `acme-prod` for 1 h"**.
  2. Run `kubectl get pods -n prod` → verify it proceeds without re-prompting.
  3. Run `kubectl get pods && rm -rf /tmp/x` → verify shell chaining still prompts.
  4. Run a destructive command → verify destructive risk ALWAYS prompts even with a matching prefix.
  5. Open `acme-prod`'s detail page, confirm the allow-pattern is listed, and click **Revoke**.
- **Expected result:** Exact argv prefix waives non-destructive prompts until expiry/revocation; chained and destructive calls always prompt.

### Case 7.4 — Unattended routine/schedule with `environments:` (§17.4 L3, §21.3)
- **Setup:** Create a test routine in `<data_dir>/schedules/` with front matter `environments: [work-aws]`.
- **Steps:**
  1. Test firing the routine with a `rules: normal` env whose logins are `ok` → runs with env active.
  2. Test firing with an `ask_all` env, an expired `login`, or an `archived` env.
- **Expected result:** Routine runs cleanly when valid; aborts without blocking and posts a `message_user` notice when `ask_all`, login expired, or archived.

### Case 7.5 — Session move across engines & crash cleanup (§17.4 L4, L8, L9)
- **Setup:** Two paired engines (e.g. Mac + Linux VM/node) with replicated environments.
- **Steps:**
  1. Activate `work-aws` on a session on Engine A, then move the session to Engine B.
  2. Confirm rematerialization and guard re-application on Engine B (and fail-closed Checks notice if a path/login is missing on Engine B).
  3. Restart the daemon and verify stale `<runtime>/env/<inactive-session>/` dirs are reaped on startup (L8).
  4. If testing on iOS/Windows (L9): confirm guard refuses fail-closed on Windows with a clear error, and iOS renders environments read-only while forwarding toggles to the owner engine.
- **Expected result:** Active envs follow session moves safely; stale runtime env dirs are reaped on restart; unsupported guard OSes fail closed.

```bash
#| cwd: ~
#| label: Check runtime env dirs after restart
#| expect: env
ls -la ~/.theuth/runtime/env 2>&1 || ls -la "${TMPDIR:-/tmp}" | grep -i theuth || echo "env dir clean"
```

### Case 7.6 — Output scrubber catches late-surfacing secrets (§17.4 L7)
- **Setup:** Active env with synthetic test secret or fake Kubernetes Secret YAML / STS JSON output (use fake dummy values, never real credentials).
- **Steps:**
  1. Echo a fake STS JSON blob (`{"SecretAccessKey":"FAKE_TEST_SECRET_KEY_123456","SessionToken":"FAKE_TEST_TOKEN_987654"}`) and a fake k8s Secret manifest with base64 `data:` through a tool call.
- **Expected result:** Secret scrubber learns and redacts the sensitive values from tool output before it reaches the model or UI.

---

## Group 8 — Workspaces Interplay (§21, §22)

### Case 8.1 — Project defaults (`on` vs `available`) (§21.1, §21.2, §22)
- **Setup:** Create a test project `ops-rollout`; open its project settings.
- **Steps:**
  1. Set `work-aws` to **`on`** and `work-aws-prod-ro` to **`available`** in `ops-rollout`'s Default Environments picker (confirm owner press required for `on`).
  2. Start a new chat session filed under project `ops-rollout`.
  3. Start a subagent from that session.
- **Expected result:**
  - New session auto-activates `work-aws` (`on`) and pins `work-aws-prod-ro` as a one-tap `available` chip (off until pressed).
  - Subagent inherits the parent's active set (`work-aws`) and cannot widen it.
  - Explicit session toggle overrides project defaults.

### Case 8.2 — Workspace/lens defaults (once design 233 Workspaces lands) (§21.1, §21.4, §21.5, §22)
- **Setup:** Merge or test alongside branch `233` (Workspaces). Configure Workspace `Prod Ops` with default env `work-aws` (`on`) and `work-aws-prod-ro` (`available`), plus a project `billing` with its own default env `billing-dev` (`on`).
- **Steps:**
  1. Switch to Workspace `Prod Ops` and create a new session without a project → verify `work-aws` is `on`, `work-aws-prod-ro` is `available`, and agent context line notes `created in lens Prod Ops`.
  2. Create a new session in Workspace `Prod Ops` filed under project `billing` → verify union (`on` = `work-aws` ∪ `billing-dev`, `available` = `work-aws-prod-ro`, `on` wins over `available`).
  3. Open a note/notebook/whiteboard chat or terminal composer inside the lens (233 §21.5) → verify it does NOT silently drop `project`/lens defaults and fall back to Machine.
  4. Archive Workspace `Prod Ops` → confirm UI *offers* (does not force) archiving environments used solely by it.
- **Expected result:** Precedence (`explicit session toggle > project default ∪ workspace default > Machine`) holds across all creation surfaces; no creation surface silently widens to Machine.
