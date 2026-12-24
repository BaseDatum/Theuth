# Lane L4: UI Agent Forms (`AgentDetail` Overview/Runtime & `HireWizard`)

**Feature:** Optional `org` tag on roster agents (design `docs/design/255-orgtag-plan.md`, board T-876).
**Worker rules:**
- Write code and Vitest unit/component tests **only**. Do **NOT** run `npm install`, `bun install`, `cargo`, or build commands. One integrator regenerates wire bindings and runs typecheck/tests for all lanes together.
- Edit **ONLY** your OWNED files listed below. Never modify another lane's files (do NOT edit `org-groups.ts`, `identity.tsx`, or `AgentsView.tsx` — those belong to L3).
- Do not hardcode any machine hostname, path, or username.
- Follow every literal string, DOM `id`, `aria-label`, and function signature from the frozen contract verbatim.

---

## 1. Goal

Expose viewing and editing of the optional `org` tag in the Agent Detail screen and the Hire Wizard without disturbing any existing test assertions or `theuth` root behavior:
1. **`AgentDetail.tsx`**:
   - Show `<OrgBadge org={file.data.org} />` in the header alongside `<MemoryBadge />`.
   - On the `Overview` tab's `Identity` card (for non-root agents only, `!root`), show an `Org` row displaying `f.org ?? dim('none')` and a `Change` link to `/agents/$name/runtime`.
   - On the `Runtime` tab's `Reporting line` section (for non-root agents only, `!root`), add a free-text `Organisation` input (`id="rt-org"`) with `<datalist id="rt-org-options">` suggestions from `distinctOrgs(agents ?? [])`, client-side validation via `orgError(d.org)`, and **clean key omission** so untouched `org` never adds an unexpected key to `agent_put` payloads.
2. **`HireWizard.tsx` & `wizard.ts`**:
   - On the `role` step (`"Where does it sit?"`), add the optional `Organisation` input (`id="ro-org"`) with `<datalist id="ro-org-options">`.
   - Validate `d.org` on the `role` step using `orgError(d.org)` in `wizard.ts`.
   - Include `['Organisation', ...]` on the `Review` step.
   - Normalize `org` in `toFile(d, paused)`: include `org` trimmed when non-empty, omit when empty/blank.

---

## 2. Owned Files (Create or Edit ONLY These)

1. `crates/desktop/ui/src/components/agents/AgentDetail.tsx`
2. `crates/desktop/ui/src/components/agents/AgentDetail.org.test.tsx` (create new)
3. `crates/desktop/ui/src/components/agents/HireWizard.tsx`
4. `crates/desktop/ui/src/components/agents/wizard.ts`
5. `crates/desktop/ui/src/components/agents/wizard.test.ts`

## 3. Files You May Read (Do NOT Edit)

- `docs/design/255-orgtag-plan.md`
- `crates/desktop/ui/src/components/agents/org-groups.ts` (frozen contract exports!)
- `crates/desktop/ui/src/components/agents/identity.tsx` (frozen `OrgBadge` export!)
- `crates/desktop/ui/src/components/agents/AgentDetail.root.test.ts`
- `crates/desktop/ui/src/components/agents/AgentDetail.reportsTo.test.ts`
- `crates/desktop/ui/src/components/agents/RuntimeAccessFields.tsx`
- `crates/desktop/ui/src/components/agents/environments-lock.ts`

---

## 4. Frozen Contract (Already Committed on `plan-orgtag`)

Import directly from these files (do NOT edit them):
- From `./org-groups`:
  - `ORG_MAX_CHARS` (`64`)
  - `ERR_ORG_CONTROL_CHARS` (`'Organisation cannot contain control characters.'`)
  - `ERR_ORG_TOO_LONG` (`'Organisation must be 64 characters or fewer.'`)
  - `normalizeOrg(org: string | null | undefined): string | null`
  - `orgError(org: string | null | undefined): string | null`
  - `distinctOrgs(agents: readonly AgentSummary[], remote?: readonly RemoteAgent[]): string[]`
- From `./identity`:
  - `OrgBadge({ org, className }: { org: string | null | undefined; className?: string })`

After the integrator runs `just wire-schema-accept && just ts`, `AgentFile` (and therefore `Draft`) has `org?: string | null`.

---

## 5. Step-by-Step Work

### Step 1: `crates/desktop/ui/src/components/agents/wizard.ts`
1. Import `normalizeOrg`, `orgError` from `./org-groups`.
2. In `emptyDraft()`: keep `org` omitted (do NOT add `org: null` or `org: ''`, so existing `emptyDraft()` snapshots stay clean).
3. In `validate(step, d, taken, tails)` under `case 'role':`:
   ```ts
   const org = orgError(d.org)
   if (org) e.org = org
   ```
