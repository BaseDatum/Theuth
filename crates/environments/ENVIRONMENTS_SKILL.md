---
name: environments
description: Discover workstation credentials safely, compose minimal toggleable Environments (vars, secrets, filtered configs, path/host rules, MCP servers, guard mode, approval policy), verify boundaries with env_test, and submit drafts for human approval.
---

# Environments — Discovery & Composition Guide

Installed at `<data_dir>/skills/environments.md` by engine startup (`first_run`). An **Environment** is a named, per-machine YAML bundle (`<data_dir>/environments/<name>.yaml`) of scoped access — environments live on one machine (not mesh-replicated) because the `machine` root is that computer — that a human toggles on or off per chat session. Bare sessions (no active environments) behave identically to default; confinement and extra approvals are opt-in.

**Hard security invariants:**
- **Never read, echo, or paste secret values** into chat or YAML (no `cat ~/.aws/credentials`, no raw `env`, no `kubectl config view --raw`).
- **Agents only write `draft`s.** `env_put` always sets `status: draft`; only a human can approve a draft or activate an environment on a session.
- **No plaintext secrets in YAML.** Store only `{{secret:…}}` placeholders; values expand in memory at materialize time into `0600` files under `<runtime>/env/<session>/` and are registered with the output scrubber.

## 1. Primitives, Policy & Schema

`name` must match `^[a-z0-9][a-z0-9-]{0,47}$` (matches filename stem). `title` is 1–80 chars. `color` is `neutral | blue | green | orange | red | purple`. `primitives` holds 0–256 ordered items:

| Kind | YAML fields | Purpose & notes |
|---|---|---|
| `var` | `key`, `value` | Plain env var. Supports `{{env_file:<filename>}}` to reference a generated file path. |
| `secret` | `key`, `ref` | Env var expanded from vault or external manager (`{{secret:NAME}}`, `{{secret:aws/…}}`, `{{secret:bw/…#field}}`). |
| `file` | `filename`, `content`, `env?`, `mode?` | Written to `<runtime>/env/<session>/<filename>` (`mode` default `0o600`). Expands `{{secret:…}}`. Sets `env` var to the file path if given. |
| `path` | `glob`, `access` (`read` \| `readwrite`) | Filesystem grant (`~` expanded; `*` = one segment, `**` = subtree; relative globs rejected). Kernel-enforced in `guard: sandboxed`. |
| `host` | `rule` | Network allow/deny (`[!]<wildcard\|host[:port]\|cidr[:port]>`). Enforced by session proxy in `guard: sandboxed`. |
| `mcp` | `server`, `env?` | Unhides `server` for the session; optional `env` map supports `{{secret:…}}` and `{{env_file:<filename>}}`. |
| `login` | `name`, `command`, `check?`, `device_code?`, `interactive?`, `grants?` | Human-only sign-in flow (AWS SSO, gcloud, az, tsh, argocd, op). Never run by agents; runs outside sandbox on human press. `interactive` defaults to `true`. |
| `socket` | `path` | Unix socket connect grant (e.g. `$SSH_AUTH_SOCK`, `/var/run/docker.sock`) in `guard: sandboxed`. |
| `keychain` | _(none)_ | OS keychain / secret-service access (high risk; prefer `{{secret:…}}` vault refs instead). |

**Policy fields** (`policy:`):
- `rules`: `normal` (default) | `ask_writes` | `ask_all` | `read_only`.
- `fence`: `open` (default) | `standard` | `strict` — replaces the manual `guard` switch (`guard` is derived automatically: `off` only for `machine`, `sandboxed` whenever an env drops credentials or sets `fence >= standard`):
  - `open` (recommended for most envs): files work normally except dropped credential locations and `~/.theuth`; network unrestricted.
  - `standard` (recommended for prod/root): same file deny-list as `open`; public internet allowed via session proxy, private/LAN/Tailscale denied unless listed, cloud metadata (`169.254.169.254`, `fd00:ec2::254`) always denied.
  - `strict` (only on explicit request): allow-list only for paths (+ cwd/repo/config/presets) and hosts.
- `auto_off`: humantime duration (`"15m"`, `"30m"`, `"2h"`) or `null` (no timer).
- `inherit_to_subagents`: `bool` (legacy; subagents now inherit their parent's active environment set and may only narrow it).
- `presets`: list of built-in sandbox presets (default for new envs: `["toolchain-caches"]`; pass `[]` to remove).
- `allow_listen`: optional list of loopback TCP ports guarded processes may bind (e.g. `[3000, 8080]`).
- `upstream_proxy`: optional `http://host:port` the session proxy chains to.
- `allow_host_automation`: `bool` (default `false`; gates `computer_*`, `applescript`, etc. while guarded).
- `discoverable`: `bool` (default `true`; when `false`, `env_search_access` returns only items already in the session).

**Hierarchy (`machine` root + narrow-only `parent`):**
- Every engine has an implicit synthesized root environment `machine` (reserved name). New environments default to `parent: machine`, or can specify another environment as `parent`.
- Children may only **narrow** their parent: every kept secret, AWS profile, kube context, MCP server, socket, keychain, login, path grant, and host rule must exist in the parent's effective set, and `rules`/`fence` can only get stricter. `env_put` rejects widening with a precise error naming the widening item.
- Record discovered workstation metadata (never secret values) with `env_inventory_put({ inventory })` so `environments/machine.<engine>.inventory.yaml` powers parent diffs and `deny_paths`.

**Multi-environment merge & per-call scoping** (when `[env_a, env_b]` are active together): kubeconfigs merge into one file (contexts/clusters/users union; name clash → error); AWS config/credentials merge by `[profile]` section (clash → error); plain `var`/`secret` clashes fail activation; `path`/`host` union allows while any `!` host deny wins; `mcp` unions servers; `policy.fence` (`strict > standard > open`) applies session-wide. **Approval rules (`policy.rules`) and credentials (`var`, `secret`, `file`, `socket`) apply per call ONLY to tool calls that use that environment's resources:**
- **Shell / PTY / terminal (`shell`, `start`, `show_pty`):** pass `env: ["<name>"]` (or `env: "<name>"`) on commands that need an active environment's credentials; **omit `env`** for ordinary commands that need none (they run without the env's vars/secrets/files/sockets and without its approval rules). Naming an inactive env returns an error listing active envs. A PTY started with `env` keeps those credentials for its life; one started without never gets them.
- **MCP / files / network / env tools:** calls to an env's listed MCP servers, file tools targeting its explicit path grants, network tools matching its positive host allow rules (not deny-only), and `env_*` tools acting on it are attributed automatically; if a call uses multiple envs, the strictest `rules` (`read_only > ask_all > ask_writes > normal`) wins.
- **Unattributed calls:** a call that uses no active environment follows only the session's normal approval settings (with approvals off, it runs without asking).