4. In `toFile(d, paused)`:
   - Normalize `const org = normalizeOrg(d.org)`.
   - Omit `org` when `org === null` (delete/destructure `org: _org` from `d`, then spread `...(org ? { org } : {})`):
     ```ts
     export function toFile(d: Draft, paused: boolean): AgentFile {
       const { org: rawOrg, ...rest } = d
       const org = normalizeOrg(rawOrg)
       return {
         ...rest,
         ...(org ? { org } : {}),
         title: d.title.trim(),
         capabilities: d.capabilities?.trim() || null,
         model: d.model || null,
         effort: d.effort || null,
         tools: d.tools || null,
         streams: d.streams ?? STREAMS_DEFAULT,
         paused,
         proposed_by: null,
       }
     }
     ```
   - This ensures existing `wizard.test.ts` expectations pass and wire payloads stay clean when `org` is unset.

### Step 2: `crates/desktop/ui/src/components/agents/HireWizard.tsx`
1. Import `distinctOrgs` from `./org-groups`.
2. In `StepBody` under `case 'role':`, right below the `Reports to` `<Field>`:
   - Compute `const orgSuggestions = distinctOrgs(agents.data ?? [])`.
   - Render:
     ```tsx
     <Field
       label="Organisation"
       id="ro-org"
       hint="Optional grouping tag shown in the Agents view. Presentation only."
       error={err('org')}
     >
       <Input
         id="ro-org"
         list="ro-org-options"
         value={d.org ?? ''}
         placeholder="e.g. 4aDay, GSC"
         maxLength={64}
         onChange={(e) => set('org', e.target.value || undefined)}
       />
       {orgSuggestions.length > 0 && (
         <datalist id="ro-org-options">
           {orgSuggestions.map((o) => (
             <option key={o} value={o} />
           ))}
         </datalist>
       )}
     </Field>
     ```
3. In `Review({ d })` (around L337):
   - Right after `['Reports to', d.reports_to],`, add:
     `['Organisation', d.org?.trim() || <span className="text-fg-tertiary">none</span>],`

### Step 3: `crates/desktop/ui/src/components/agents/AgentDetail.tsx`
**CRITICAL COMPATIBILITY INVARIANT:** Read `AgentDetail.root.test.ts` (L128) and `AgentDetail.reportsTo.test.ts` (L149)! Both assert:
`expect(Object.keys(puts()[0]!).sort()).toEqual(Object.keys(before).sort())`.
Follow the exact key-preservation pattern below so neither test breaks!

1. Imports:
   - Import `OrgBadge` from `./identity`.
   - Import `distinctOrgs`, `normalizeOrg`, `orgError` from `./org-groups`.
2. **Header** (around L95):
   - Render `<OrgBadge org={file.data.org} />` right beside `<MemoryBadge agent={file.data} />`.
3. **Overview tab → Identity card** (around L214–245):
   - For non-root agents (`!root`), include an `Org` row right after `Reports to`:
     ```tsx
     ...(!root
       ? [
           [
             'Org',
             <span className="flex items-baseline gap-2">
               <span className="min-w-0 truncate">{f.org ?? dim('none')}</span>
               <Link
                 to="/agents/$name/$tab"
                 params={{ name: f.name, tab: 'runtime' }}
                 aria-label="Change organisation"
                 className="shrink-0 text-xs text-fg-tertiary hover:text-primary hover:underline"
               >
                 Change
               </Link>
             </span>,
           ] as [string, React.ReactNode],
         ]
       : []),
     ```
   - For `root` (`theuth`), omit the `Org` row completely.