### Compact YAML Example (4 AWS Profiles + 5 EKS Contexts + Wildcard Hosts)

```yaml
name: acme-prod
title: Acme Production
color: orange
status: draft                # env_put always writes draft; human approves -> approved
created_by: agent:session-id
primitives:
  - { kind: var, key: AWS_SDK_LOAD_CONFIG, value: "1" }
  - { kind: secret, key: DATADOG_API_KEY, ref: "{{secret:bw/ops/dd-prod#api_key}}" }
  - kind: file
    filename: aws-config
    env: AWS_CONFIG_FILE
    content: |
      [profile acme-core]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 111111111111
      sso_role_name = ReadOnlyOps
      region = us-east-1
      [profile acme-payments]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 222222222222
      sso_role_name = ReadOnlyOps
      region = us-east-1
      [profile acme-data]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 333333333333
      sso_role_name = ReadOnlyOps
      region = us-west-2
      [profile acme-edge]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 444444444444
      sso_role_name = ReadOnlyOps
      region = eu-west-1
  - kind: file
    filename: kubeconfig
    env: KUBECONFIG
    content: |
      apiVersion: v1
      kind: Config
      current-context: eks-core-us-east-1
      clusters:
        - { name: eks-core-us-east-1,     cluster: { server: https://core.eks.acme.internal } }
        - { name: eks-payments-us-east-1, cluster: { server: https://pay.eks.acme.internal } }
        - { name: eks-data-us-west-2,     cluster: { server: https://data.eks.acme.internal } }
        - { name: eks-edge-eu-west-1,     cluster: { server: https://edge.eks.acme.internal } }
        - { name: eks-ml-us-east-1,       cluster: { server: https://ml.eks.acme.internal } }
      contexts:
        - { name: eks-core-us-east-1,     context: { cluster: eks-core-us-east-1, user: aws-core } }
        - { name: eks-payments-us-east-1, context: { cluster: eks-payments-us-east-1, user: aws-pay } }
        - { name: eks-data-us-west-2,     context: { cluster: eks-data-us-west-2, user: aws-data } }
        - { name: eks-edge-eu-west-1,     context: { cluster: eks-edge-eu-west-1, user: aws-edge } }
        - { name: eks-ml-us-east-1,       context: { cluster: eks-ml-us-east-1, user: aws-ml } }
      users:
        - name: aws-core
          user: { exec: { apiVersion: client.authentication.k8s.io/v1beta1, command: aws, args: [eks, get-token, --cluster-name, core, --profile, acme-core] } }
        - name: aws-pay
          user: { exec: { apiVersion: client.authentication.k8s.io/v1beta1, command: aws, args: [eks, get-token, --cluster-name, payments, --profile, acme-payments] } }
        - name: aws-data
          user: { exec: { apiVersion: client.authentication.k8s.io/v1beta1, command: aws, args: [eks, get-token, --cluster-name, data, --profile, acme-data] } }
        - name: aws-edge
          user: { exec: { apiVersion: client.authentication.k8s.io/v1beta1, command: aws, args: [eks, get-token, --cluster-name, edge, --profile, acme-edge] } }
        - name: aws-ml
          user: { exec: { apiVersion: client.authentication.k8s.io/v1beta1, command: aws, args: [eks, get-token, --cluster-name, ml, --profile, acme-core] } }
  - { kind: path, glob: "~/.aws/sso/cache/**", access: read }
  - { kind: path, glob: "~/work/acme-infra/**", access: readwrite }
  - { kind: host, rule: "*.amazonaws.com:443" }
  - { kind: host, rule: "*.eks.acme.internal:443" }
  - { kind: host, rule: "a.*.datadoghq.com:443" }
  - { kind: host, rule: "10.40.0.0/16" }
  - { kind: host, rule: "!sts.gov-east-1.amazonaws.com" }
  - { kind: mcp, server: kubernetes, env: { KUBECONFIG: "{{env_file:kubeconfig}}" } }
  - { kind: mcp, server: datadog, env: { DD_API_KEY: "{{secret:bw/ops/dd-prod#api_key}}" } }
policy:
  rules: ask_all
  guard: sandboxed
  auto_off: 30m
  inherit_to_subagents: false
```

## 2. Compose Procedure & Tools

| Tool | Arguments | Purpose |
|---|---|---|
| `env_list` | `{}` | List all environments (`name`, `title`, `color`, `status`, `policy`, `active_here`). |
| `env_get` | `{ name }` | Read full definition (placeholders intact, never values) + last `checks`. |
| `env_put` | `{ env }` | Create or update `<name>.yaml`. Always saves `status: "draft"`; warns on suspected raw secrets. Denied inside guarded sessions (use `env_request_access` or ask the user). |
| `env_test` | `{ name, commands?, deny_paths?, deny_hosts? }` | Dry-run materialize + run probe commands + `deny_path`/`deny_host` probes; writes `checks` report. Agent draft tests run guarded and do not expand secret refs. |
| `env_draft` | `{ names, summary? }` | Render `EnvDraftCard` in chat with primitive summary, check badges, and human **Approve** button. |
| `env_request` | `{ names, reason }` | Ask the human to activate `approved` env(s) on this session (`HUMAN_ONLY`; rejects drafts). |
| `env_login` | `{ env, login, reason? }` | Post a human-only sign-in card (`EnvLoginCard`) in chat for a declared `login` primitive. Never runs the command itself. |
| `env_inventory_put` | `{ inventory }` | Save discovered workstation credential metadata (`machine.<engine>.inventory.yaml`, never secret values). Denied inside guarded sessions. |
| `env_search_access` | `{ query?, kinds? }` | Discover what exists outside the session by metadata only (vault names/notes, external managers, Machine inventory, MCP servers, other approved envs). Never returns secret values. |
| `env_request_access` | `{ env?, items, reason, scope? }` | Request one-press human grant for discovered items; posts an interactive card in chat and the Attention inbox (**Add to `<env>`** / **This session only** / **Deny**). Never self-approves. |