4. **Runtime tab → Reporting line section** (around L482–582):
   - In `invalid`: add `|| orgError(d.org) !== null`.
   - In `edit`: handle `k === 'org'` just like `k === 'environments'`:
     ```ts
     if (k === 'org') {
       const raw = v as string | null | undefined
       const cleared = raw == null || raw === ''
       setD(({ org: _, ...rest }) => (cleared ? rest : { ...rest, org: raw }))
       return
     }
     ```
     Check what this does:
     - If `f` had NO `org` key and the user never edits `rt-org`: `d` has NO `org` key → `Object.keys(draft)` matches `Object.keys(f)` identically!
     - If `f` had NO `org` key, the user types `"GSC"`, then deletes it back to `""`: `org` key is stripped again → `dirty` returns to `false` cleanly!
     - If `f` had `org: "4aDay"`, and the user clears it to `""`: `org` key is omitted from `draft` → `dirty` is `true`, and `agent_put` sends `AgentFile` without `org` (so the engine clears `org` to `None` on disk!).
     - When saving (`onClick` on `Save changes`), normalize trimmed `org` right before calling `agentPutPayload(...)`:
       ```ts
       const savePayload = () => {
         if (!('org' in draft)) return agentPutPayload(draft)
         const trimmed = normalizeOrg(draft.org)
         const { org: _raw, ...rest } = draft
         return agentPutPayload(trimmed ? { ...rest, org: trimmed } : rest)
       }
       ```
       Verify: when `f` had no `org` and user only changed `reports_to`, `'org' in draft` is `false`, so `savePayload()` returns the exact `{ ...draft }` with unchanged keys! When user typed `"  GSC  "`, `savePayload()` trims it to `"GSC"`. When user typed `"   "` on an agent that had `org: "4aDay"`, `savePayload()` omits `org` so the backend clears it!
   - In the `!root` `Reporting line` section (around L520):
     Wrap `ManagerField` and the new `OrgField` in `<div className="grid gap-4 sm:grid-cols-2">`:
     ```tsx
     {!root && (
       <section>
         <h4 className="mb-3 text-sm font-semibold">Reporting line</h4>
         <div className="grid gap-4 sm:grid-cols-2">
           <ManagerField current={d.reports_to} saved={f.reports_to} self={f.name} agents={agents} set={(v) => edit('reports_to', v)} />
           <OrgField value={d.org ?? ''} suggestions={distinctOrgs(agents ?? [])} error={orgError(d.org) ?? undefined} set={(v) => edit('org', v)} />
         </div>
       </section>
     )}
     ```
   - Define helper `OrgField`:
     ```tsx
     function OrgField({ value, suggestions, error, set }: { value: string; suggestions: string[]; error?: string; set: (v: string) => void }) {
       return (
         <Field label="Organisation" id="rt-org" hint="Optional grouping tag shown in the Agents view. Presentation only." error={error}>
           <Input
             id="rt-org"
             list="rt-org-options"
             value={value}
             placeholder="e.g. 4aDay, GSC"
             maxLength={64}
             aria-invalid={!!error}
             onChange={(e) => set(e.target.value)}
           />
           {suggestions.length > 0 && (
             <datalist id="rt-org-options">
               {suggestions.map((o) => (
                 <option key={o} value={o} />
               ))}
             </datalist>
           )}
         </Field>
       )
     }
     ```
   - Notice: `root` (`theuth`) does NOT render `Reporting line`, so `rt-org` never appears on `theuth` and `AgentDetail.root.test.ts` stays 100% green.

---

## 6. Required Tests

### `crates/desktop/ui/src/components/agents/wizard.test.ts`
Add tests verifying:
- `validate('role', draft({ org: '4aDay' }), roster)` returns `{}`.
- `validate('role', draft({ org: 'x'.repeat(65) }), roster).org` equals `ERR_ORG_TOO_LONG`.
- `validate('role', draft({ org: 'a\nb' }), roster).org` equals `ERR_ORG_CONTROL_CHARS`.
- `toFile(draft({ org: '  GSC  ' }), false).org` is `'GSC'`.
- `toFile(draft({ org: '   ' }), false)` does **not** have `'org'` key (or `org` is `undefined`).

### `crates/desktop/ui/src/components/agents/AgentDetail.org.test.tsx` (new file)
Follow `AgentDetail.reportsTo.test.ts`'s exact Vitest + React 19 `createRoot` + `makeApi` test setup:
1. Header renders `[data-slot="org-badge"]` with `"4aDay"` when `file.org === "4aDay"`, and omits it when `file.org` is absent.
2. Overview `Identity` card shows `Org` row with `"4aDay"` (or `"none"` when absent) and `Change` link to `/agents/ops/runtime`; root `theuth` Overview does NOT show an `Org` row.
3. Runtime tab shows `#rt-org` (`Organisation`) with `#rt-org-options` `<datalist>` containing distinct orgs from the roster, and does NOT render `#rt-org` for `theuth`.
4. Editing `#rt-org` from unset to `"  GSC  "` enables `Save changes` and sends `agent_put` with `org: "GSC"` (trimmed).
5. Clearing `#rt-org` from `"4aDay"` to `""` enables `Save changes` and sends `agent_put` without `org` (`'org' in sent === false`).
6. Entering >64 chars or control chars disables `Save changes` and displays the inline validation error.
7. Editing an unrelated field (e.g. `MCP servers`) when `org` was unset does NOT add an `org` key to the `agent_put` payload.

---

## 7. Acceptance Criteria

- [ ] `AgentDetail` header, Overview, and Runtime tabs display and edit `org` cleanly for hired agents and omit `org` controls for `theuth`.
- [ ] `HireWizard` Role and Review steps support optional `org` with datalist autocomplete and validation.
- [ ] Untouched `org` never injects extra keys into `agent_put` payloads (`AgentDetail.root.test.ts` and `AgentDetail.reportsTo.test.ts` stay green).
- [ ] Only the 5 owned files were created/modified.