Follow this sequence every time:
1. **Ask intent & inspect existing:** Call `env_list()` first. Ask the user what the environment is for (customer/project/stage, read-only vs writes, whether `guard: sandboxed` and `auto_off` are desired).
2. **Discover safely:** Use only safe metadata commands (§4) and `secret_list()` to see what profiles, contexts, CLIs, and vault entries exist. Never print secret values.
3. **Propose grouping:** Summarize which profiles/contexts/hosts/paths/MCP servers belong together (e.g., split `prod` from `dev`, or bundle a customer's 4 AWS accounts + 5 EKS clusters). Move any raw dotfile secrets into the vault first (§6).
4. **Save draft (`env_put`):** Write the minimal bundle via `env_put({ env })`. Re-editing an approved env resets it to `draft` (active sessions keep their current snapshot until toggled off/on).
5. **Verify (`env_test`):** Test both positive reachability and negative boundaries before asking the human to approve:
   ```json
   {
     "name": "acme-prod",
     "commands": [
       "aws sts get-caller-identity --profile acme-core",
       "kubectl --context eks-core-us-east-1 auth can-i get pods"
     ],
     "deny_paths": ["~/.aws/credentials", "~/.ssh/id_ed25519"],
     "deny_hosts": ["example.org", "169.254.169.254:80"]
   }
   ```
   Iterate on `env_put` + `env_test` until `checks.passed == true`.
6. **Submit draft card (`env_draft`):** Call `env_draft({ names: ["acme-prod"], summary: "4 AWS SSO profiles, 5 EKS contexts, guarded prod policy" })` and wait for the user to press **Approve**.
7. **Show detail view & activate:** Call `show_view({ path: "/settings/environments/<name>" })` (opens beside the chat by default so the user can inspect Composition, Effective access, Checks, History, and Used by). Once approved, the user can toggle it in the Composer `+` → **Environments** sheet, or you can request activation with `env_request({ names: ["acme-prod"], reason: "..." })`.

## 3. Location Catalog (macOS & Linux)

Where tools look by default, how to override them in an environment, and whether files hold inline secrets. ("typical" marks paths that vary by tool version or XDG config.)

| Tool / Area | macOS / Linux paths | Env-var override | Format | Inline secrets? | How tool consumes it |
|---|---|---|---|---|---|
| **AWS config** | `~/.aws/config` | `AWS_CONFIG_FILE` | INI | No (watch `credential_process` args) | `AWS_PROFILE` / `--profile`; set `AWS_SDK_LOAD_CONFIG=1` |
| **AWS credentials** | `~/.aws/credentials` | `AWS_SHARED_CREDENTIALS_FILE` | INI | **Yes** (static keys / session tokens) | AWS CLI & SDKs; prefer SSO or filtered file with `{{secret:…}}` |
| **AWS SSO cache** | `~/.aws/sso/cache/*.json` | None standard | JSON | **Yes** (short-lived SSO access tokens) | Read by AWS CLI/SDK for SSO; grant `path` `read` |
| **AWS CLI cache** | `~/.aws/cli/cache/*.json` | None standard | JSON | **Yes** (cached STS assumed-role creds) | Read/written by `aws` CLI for role assumption |
| **AWS `credential_process`** | Configured inside `~/.aws/config` | `AWS_CONFIG_FILE` | Subprocess stdout JSON | No in config; helper holds auth | `aws`/SDK runs binary; grant `path` `read` to helper + its cache |
| **GCP gcloud configs** | `~/.config/gcloud/configurations/config_<name>` | `CLOUDSDK_CONFIG`, `CLOUDSDK_ACTIVE_CONFIG_NAME` | INI | No (tokens in `~/.config/gcloud/credentials.db`, `access_tokens.db` = **Yes**) | `gcloud --configuration` or `CLOUDSDK_ACTIVE_CONFIG_NAME` |
| **GCP ADC** | `~/.config/gcloud/application_default_credentials.json` | `GOOGLE_APPLICATION_CREDENTIALS` | JSON | **Yes** (OAuth refresh token or SA key) | Google Cloud SDKs, Terraform, client libs |
| **GCP SA key** | Custom JSON path | `GOOGLE_APPLICATION_CREDENTIALS` | JSON | **Yes** (PEM private key) | Store JSON in vault → `file` primitive + `env: GOOGLE_APPLICATION_CREDENTIALS` |
| **Azure** | `~/.azure/` (`azureProfile.json`, `msal_token_cache.*`, `clouds.config`) | `AZURE_CONFIG_DIR`, `AZURE_SUBSCRIPTION_ID`, `AZURE_CLIENT_SECRET` | JSON / INI | **Yes** (`msal_token_cache` unless OS keyring) | `az` CLI & Azure SDKs (`az account set`) |
| **Kubernetes** | `~/.kube/config` | `KUBECONFIG` (colon-separated list) | YAML | **Mixed** (`token`/`client-key-data` = **Yes**; `exec` plugins = **No**) | `kubectl`, `helm`, `k9s`, client-go (`--context` / `current-context`) |
| **rclone (S3/etc.)** | `~/.config/rclone/rclone.conf` (typical) | `RCLONE_CONFIG` | INI | **Yes** (access/secret keys, OAuth) | `rclone --config` or `RCLONE_CONFIG` |
| **s3cmd** | `~/.s3cfg` | `S3CMD_CONFIG` (or `-c`) | INI | **Yes** (access/secret keys) | `s3cmd -c <file>` |
| **MinIO `mc`** | `~/.mc/config.json` | `MC_CONFIG_DIR` | JSON | **Yes** (alias access/secret keys) | `mc --config-dir` |
| **boto (legacy)** | `~/.boto` | `BOTO_CONFIG`, `BOTO_PATH` | INI | **Yes** (access/secret keys) | Legacy boto / gsutil |
| **Docker** | `~/.docker/config.json` | `DOCKER_CONFIG` (dir) | JSON | **Mixed** (`auths` base64 = **Yes**; `credsStore`/`credHelpers` = keyring) | `docker`, `buildx`, `skopeo` |
| **Podman** | Linux: `$XDG_RUNTIME_DIR/containers/auth.json` or `~/.config/containers/auth.json`; macOS: `~/.config/containers/auth.json` (typical) | `REGISTRY_AUTH_FILE` | JSON | **Yes** (base64 registry auths) | `podman`, `buildah`, `skopeo` |
| **GitHub `gh`** | `~/.config/gh/hosts.yml` | `GH_CONFIG_DIR`, `GH_TOKEN`, `GITHUB_TOKEN` | YAML | **Mixed** (`oauth_token` if not in OS keyring) | `gh` CLI; env `GH_TOKEN` overrides file |
| **GitLab `glab`** | `~/.config/glab-cli/config.yml` (typical) | `GLAB_CONFIG_DIR`, `GITLAB_TOKEN` | YAML | **Yes** (API token) | `glab` CLI; `GITLAB_TOKEN` overrides |
| **git credentials** | `~/.git-credentials`, `~/.config/git/credentials` | `GIT_CONFIG_GLOBAL`, `GIT_ASKPASS` | URL lines | **Yes** (plaintext user:token) | `git credential-store` helper |
| **`.netrc`** | `~/.netrc` | `NETRC` (tool-dependent) | Key-value | **Yes** (machine login/password) | `curl -n`, `git`, `pip`, `go` |
| **npm / pnpm** | `~/.npmrc` | `NPM_CONFIG_USERCONFIG` | INI | **Yes** (`_authToken`, `_auth`) | `npm`, `pnpm`, `yarn` |
| **pip** | macOS: `~/Library/Application Support/pip/pip.conf` or `~/.config/pip/pip.conf`; Linux: `~/.config/pip/pip.conf` (also `~/.pip/pip.conf`) | `PIP_CONFIG_FILE`, `PIP_EXTRA_INDEX_URL` | INI | **Mixed** (creds inside index URLs = **Yes**) | `pip install` |
| **uv** | `~/.config/uv/uv.toml` (macOS also `~/Library/Application Support/uv/uv.toml`, typical) | `UV_CONFIG_FILE`, `UV_INDEX_<NAME>_PASSWORD` | TOML | **Mixed** (URL creds = **Yes**) | `uv pip` / `uv sync` |
| **cargo** | `~/.cargo/credentials.toml`, `~/.cargo/config.toml` | `CARGO_HOME`, `CARGO_REGISTRIES_<NAME>_TOKEN` | TOML | **Yes** (`credentials.toml`) | `cargo publish` / private registries |
| **helm** | macOS: `~/Library/Preferences/helm/registry/config.json`; Linux: `~/.config/helm/registry/config.json` (typical) | `HELM_REGISTRY_CONFIG`, `HELM_REPOSITORY_CONFIG` | JSON / YAML | **Yes** (OCI/repo credentials) | `helm registry` / `helm repo` |
| **Terraform** | `~/.terraform.d/credentials.tfrc.json`, `~/.terraformrc` | `TF_CLI_CONFIG_FILE`, `TF_TOKEN_<host>` | JSON / HCL | **Yes** (TFC/TFE API tokens) | `terraform init/plan/apply` |
| **OpenTofu** | `~/.tofurc`, `~/.terraform.d/credentials.tfrc.json` (typical) | `TOFU_CLI_CONFIG_FILE`, `TF_CLI_CONFIG_FILE`, `TF_TOKEN_<host>` | HCL / JSON | **Yes** (registry/backend tokens) | `tofu` CLI |
| **Pulumi** | `~/.pulumi/credentials.json` | `PULUMI_HOME`, `PULUMI_ACCESS_TOKEN` | JSON | **Yes** (backend access tokens) | `pulumi` CLI |
| **SSH** | `~/.ssh/config`, `~/.ssh/known_hosts`, `~/.ssh/id_*` | `GIT_SSH_COMMAND="ssh -F …"`, `SSH_AUTH_SOCK` | OpenSSH / PEM | **Yes** (`id_*` private keys; `config` = No) | `ssh`, `scp`, `git`, `rsync`; never paste keys |
| **Postgres** | `~/.pgpass`, `~/.pg_service.conf` | `PGPASSFILE`, `PGSERVICEFILE`, `PGPASSWORD` | Colon-sep / INI | **Yes** (`.pgpass`; must be mode `0600`) | `psql`, `pg_dump`, libpq |
| **MySQL** | `~/.my.cnf`, `~/.mylogin.cnf` | `--defaults-extra-file`, `MYSQL_PWD` | INI / binary | **Yes** (client password) | `mysql`, `mysqldump` |
| **Vault / OpenBao** | `~/.vault-token` | `VAULT_TOKEN`, `VAULT_ADDR`, `BAO_TOKEN`, `BAO_ADDR` | Raw token | **Yes** (bearer token) | `vault`, `bao` CLI |
| **1Password `op`** | `~/.config/op/config` (typical) | `OP_CONFIG_DIR`, `OP_SERVICE_ACCOUNT_TOKEN`, `OP_ACCOUNT` | JSON | **Mixed** (account metadata + session cache) | `op` CLI (service account token preferred for headless) |
| **Cloudflare `wrangler`** | macOS: `~/Library/Preferences/.wrangler/config/default.toml`; Linux: `~/.config/.wrangler/config/default.toml` (typical) | `CLOUDFLARE_API_TOKEN`, `CLOUDFLARE_ACCOUNT_ID` | TOML | **Yes** (OAuth token) | `wrangler`; API token env var overrides file |
| **Vercel** | macOS: `~/Library/Application Support/com.vercel.cli/auth.json`; Linux: `~/.local/share/com.vercel.cli/auth.json` (typical) | `VERCEL_TOKEN` | JSON | **Yes** (bearer token) | `vercel --token` or `VERCEL_TOKEN` |
| **Fly (`flyctl`)** | `~/.fly/config.yml` (typical) | `FLY_API_TOKEN`, `FLY_ACCESS_TOKEN` | YAML | **Yes** (access token) | `fly` / `flyctl` |
| **DigitalOcean `doctl`** | macOS: `~/Library/Application Support/doctl/config.yaml`; Linux: `~/.config/doctl/config.yaml` (typical) | `DIGITALOCEAN_ACCESS_TOKEN`, `doctl -c` | YAML | **Yes** (per-context API tokens) | `doctl --context` or env token |
| **Hetzner `hcloud`** | macOS: `~/Library/Application Support/hcloud/cli.toml`; Linux: `~/.config/hcloud/cli.toml` (typical) | `HCLOUD_CONFIG`, `HCLOUD_TOKEN` | TOML | **Yes** (per-context API tokens) | `hcloud --context` or `HCLOUD_TOKEN` |
| **ArgoCD** | `~/.config/argocd/config` (typical) | `ARGOCD_AUTH_TOKEN`, `ARGOCD_SERVER`, `--config` | YAML | **Yes** (JWT auth tokens) | `argocd` CLI |

## 4. Safe Discovery Commands (Names & Metadata Only)

Run only commands that enumerate names, contexts, accounts, or variable keys — **never echo values**.

```bash
# AWS profiles (section headers only; never read ~/.aws/credentials values)
aws configure list-profiles 2>/dev/null
grep -nE '^\[profile ' ~/.aws/config 2>/dev/null
grep -nE '^\[[^]]+\]' ~/.aws/credentials 2>/dev/null

# Kubernetes contexts & cluster names (NEVER pass --raw)
kubectl config get-contexts -o name 2>/dev/null
kubectl config view -o jsonpath='{range .contexts[*]}{.name}{"\t"}{.context.cluster}{"\t"}{.context.user}{"\n"}{end}' 2>/dev/null

# GCP, Azure, S3/Docker, Git & PaaS CLIs (names/status only)
gcloud config configurations list 2>/dev/null
az account list --query '[].{name:name,id:id,default:isDefault}' -o table 2>/dev/null
rclone listremotes 2>/dev/null
jq -r '{credsStore, credHelpers, registries: (.auths // {} | keys)}' ~/.docker/config.json 2>/dev/null
gh auth status 2>&1; glab auth status 2>&1
doctl auth list 2>/dev/null; hcloud context list 2>/dev/null; argocd context 2>/dev/null; op account list 2>/dev/null

# Shell dotfiles & current env: VARIABLE NAMES ONLY (never echo values)
grep -nE '^[[:space:]]*(export[[:space:]]+)?[A-Z_][A-Z0-9_]*=' ~/.zshrc ~/.bashrc ~/.zprofile 2>/dev/null | cut -d= -f1
env | cut -d= -f1 | sort
```

Also call `secret_list()` (returns vault names, versions, notes — never values) and `env_list()` before composing.

## 5. Building Filtered Config Files

Instead of granting access to a user's entire `~/.aws/config` or `~/.kube/config`, emit a minimal **`file` primitive** containing only the approved profiles/contexts. The runtime writes it with mode `0600` under `<runtime>/env/<session>/<filename>` and sets its `env` variable.

- **AWS (`aws-config` → `AWS_CONFIG_FILE`):** Include only the selected `[profile …]` stanzas (SSO, `role_arn`, or `credential_process`). Pair SSO profiles with `path` read access on `~/.aws/sso/cache/**` (and `~/.aws/cli/cache/**` if role-chaining) — **do not** grant `~/.aws/credentials`. If static keys are unavoidable, store them in the vault and pass them via `secret` primitives (`AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`) or a `file` (`aws-credentials`, `env: AWS_SHARED_CREDENTIALS_FILE`) using `{{secret:…}}` placeholders.
- **Kubernetes (`kubeconfig` → `KUBECONFIG`):** Copy only the chosen `clusters`, `contexts`, and `users` (include `certificate-authority-data`, which is a public CA cert). **Prefer `exec` users** (`aws eks get-token`, `gke-gcloud-auth-plugin`, `kubelogin`) over static credentials. If a static bearer token or client key is required, move it to the vault (§6) and reference `token: "{{secret:…}}"` — never paste raw tokens or `client-key-data`.
- **Other filtered files:** `.pgpass` (`env: PGPASSFILE`, `mode: 0o600`, `host:5432:db:user:{{secret:pg-pass}}`), `.npmrc` (`env: NPM_CONFIG_USERCONFIG`, `//registry.example.com/:_authToken={{secret:npm-tok}}`), `rclone.conf` (`env: RCLONE_CONFIG`), or `ssh-config` wired via `var` `GIT_SSH_COMMAND="ssh -F {{env_file:ssh-config}}"`.
- **Sharing generated files with MCP servers:** Reference `{{env_file:<filename>}}` inside `mcp.env` (e.g., `KUBECONFIG: "{{env_file:kubeconfig}}"`).

## 6. Spotting Dotfile Secrets & Moving Them to the Vault Blind

When inspecting dotfiles or tool configs, identify secrets by **key name or signature** without ever printing the value:

| Signal | Patterns to flag |
|---|---|
| **Key names** | `*_KEY`, `*_SECRET`, `*_TOKEN`, `*_PASSWORD`, `*_PASS`, `*_PAT`, `*_AUTH`, `*_CREDENTIAL*`, `*_PRIVATE*`, `*_API_*`, `*_DSN`, `DATABASE_URL`, `*_SIGNING_*` |
| **Token prefixes** | `AKIA` / `ASIA` (AWS), `ghp_` / `gho_` / `ghu_` / `ghs_` / `github_pat_` (GitHub), `glpat-` (GitLab), `sk-` / `sk-proj-` / `sk-ant-` (OpenAI/Anthropic/Stripe), `xoxb-` / `xoxp-` / `xoxa-` (Slack), `npm_`, `pypi-`, `hvs.` / `s.` (Vault), `ops_` (1Password), `dop_v1_` (DigitalOcean) |
| **Structure / entropy** | `-----BEGIN .* PRIVATE KEY-----` PEM blocks; `https://user:pass@host` URLs; base64 `auths`/`client-key-data`; ≥20-char high-entropy alphanumeric/base64 values |

Check presence safely without outputting content: e.g., `grep -qE 'AKIA|ghp_|sk-|-----BEGIN' <file> && echo "contains secret material"`.

**Move to the vault WITHOUT reading the value into chat:**
1. **Already in a local file or command output → `secret_capture`:** Runs the inner tool quietly and stores stdout (trimmed, or regex capture group 1 via `pattern`) directly in the vault. Returns only a byte-count receipt; the value never enters the conversation.
   ```json
   {
     "name": "acme-dd-api-key",
     "tool": "read_file",
     "args": { "path": "/Users/alice/.zshrc" },
     "pattern": "DATADOG_API_KEY=['\"]?([^'\"\\s]+)",
     "note": "Acme Datadog API key captured from ~/.zshrc"
   }
   ```
   Also works with `"tool": "shell"` (e.g., extracting one INI/JSON field with `jq -r` or `awk`). Pass `"replace": true` only when updating an existing vault entry.
2. **Not on disk or needs rotation → `secret_request`:** Opens a masked form card in the user's app (`{ name, note }` for one secret, or `{ title, fields: [{ name, label, masked?, note? }], destination? }` for multiple or external AWS/Bitwarden storage). Receipt gives the `{{secret:…}}` ref. Never ask the user to paste a secret into chat.
3. **Manual user option:** The user can also run `t --secret-set <name>` in their own terminal.

## 7. Host Rule Cookbook & Always-Denied Private Ranges

**Wildcard grammar:**
- `*` — any **public** host on any port (never matches private/metadata ranges).
- `*.example.com` — any subdomain depth ≥ 1 (does **not** match apex `example.com` or `evil-example.com`).
- `a.*.example.com` — mid-label `*` matches **exactly one** DNS label.
- `host:port` / `*.example.com:443` — exact port; omitting `:port` allows any port.
- `10.40.0.0/16` or `10.40.0.0/16:443` or `[fd00::/8]:443` — explicit CIDR opt-in for a private range.
- `!<rule>` — negation; **deny always beats allow** (including across merged environments).

| Use case | Loose (dev / exploratory) | Least-privilege (recommended for prod) |
|---|---|---|
| **General public web** | `*` | Enumerate exact domains + `:443` |
| **AWS regional APIs** | `*.amazonaws.com:443` | `*.us-east-1.amazonaws.com:443`, `*.us-west-2.amazonaws.com:443`, `!sts.gov-east-1.amazonaws.com` |
| **AWS STS / IAM** | `*.amazonaws.com:443` | `sts.amazonaws.com:443`, `sts.*.amazonaws.com:443`, `iam.amazonaws.com:443` |
| **AWS SSO (Identity Center)** | `*.amazonaws.com:443`, `*.awsapps.com:443` | `acme.awsapps.com:443`, `oidc.us-east-1.amazonaws.com:443`, `portal.sso.us-east-1.amazonaws.com:443` |
| **AWS EKS** | `*.eks.amazonaws.com:443`, `*.eks.*.amazonaws.com:443` | `*.gr7.us-east-1.eks.amazonaws.com:443` (or private cluster `*.eks.acme.internal:443` + VPC CIDR) |
| **AWS ECR** | `*.amazonaws.com:443` | `api.ecr.us-east-1.amazonaws.com:443`, `*.dkr.ecr.us-east-1.amazonaws.com:443`, `*.s3.us-east-1.amazonaws.com:443` |
| **GitHub** | `*.github.com:443`, `*.githubusercontent.com:443` | `github.com:443`, `api.github.com:443`, `raw.githubusercontent.com:443` (add `github.com:22` for SSH) |
| **PyPI / private index** | `pypi.org:443`, `*.pythonhosted.org:443` | `pypi.org:443`, `files.pythonhosted.org:443`, `pypi.acme.internal:443` |
| **Datadog** | `*.datadoghq.com:443` | `api.datadoghq.com:443`, `a.*.datadoghq.com:443` (EU: `api.datadoghq.eu:443`) |

**Always-denied private & metadata ranges:** `127.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16` (cloud metadata `169.254.169.254`), `0.0.0.0/8`, `::1/128`, `fc00::/7`, `fe80::/10`, `localhost`, and `*.localhost`. Never matched by `*` or wildcard host rules; the daemon proxy resolves DNS and checks **every resolved IP** (preventing DNS-rebinding SSRF). Only an explicit positive CIDR or exact host/IP rule opens a private target.

## 8. Guard Mode (`guard: sandboxed`) Notes

- **`guard: off`:** Applies env vars, materialized files, MCP unhiding, and `policy.rules`. `path` and `host` primitives remain **advisory** (evaluated by `explain()` and static `env_test` checks, not kernel-enforced).
- **`guard: sandboxed`:** Wraps every `shell`, PTY, env-bound stdio MCP, and ACP spawn in `t guard-exec` (`nono` OS sandbox: Seatbelt on macOS, Landlock + seccomp on Linux) plus an in-daemon loopback HTTP CONNECT/SOCKS5 proxy (`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`, `NO_PROXY=""`).
  - **Blocks:** all filesystem access outside minimal OS roots, `<runtime>/env/<session>/` (read-only), session `cwd` (`readwrite`, or `read` under `rules: read_only`), and declared `path` globs; all direct outbound sockets and any proxied host/IP rejected by `explain()`.
  - **Shell persistence trade-off:** Guarded `shell()` runs per-call via `t guard-exec -- bash -c …`. `cwd` and exported scalar env vars persist across calls; shell functions, aliases, non-exported locals, and background jobs do not.
  - **Nested sandbox limitation (macOS exit 71):** macOS forbids `sandbox_init` inside an already-sandboxed process (`EX_OSERR` = exit 71). Inside a guarded environment, inner sandboxes of coding harnesses **must be disabled** so theuth's outer OS jail is the single boundary:
    - **Claude Code:** pass `--settings '{"sandbox":{"enabled":false}}'` when running `claude` directly (or `_meta.claudeCode.options.settings = {"sandbox":{"enabled":false}}` + `options.sandbox = {"enabled":false}` over `claude-agent-acp`). Do **not** rely on `CLAUDE_CODE_DISABLE_SANDBOX` (it is not a real Claude Code env var). Managed Claude ACP harnesses receive the real settings JSON automatically.
    - **Codex:** pass `--sandbox danger-full-access` (or `-c sandbox_mode="danger-full-access"`) for direct `codex` CLI invocations; managed `codex-acp` sessions are automatically switched to `agent-full-access` mode.
  - **Platform support:** macOS and Linux are supported. **Windows is unsupported for guard confinement** — `fence: standard` / `strict` fail closed with an explicit error and never silently downgrade (host-tier `fence: open` works on Windows). `guard: vm` is reserved and rejected in v1.

## 9. Sign-in Flows (`login` Primitive)

Interactive SSO and CLI sign-ins (`aws sso login`, `gcloud auth login`, `az login`, `tsh login`, `argocd login --sso`, `op signin`) cannot run inside a sandbox and must **never** be executed by an agent. Model them with the `login` primitive instead:

```yaml
primitives:
  - kind: login
    name: corp-sso                                            # unique within env, ^[a-z0-9][a-z0-9-]{0,47}$
    command: "aws sso login --sso-session corp"               # runs outside sandbox on human press only
    check: "aws sts get-caller-identity --profile prod-admin" # exit 0 = signed in (15 s timeout)
    device_code: false                                        # true forces device-code URL + code on the card
    interactive: true                                         # default true: runs in a visible PTY for MFA/passphrases
    grants:                                                   # optional extra cache grants for guard: sandboxed
      - { glob: "~/.aws/cli/cache/**", access: readwrite }
```

**Composition rules:**
- **One `login` per `sso-session`, one `check` per env:** When an environment bundles multiple AWS accounts/profiles sharing `[sso-session corp]`, add a single `login` for `corp-sso` (`aws sso login --sso-session corp`) and set `check` to a fast read-only identity probe for that environment's primary profile (e.g. `aws sts get-caller-identity --profile prod-admin`).
- **Automatic AWS SSO cache isolation:** For `aws sso login --sso-session <S>` (and legacy `sso_start_url` profiles), the materializer automatically computes the exact cache file hash (`~/.aws/sso/cache/<sha1>.json` `readwrite`) plus `~/.aws/cli/cache/**` (`readwrite`) so other SSO orgs' tokens stay unreadable under `guard: sandboxed`. Do not grant broad `~/.aws/sso/cache/**` when an env uses `login` + `aws-config`.
- **MFA, TOTP, key passphrases, and biometric prompts:** Keep `interactive: true` (the default) for commands that may prompt for MFA codes (`mfa_serial` assume-role), SSH/GPG passphrases, or `op` biometrics. On human press, theuth opens a visible PTY for the user to complete prompts directly — theuth never types into it, and output is secret-scrubbed.
- **Remote / headless engines:** When the engine has no local display or is remote, theuth automatically runs in device-code mode (appending `--use-device-code` for `aws sso login`) and displays the verification URL and user code on the card.
- **Never run login commands yourself:** If a tool fails with an expired SSO/CLI token — or if `get_session_environments` / `env_list` shows `needs_login: true` or a short remaining credential lifetime (`login_expires_at_ms`) before starting a long job — **do not** run `aws sso login` / `gcloud auth login` / `az login` in `shell` or `pty`. Call `env_login({ env, login, reason })` instead; it posts a sign-in card in chat and returns immediately so the human can press **Sign in** and refresh credentials safely.

## 10. Policy Rules Guidance

`policy.rules` plugs into the mandatory approval choke point (`AlwaysAskWhy::Environment { name, envs }`) **per call**: it applies only to tool calls attributed to that environment (its MCP servers, explicit path grants, positive host allow rules, `env_*` tools acting on it, or `shell`/`start`/`show_pty` commands passing `env: ["<name>"]`). For attributed calls, it enforces human approval even when global approvals are off, cannot be answered by the double, and denies when the owner is absent; `read_only` hard-denies mutating calls that use the env (while allowing unrelated writes elsewhere). Calls that use no active environment follow only the session's normal approval settings. When `auto_off` expires, env-bound processes, per-env MCP instances, the guard proxy, and `<runtime>/env/<session>/` are torn down automatically.

| Workload profile | `policy.rules` | `policy.fence` | `policy.auto_off` | `color` |
|---|---|---|---|---|
| **Prod / root / IAM admin / billing** | `ask_all` | `standard` (or `strict` on request) | `15m` or `30m` | `orange` or `red` |
| **Prod triage / read-only observability** | `read_only` | `standard` | `1h` | `green` |
| **Staging / shared infra (writes needed)** | `ask_writes` | `open` or `standard` | `1h` or `2h` | `blue` or `purple` |
| **Local dev / scratch / non-sensitive** | `normal` | `open` | `null` (or `4h`) | `neutral` or `blue` |

## 11. Multi-Environment Rollout Pattern (Dev / Staging / Prod)

Approval rules and credentials apply **per call** to the environment(s) each call uses, so having `prod` (`ask_all`) active alongside `dev` (`normal`) no longer forces approvals on unrelated local commands or `dev` work — only commands passing `env: ["prod"]` or touching `prod`'s MCP servers/paths/hosts ask for approval. For multi-stage rollouts (dev → staging → prod), you can either:

1. **Keep multiple envs active and pass `env: ["<name>"]` explicitly per command:** omit `env` for local/uncredentialed commands, pass `env: ["dev"]` for dev commands, and pass `env: ["prod"]` only when targeting prod.
2. **Pin `prod` as `available` in project/workspace defaults:** Set `dev` (or `staging`) to `mode: "on"` so new sessions start ready for routine work, and set `prod` to `mode: "available"` so it stays off (and outside the session's guard fence) until explicitly toggled on.
3. **Parent coordinator + per-environment child sessions:** Spawn dedicated child sessions narrowed to one environment each when you also want a narrower session-wide guard fence per stage. Subagents inherit the parent's active set and apply the same per-call attribution inside the child.

## 12. Discovering Missing Access & Requesting It (`env_search_access` / `env_request_access`)

When a command or tool call fails because the active environment does not include a secret, AWS profile, Kubernetes context, MCP server, host, or path:

1. **Discover safely by metadata only (`env_search_access`):** Call `env_search_access({ query, kinds })` to see what exists outside the session (vault secret names/notes, connected external secret manager entries, Machine inventory items, configured MCP servers, and other approved environments). Check `where` to see which parent/ancestor environments already hold it and `in_session` to confirm what is missing.
   - If `policy.discoverable` is `false` on an active environment, `env_search_access` returns only items already in the session — do not probe disk or dotfiles to work around it.
2. **Ask with a one-line reason (`env_request_access`):** Call `env_request_access({ env?, items: [{ kind, name }], reason, scope? })`:
   - `env` may be omitted when the session has a single active environment; otherwise name the target environment explicitly.
   - `scope` defaults to `"env"` (proposes adding to the environment and any narrower parent chain levels listed in `widens`); pass `"session"` when you only need temporary access for the current chat.
   - Keep `reason` to one clear line explaining why the task needs the item.
   - Identical pending requests are deduplicated automatically (returns the existing `request_id`).
3. **Wait for the human's one-press decision:** The request appears both in chat (`AccessRequestCard`) and in the **Attention inbox** with three human-only buttons:
   - **Add to `<env>`** — writes a new approved revision on every level in `widens` (parent first), rematerializes live sessions, and emits `environments.changed@1 AccessGranted`. Your next tool call will succeed.
   - **This session only** — merges an ephemeral grant into this session's overlay until the session ends or the environment is toggled off.
   - **Deny** — returns `status: "denied"` plus the user's optional note (visible in a subsequent `env_list` or `env_request_access` and emitted as `AccessDenied`). Respect the denial and follow the user's note instead of re-requesting the same item.
4. **Hard rules:**
   - **Never ask the user to paste a secret into chat** — use `env_search_access` + `env_request_access` for existing secrets, or `secret_request` if the secret is not yet in a vault/manager.
   - **Never try to read credential files directly** (`~/.aws/credentials`, `~/.kube/config`, `~/.ssh/id_*`, `~/.netrc`, etc.) to work around a missing grant.
