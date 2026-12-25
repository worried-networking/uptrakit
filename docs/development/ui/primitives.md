<!-- markdownlint-disable MD013 -->

# Shared Primitives

All primitives are exported from `frontend/src/lib/components/ui/index.ts`.

Import pattern:

```typescript
import { Button, Callout, StatusBadge } from "#lib/components/ui/index.ts";
```

Non-UI-barrel components (`Button`, `Input`, `Textarea`, `Checkbox`, `Modal`, `ContextMenu`) are in `src/lib/components/` and re-exported through the
barrel where noted.

**Status:** `Implemented` (all components below)

---

## Layout Primitives

### PageShell

Full-page container with eyebrow, title, description, and an actions slot.

```typescript
// frontend/src/lib/components/ui/PageShell.svelte
{
  eyebrow?: string;       // small uppercase label above the title
  title: string;          // h1 at 20px bold
  description?: string;   // secondary paragraph below title
  actions?: Snippet;      // right-aligned action area (buttons, etc.)
  children: Snippet;      // page body content
}
```

Usage:

```svelte
<PageShell title="Hosts" description="Registered agents in this tenant.">
  {#snippet actions()}
    <Button variant="primary">Add host</Button>
  {/snippet}
  <!-- body -->
</PageShell>
```

- Renders a `<section data-ui="page-shell">` with a responsive header that stacks on narrow screens.
- `actions` is always `shrink-0` and wraps naturally if multiple controls are present.

---

### SectionCard

Bordered surface card for grouped settings, detail panels, or any contained section body.

```typescript
// frontend/src/lib/components/ui/SectionCard.svelte
{
  title?: string;          // h2 section heading
  description?: string;    // secondary paragraph below heading
  actions?: Snippet;       // right-aligned header actions
  children: Snippet;       // card body
}
```

Usage:

```svelte
<SectionCard title="Authentication" description="Configure login options.">
  {#snippet actions()}
    <Button variant="ghost" size="sm">Edit</Button>
  {/snippet}
  <!-- form rows -->
</SectionCard>
```

- Renders `rounded-[3px] border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-sm`.
- Header section has a bottom border separating it from the body.
- Omit `title`, `description`, and `actions` to render the card without a header.

### SectionCard button placement rules

Two distinct button categories exist in `SectionCard` — they go in different locations:

| Button category                                                | Location                                                        | Example                              |
| -------------------------------------------------------------- | --------------------------------------------------------------- | ------------------------------------ |
| Modal/workflow trigger (opens a new dialog or starts a wizard) | `{#snippet actions()}` slot in the card header                  | "Add Provider", "Create Token"       |
| Form action (saves or discards the card's own form)            | Card body, `<div class="flex gap-2 justify-end">` at the bottom | Save, Discard, Reset Data, Rotate CA |

**Modal/workflow triggers in the header:**

```svelte
<SectionCard title="OIDC Providers">
  {#snippet actions()}
    <Button variant="primary" onclick={openCreate}>Add Provider</Button>
  {/snippet}
  <!-- table or body content -->
</SectionCard>
```

**Form actions in the body** — Save/Discard pair, right-aligned at the bottom. The canonical placement rule (including the confirmation-dialog caveat
and the Save-always-labelled "Save" rule) lives in [`forms.md` Form Action Buttons](forms.md#form-action-buttons). Match that exactly.

Titles in `SectionCard` must follow **Title Case** (e.g. "OAuth Settings", not "OAuth settings").

### SectionCard props

In addition to `title`, `description`, `actions`, and `children`, `SectionCard` accepts:

- `filterBar?: Snippet` — rendered between the title row and the body. When present, the title row drops its `border-b` (the `FilterBar` inside the
  snippet carries the divider, avoiding double-border artefacts). See Filter Primitives below for the canonical filter-shell pattern.

---

## Navigation Primitives

### TabStrip

Accessible tab list with keyboard navigation, ARIA roles, and panel association.

```typescript
// frontend/src/lib/components/ui/TabStrip.svelte
export type TabStripItem = {
  id: string;
  label: string;
  panelId?: string;   // aria-controls value; derived from idBase if omitted
  tabId?: string;     // id on the button; derived from idBase if omitted
  disabled?: boolean;
};

{
  items: TabStripItem[];
  activeId?: string;          // currently selected tab id
  ariaLabel?: string;         // defaults to "Tabs"
  idBase?: string;            // prefix for auto-generated tab/panel ids
  onSelect?: (id: string) => void;
}
```

Usage:

```svelte
<script lang="ts">
  let activeTab = $state('general');
</script>

<TabStrip
  items={[
    { id: 'general', label: 'General' },
    { id: 'security', label: 'Security' },
  ]}
  activeId={activeTab}
  idBase="settings"
  onSelect={(id) => { activeTab = id; }}
/>
```

![TabStrip showing built-in and surface-contributed tabs, one active](../../../frontend/tests/e2e/ui-parity.test.ts-snapshots/ui-parity-settings-tabs-chromium.png)

Keyboard behavior: `ArrowRight`/`ArrowDown` → next enabled tab, `ArrowLeft`/`ArrowUp` → previous, `Home` → first, `End` → last. Focus moves with
selection.

Visual rules:

- Active tab: `bg-[rgba(var(--accent-rgb),0.12)] text-[var(--accent-bright)]`
- Inactive tab hover: `hover:bg-[var(--bg-raised)] hover:text-[var(--text-primary)]`
- Disabled: `opacity-40 pointer-events-none`

For slots that contribute multi-entry content but do **not** render as a `TabStrip`, see the Slot Registry in `surfaces.md` (`host_detail.tabs`, for
example, is an inline card stack despite the name).

---

## Feedback Primitives

### Callout

Semantic message block for inline notices. Maps to ARIA `role="alert"` for warning/danger and `role="status"` for info/success.

```typescript
// frontend/src/lib/components/ui/Callout.svelte
export type CalloutTone = 'info' | 'success' | 'warning' | 'danger';

{
  tone?: CalloutTone;   // default: 'info'
  title?: string;       // bold leading line
  message?: string;     // body text at 90% opacity
  children?: Snippet;   // arbitrary body content (use instead of or alongside message)
}
```

Usage:

```svelte
<Callout tone="danger" message="Failed to load hosts." />

<Callout tone="warning" title="Requires restart">
  Changes take effect after the agent restarts.
</Callout>
```

Tone → token mapping:

| Tone      | Text              | Background           | Border                   |
| --------- | ----------------- | -------------------- | ------------------------ |
| `info`    | `--color-info`    | `--color-info-bg`    | `--color-info-border`    |
| `success` | `--color-success` | `--color-success-bg` | `--color-success-border` |
| `warning` | `--color-warning` | `--color-warning-bg` | `--color-warning-border` |
| `danger`  | `--color-danger`  | `--color-danger-bg`  | `--color-danger-border`  |

Do not use `<aside class="preset-filled-error-500">` or similar Skeleton utilities. Always use `<Callout>`.

---

### Tooltip

Inline info icon that reveals a styled tooltip bubble on hover or focus. Use for supplemental option descriptions that don't need to be permanently
visible.

**Location:** `frontend/src/lib/components/ui/Tooltip.svelte`\
**Import:** `import { Tooltip } from '#lib/components/ui/index.ts';`

```typescript
// frontend/src/lib/components/ui/Tooltip.svelte
{
  content: string;  // tooltip text; supports multiline via \n (rendered with white-space: pre-line)
  id?: string;      // explicit tooltip element id; auto-generated if omitted
}
```

Usage:

```svelte
<Tooltip content="Anyone can create an account." />

<Tooltip content={"Line one.\nLine two."} />
```

Passing `content=""` renders nothing (no icon, no bubble) — treat empty string as absent.

**Visual rules:**

- Trigger: `<button type="button">` with `<Info size={14} />` icon from lucide-svelte.
- Icon color: `--text-muted` at rest, `--text-secondary` on hover/focus.
- Focus ring: `focus-visible:shadow-[0_0_0_3px_rgba(var(--accent-rgb),0.25)]`.
- Bubble: `bg-[var(--bg-raised)]`, `border-[var(--border-default)]`, `rounded-panel` (4px), `max-w-[220px]`, `text-xs text-[var(--text-primary)]`.
- Arrow: 6×6px rotated square at the near-trigger edge of the bubble.
- Animation: `transition-[opacity] duration-fast` (120ms); `invisible + opacity-0` when hidden.
- Z-index: `100` (same tier as `ContextMenu`; `[data-ui="tooltip"]` rule in `app.css`).

**Positioning:** centers above the trigger; flips to below if top would clip the viewport; horizontal clamping keeps 8px clearance from viewport
edges.

**Accessibility:**

- Trigger has `aria-label="More information"` and `aria-describedby={tooltipId}`.
- Bubble has `role="tooltip"` and matching `id`.
- Bubble is **always in the DOM** (CSS-only show/hide) so `aria-describedby` always resolves.
- `Escape` dismisses without moving focus and without `stopPropagation` (modal-close propagates normally).
- Touch: reveal via focus (tap icon → focus → show; tap elsewhere → blur → hide).

**Deferred:** `SurfaceActionButton` `title=` → `Tooltip` migration is out of scope for this feature; tracked separately.

---

### EmptyState

Placeholder for list and table views with no rows, or filtered views with no matches.

```typescript
// frontend/src/lib/components/ui/EmptyState.svelte
{
  title: string;          // bold heading
  description?: string;   // secondary explanation
  actions?: Snippet;      // optional centered action area (e.g. a ghost Button)
}
```

Usage:

```svelte
<EmptyState
  title="No hosts registered"
  description="Enroll your first agent to get started."
>
  {#snippet actions()}
    <Button variant="ghost" href="/enroll">Enroll a host</Button>
  {/snippet}
</EmptyState>
```

Renders with a dashed border and centered content. Max width of the inner block is `28rem`.

---

## Badge Primitives

### StatusBadge

Static label badge. Used for status indicators, tags, and any inline label that does not trigger an action.

```typescript
// frontend/src/lib/components/ui/StatusBadge.svelte
export type StatusBadgeTone = 'neutral' | 'info' | 'success' | 'warning' | 'danger';

{
  tone?: StatusBadgeTone;   // default: 'neutral'
  label: string;
}
```

Usage:

```svelte
<StatusBadge tone="success" label="Approved" />
<StatusBadge tone="warning" label="Requires restart" />
<StatusBadge tone="danger" label="Error" />
<StatusBadge tone="neutral" label="Pending" />
```

Tone → token mapping:

| Tone      | Text               | Background           | Border                   |
| --------- | ------------------ | -------------------- | ------------------------ |
| `neutral` | `--text-secondary` | `--bg-raised`        | `--border-default`       |
| `info`    | `--color-info`     | `--color-info-bg`    | `--color-info-border`    |
| `success` | `--color-success`  | `--color-success-bg` | `--color-success-border` |
| `warning` | `--color-warning`  | `--color-warning-bg` | `--color-warning-border` |
| `danger`  | `--color-danger`   | `--color-danger-bg`  | `--color-danger-border`  |

Dimensions: `min-h-[14px]`, `2px` radius, `7.5px` bold uppercase text with 1px border.

Do not use `<span class="badge preset-tonal-*">`. Always use `<StatusBadge>`.

---

### ActionBadge

Clickable badge with idle/hover label swap inside a fixed-width container. Used for navigable counts (e.g. "3 updates") and batch-update triggers.

```typescript
// frontend/src/lib/components/ui/ActionBadge.svelte
export type ActionBadgeVariant = 'navigation' | 'bulk-update';
export type ActionBadgeTone = 'info' | 'accent' | 'danger';

{
  variant?: ActionBadgeVariant;   // default: 'navigation'
  tone: ActionBadgeTone;
  idleLabel: string;              // text shown at rest
  hoverLabel: string;             // text shown on hover (same width container)
  disabled?: boolean;
  onclick?: (event: MouseEvent) => void;
}
```

Usage:

```svelte
<ActionBadge
  tone="info"
  idleLabel="3 updates"
  hoverLabel="Update all"
  onclick={handleUpdateAll}
/>
```

![ActionBadge idle state showing count](../../../frontend/tests/e2e/ui-parity.test.ts-snapshots/ui-parity-clickable-badge-chromium.png)
![ActionBadge hover state showing action label](../../../frontend/tests/e2e/ui-parity.test.ts-snapshots/ui-parity-clickable-badge-hover-chromium.png)

Rules:

- The hover label overlays the idle label using CSS grid; no layout reflow occurs.
- `navigation` variant: `min-h-[14px]`. `bulk-update` variant: `min-h-[16px]`.
- `violet` and `dim` static-only badges are `StatusBadge` with `neutral` tone; `ActionBadge` does not support them.
- Disabled state: `opacity-40 pointer-events-none`.

---

### PillBadge

Pill-shaped categorical label. Used for agent type, OS, plugin type, and similar taxonomy labels where the value is not a status.

```typescript
// frontend/src/lib/components/ui/PillBadge.svelte
{
  label: string;
}
```

Usage:

```svelte
<PillBadge label="Linux" />
<PillBadge label="NPM" />
```

![PillBadge showing a categorical label](../../../frontend/tests/e2e/ui-parity.test.ts-snapshots/ui-parity-pill-badge-chromium.png)

Renders `rounded-full border border-[var(--border-default)] bg-[var(--bg-raised)]`, no tone variants. Use `StatusBadge` for status-carrying values.

---

## Form Primitives

Moved to [`forms.md`](forms.md). That file is the canonical home for `FormFieldRow`, `FormFieldReadOnly`, `Input`, `Textarea`, `Checkbox`,
`RadioCardGroup`, the `FormLayout` context, the `createFormDraft` factory, the Form Action Buttons rule (Save/Discard placement), the surface Form
Draft Mode behaviour, and the `submit_label` override.

---

## Data Display Primitives

### DataTable

Accessible table with loading, error, and empty states built in. Accepts column definitions for the default header/row rendering, or fully custom
`header`/`row` snippets.

```typescript
// frontend/src/lib/components/ui/DataTable.svelte
export type DataTableColumn = {
  key: string;
  label: string;
  align?: 'left' | 'center' | 'right';
};

{
  columns: DataTableColumn[];
  rows: Record<string, unknown>[];
  caption?: string;                // screen-reader caption
  loading?: boolean;               // shows "Loading..." text
  error?: string | null;           // shows Callout with danger tone
  emptyTitle?: string;             // default: 'No rows available'
  emptyDescription?: string;
  header?: Snippet;                // replaces default <thead> row
  row?: Snippet<[Record<string, unknown>]>;  // replaces default <tr>
  footer?: Snippet;                // rendered below the table (e.g. TableFooterBar)
  rowKey?: (row: Record<string, unknown>, index: number) => string | number;
  errorActions?: Snippet;          // action area inside the error Callout
  rowActions?: Snippet<[Record<string, unknown>]>;
  rowActionsLabel?: string;        // default: 'Actions'
}
```

Usage (simple):

```svelte
<DataTable
  columns={[
    { key: 'name', label: 'Name' },
    { key: 'status', label: 'Status', align: 'right' },
  ]}
  {rows}
  {loading}
  {error}
  emptyTitle="No hosts"
/>
```

Usage (custom row):

```svelte
<DataTable {columns} {rows} {loading} {error}>
  {#snippet row(r)}
    <tr class="border-b border-[var(--border-subtle)] hover:bg-[var(--bg-raised)]">
      <td class="table-cell-pad text-table-body text-[var(--text-primary)]">{r.name}</td>
      <td class="table-cell-pad text-right">
        <StatusBadge tone={r.status === 'ok' ? 'success' : 'danger'} label={r.status} />
      </td>
    </tr>
  {/snippet}
  {#snippet footer()}
    <TableFooterBar {total} {currentPage} {totalPages} {onPageChange} />
  {/snippet}
</DataTable>
```

Visual rules:

- Header: `bg-[var(--bg-raised)]`, `text-[var(--text-secondary)]`, `text-table-header font-semibold uppercase tracking-table-header`.
- Body rows: `text-table-body`, bottom border except last row. Cell padding: `table-cell-pad`. Row highlight (applied via `<tbody>` child selectors,
  not per-`<tr>` classes):
  - Even rows: `[&>tr:nth-child(even)]:bg-[var(--bg-raised)]`
  - Any row on hover: `[&>tr:hover]:bg-[var(--bg-hover)]`
  - Odd rows at rest: transparent (`--bg-surface` inherited). Even rows at rest: `--bg-raised`. Any row on hover: `--bg-hover` — distinct from both
    rest states in dark and light themes.
- Container: `rounded-panel border border-[var(--border-subtle)]`.

---

### TableFooterBar

Pagination footer for `DataTable`.

```typescript
// frontend/src/lib/components/ui/TableFooterBar.svelte
{
  total: number;
  currentPage: number;
  totalPages: number;
  onPageChange: (page: number) => void;
}
```

![Table footer bar with total count and pagination controls](../../../frontend/tests/e2e/ui-parity.test.ts-snapshots/ui-parity-table-footer-chromium.png)

Renders a `border-t border-[var(--border-subtle)]` bar with "N total" on the left and a `Pagination` control on the right. Always used inside the
`footer` snippet of `DataTable`.

---

### ContextMenuItem

Single menu item inside a `ContextMenuShell`. Carries `role="menuitem"` and handles destructive styling automatically.

```typescript
// frontend/src/lib/components/ui/ContextMenuItem.svelte
{
  label: string;
  destructive?: boolean;   // renders text in --color-danger
  disabled?: boolean;
  onclick?: (event: MouseEvent) => void;
}
```

`ContextMenuShell` (re-exported from `ContextMenu.svelte`) is anchored to the trigger element's bounding rect supplied by the caller. It manages
keyboard navigation, viewport overflow placement, and click-outside dismiss.

The shell DOM is portaled to `document.body` via the shared `{@attach portal}` attachment so its `position: fixed` resolves against the
viewport regardless of any ancestor containing block (e.g. `contain: layout` on the app shell `<main>`).

**Constraint:** do not open `ContextMenuShell` from inside a `Modal`/`ModalShell`. Per the pinned z-index scale (`tokens.md`), the menu shell sits at
`z-index: 100` while the modal backdrop sits at `900` and the modal shell at `910`; once both are body-portaled siblings, the menu would render behind
the modal. The component emits a `console.warn` in this case to surface the violation early. Adding "menu inside modal" requires a new tier in the
scale, updates to `app.css`, `css-contract.test.ts`, and this document.

```typescript
// frontend/src/lib/components/ContextMenu.svelte
{
  anchorRect: DOMRect;    // trigger element's bounding rect (call `button.getBoundingClientRect()`)
  onclose?: () => void;
  children: Snippet;
}
```

Placement rules (anchor-based):

- Default: menu's top-left corner sits 2px down-right of the trigger's bottom-right corner — menu sits to the right of and below the trigger, with a
  2px gap on both axes.
- Horizontal flip: when the right side would overflow the viewport, menu's top-right corner sits 2px down-left of the trigger's bottom-left corner —
  menu sits to the left of and below the trigger.
- Vertical clamp: when below would overflow, the menu's bottom edge is shifted to `viewport.bottom - 8px`. Horizontal placement is unchanged; the menu
  does not flip above the trigger. Trigger overlap is acceptable.
- Viewport edge clearance is 8px (`pad`); trigger gap is 2px (`gap`) on both axes.
- The menu closes on `window` resize because the anchor rect is a snapshot from the open moment.

Usage:

```svelte
<script lang="ts">
  let menuAnchor = $state<DOMRect | null>(null);
  let showMenu = $state(false);

  function openMenu(e: MouseEvent) {
    menuAnchor = (e.currentTarget as HTMLElement).getBoundingClientRect();
    showMenu = true;
  }
</script>

{#if showMenu && menuAnchor}
  <ContextMenuShell anchorRect={menuAnchor} onclose={() => { showMenu = false; }}>
    <ContextMenuItem label="View details" onclick={handleView} />
    <ContextMenuItem label="Delete" destructive onclick={handleDelete} />
  </ContextMenuShell>
{/if}
```

![Context menu shell with standard and destructive items](../../../frontend/tests/e2e/ui-parity.test.ts-snapshots/ui-parity-context-menu-shell-chromium.png)

Row height: `min-h-8` (`32px`). Horizontal padding: `px-3`. Font: `12px medium`. Hover fill: `bg-[var(--bg-raised)]`.

Context menu shell dimensions:

- Background: `--bg-surface`
- Border: `--border-default`
- Radius: `4px`
- Destructive items use `--color-danger` text token.

`software_item.host_context_menu` contributes launcher entries using this component — it does not render nested grouped sub-menus.

---

## Filter Primitives

Shared filter-shell pattern for table pages. Filter shells live above tables — inside the table card header — and use URL-reactive state so external
navigation (badge clicks, browser back, deep links) immediately re-runs the filter.

The three artifacts below were introduced by the 2026-05-26 unified-filter-bars work; see
[`docs/superpowers/specs/2026-05-26-unified-filter-bars.md`](../../superpowers/specs/2026-05-26-unified-filter-bars.md) for design rationale.

### FilterBar

**File:** `frontend/src/lib/components/ui/FilterBar.svelte`
**Export:** `#lib/components/ui/index.ts`

Layout shell for table card header rows. Purely presentational — no filter logic. Provides a standard two-zone flex layout: filters on the left,
primary actions on the right.

**Props:**

- `filters?: Snippet` — filter controls (Selects, Checkboxes, ExpandableSearch). Rendered in a flex-wrap row on the left.
- `actions?: Snippet` — primary action buttons (e.g. "Add Software", "Create Tag"). Rendered on the right with `shrink-0`. Omit entirely if no
  actions.

**Renders:** `<header data-ui="filter-bar">` with `border-b border-[var(--border-subtle)]`, `bg-[var(--bg-raised)]`, `card-padding`. On small screens,
stacks vertically.

**Usage:**

```svelte
<FilterBar>
  {#snippet filters()}
    <Select id="..." ... />
    <ExpandableSearch ... />
  {/snippet}
  {#snippet actions()}
    <Button variant="primary">Create</Button>
  {/snippet}
</FilterBar>
```

**With SectionCard:** Pass a `FilterBar` inside the `filterBar` snippet prop on `SectionCard`. The `SectionCard` suppresses its own title row
`border-b` when `filterBar` is provided; the `FilterBar` carries the single divider between title+filter and content.

```svelte
<SectionCard title="Tags">
  {#snippet filterBar()}
    <FilterBar>...</FilterBar>
  {/snippet}
  ...
</SectionCard>
```

**Do NOT use** `bind:value` on any Select or Input inside `FilterBar` when the value is backed by a URL param (circular reactivity). Use one-way
`value={param.value}` + `onchange`.

### ExpandableSearch

**File:** `frontend/src/lib/components/ui/ExpandableSearch.svelte`
**Export:** `#lib/components/ui/index.ts`

Expandable inline search widget for use inside `FilterBar`. Collapsed state is a ghost icon button; expanded state is a controlled
`<Input type="search">` with a clear (X) button. Controlled component — parent owns the committed (URL-synced) value.

**Props:**

- `id: string` — passed to the underlying `<Input>` for accessibility.
- `value: string` — the committed value (from `queryParam.value`). Non-empty → always shown expanded.
- `onchange: (v: string) => void` — called after debounce completes. Should call `queryParam.set(v)`.
- `placeholder?: string` — default `'Search...'`. Used as `aria-label` on the icon button.
- `debounceMs?: number` — default `300`. Delay before `onchange` fires.

**Behaviour:** Escape key and clear button both call `onchange('')` and collapse. Auto-focuses the input on expand via `tick()`. External `value`
prop changes sync local state via `$effect` (handles browser back/external nav).

**Usage with `createUrlParam`:**

```svelte
<script lang="ts">
  import { createUrlParam } from '#lib/url-params.svelte.ts';
  const queryParam = createUrlParam('query');
</script>

<ExpandableSearch
  id="my-name-filter"
  value={queryParam.value}
  onchange={(v) => queryParam.set(v)}
  placeholder="Filter by name"
/>
```

### createUrlParam

**File:** `frontend/src/lib/url-params.svelte.ts`
**Import:** `import { createUrlParam } from '#lib/url-params.svelte.ts';`

Svelte 5 reactive factory binding a single URL search-param to a `{ value, set() }` API. Sibling of `createFormDraft` (see
[`forms.md`](forms.md#createformdraft)) — both wrap a reactive source with a stable read/write API. `createUrlParam` is the canonical way to make
table filters URL-reactive.

**Signature:** `createUrlParam<T>(key: string, options?: UrlParamOptions<T>): UrlParam<T>`

**Returns:** `{ readonly value: T; set(v: T): void }` — `value` is reactive (updates on every URL change); `set()` navigates via
`goto(next, { replace: true, reset: false })` and **always removes `page=` from the URL** (pagination reset on every filter change).

**Options:**

- `parse?: (raw: string | null) => T` — converts the raw URL string to your type. Default: identity (empty string when absent).
- `serialize?: (v: T) => string | null` — converts value back to string. Return `null` to omit the param. Default: omits when empty string or null.

**CONSTRAINT:** Must be called at component initialisation scope only — top-level `<script>` block in `.svelte` files, or top-level of `.svelte.ts`
modules. Calling inside a callback, event handler, or `$effect` throws a rune-outside-reactive-context error.

**Pagination note:** `currentPage` on all in-scope pages is `$derived(parseUrlPage(page.url))`. A single data-loading `$effect` tracks both filter
params and `currentPage`. When `set()` removes `page=`, `currentPage` auto-derives to 1 — no separate `currentPage = 1` assignment needed in
`onchange` handlers. See [Effect pattern](#effect-pattern) below for the loader-invocation shape this implies.

---

### Effect pattern

Any `$effect` that triggers a data load must isolate its dependency tracking from the loader's own reads/writes, and — when it loads into
shared or entity-keyed state — guard against committing a stale response. Three shapes recur across the codebase:

**1. Filter-effect (`untrack`-wrapped loader):** wrap the async loader call in `untrack(() => loadX(pg))`. The loader synchronously reads
`$state` values it later writes (e.g. `items.map(...)` then `items = result.items`); without `untrack`, those reads tag the effect and the
writes re-arm it indefinitely. Capture derived values like `currentPage` to a local `const pg = currentPage;` before `untrack` so only the
explicit filter/page reads at the top of the effect drive re-runs. See `frontend/src/routes/software/+page.svelte`:

```typescript
$effect(() => {
  void featured.value;
  void updatable.value;
  void pluginType.value;
  void queryParam.value;
  const pg = currentPage;
  if (canView) untrack(() => loadAll(pg));
});
```

**2. Param-keyed reload with a per-load generation guard:** when the effect must re-fire on a route param change (e.g. navigating between
`/hosts/[id]` pages), read the param outside `untrack` and discard the wrapped loader call the same way — `void id;` then
`untrack(() => loadData())`. Loaders never run inside the tracking context. Additionally, single-entity loaders capture the id/key they
loaded for at call time and discard the response if that key has since changed, so an out-of-order (slow first, fast second) resolution
can't clobber the current page's state. See `frontend/src/routes/hosts/[id]/+page.svelte`:

```typescript
$effect(() => {
  void id;
  if (!getUser()) {
    return;
  }
  untrack(() => {
    void loadData();
    // ...
  });
});

async function loadData(background = false) {
  const requestedId = id;
  // ...
  if (requestedId !== id) {
    // A newer navigation started before this response resolved; discard —
    // committing would clobber the current id's state with stale data
    // (out-of-order resolution guard).
    return;
  }
  // ... commit response ...
}
```

This generation guard protects only the single-entity commit inside `loadData` — it is not needed for loaders that write into a per-id map
(e.g. `readsBySurface` below), since each response commits under its own key and cannot clobber another id's entry.

**3. Retain-on-error for shared store-backed loaders:** loaders backed by a module-level store shared across components (rather than
component-local `$state`) must not let a failed fetch re-arm automatically. On failure, mark the key in a failed-set instead of deleting the
cached/requested state; the effect's own re-run guard (checking the failed-set) then prevents an immediate retry loop. Retrying is an
explicit call — never a side effect of clearing tracked state on failure. See `frontend/src/lib/surfaces/registry.svelte.ts`'s
`refreshSurfaceReadModel`, which mutates only the failed-set and never deletes the underlying read/requested maps:

```typescript
/** Clears a failed-read mark and re-fetches. The load path retains failures
 *  in `failedReads` instead of re-arming (loop prevention); this is the
 *  explicit retry affordance for surface UIs and for the per-navigation
 *  eviction below. Mutates ONLY `failedReads` — never deletes
 *  `readsBySurface`/`readRequestedBySurface`. */
export async function refreshSurfaceReadModel(
  surfaceId: string,
): Promise<void> {
  failedReads.delete(surfaceId);
  await loadSurfaceReadModel(surfaceId);
}
```

Callers that want a retry (e.g. a keyed effect re-running on navigation) call `refreshSurfaceReadModel` explicitly before loading; nothing
in the load path itself clears a failure.

---

## Action Primitives

### Button

Renders either an `<a role="button">` (when `href` is set) or a `<button>` element. Both share identical visual treatment and state management.

```typescript
// frontend/src/lib/components/Button.svelte
export type ButtonVariant = 'primary' | 'ghost' | 'danger' | 'secondary';
export type ButtonSize = 'sm' | 'md';

// Link form (href required):
{
  variant: ButtonVariant;
  href: string;
  target?: string;
  rel?: string;
  size?: ButtonSize;         // default: 'md'
  disabled?: boolean;
  loading?: boolean;
  leadingIcon?: Snippet;
  trailingIcon?: Snippet;
  ariaLabel?: string;
  class?: string;
  children?: Snippet;
}

// Button form (no href):
{
  variant: ButtonVariant;
  size?: ButtonSize;
  type?: 'button' | 'submit' | 'reset';   // default: 'button'
  disabled?: boolean;
  loading?: boolean;
  leadingIcon?: Snippet;
  trailingIcon?: Snippet;
  ariaLabel?: string;
  onclick?: MouseEventHandler<HTMLButtonElement>;
  class?: string;
  children?: Snippet;
}
```

Usage:

```svelte
<Button variant="primary" onclick={handleSave}>Save changes</Button>
<Button variant="ghost" size="sm" href="/settings">Back</Button>
<Button variant="danger" onclick={handleDelete}>Delete</Button>
<Button variant="primary" loading={saving}>Saving…</Button>
```

Variants:

| Variant     | Background                                     | Border                  | Text              |
| ----------- | ---------------------------------------------- | ----------------------- | ----------------- |
| `primary`   | accent gradient (`--accent-deep` → `--accent`) | none                    | `--text-inverted` |
| `ghost`     | transparent                                    | `--border-default`      | `--text-primary`  |
| `danger`    | `--color-danger-bg`                            | `--color-danger-border` | `--color-danger`  |
| `secondary` | `--bg-raised`                                  | `--border-default`      | `--text-primary`  |

Sizes:

| Size | Height | Padding | Font    |
| ---- | ------ | ------- | ------- |
| `md` | `23px` | `px-3`  | `9px`   |
| `sm` | `19px` | `px-2`  | `8.5px` |

Loading state: replaces leading icon with a `9px` spinning border ring; sets `aria-busy`. Disabled state: `opacity-40 pointer-events-none` (also
`aria-disabled` on link form).

Do not use `<a class="btn btn-sm preset-tonal">` Skeleton patterns. Always use `<Button>`.

---

## Dialog Primitives

### ConfirmDialog

Opinionated confirmation modal for destructive or irreversible actions. Always prefer this over building a custom confirmation flow inline.

```typescript
// frontend/src/lib/components/ConfirmDialog.svelte
{
  title: string;
  messagePrefix: string;        // "Are you sure you want to delete"
  entityName: string;           // the thing being acted on, rendered in bold
  confirmLabel: string;         // button label, e.g. "Delete"
  confirmVariant?: 'primary' | 'danger';  // default: 'danger'
  warnings?: string[];          // optional list of consequence bullets
  onconfirm: () => void;
  oncancel: () => void;
}
```

Usage:

```svelte
<ConfirmDialog
  title="Delete host"
  messagePrefix="Are you sure you want to delete"
  entityName={host.name}
  confirmLabel="Delete"
  warnings={['All associated data will be removed.']}
  onconfirm={handleDelete}
  oncancel={() => { showConfirm = false; }}
/>
```

Not in the UI barrel — import directly:

```typescript
import ConfirmDialog from "#lib/components/ConfirmDialog.svelte";
```

---

### ConsentPrompt

Shared auth-consent card used by the OAuth consent page and the device auth approval flow. Owns client identity display, trust signals, Approve/Deny
buttons, and a `children` slot for page-specific content (scope list, warnings).

```typescript
// frontend/src/lib/components/ConsentPrompt.svelte
import type { Snippet } from 'svelte';

export type ConsentPromptTrust =
  | 'verified'       // controller-internal client (device flow); no callout
  | 'unverified'     // trusted_at IS NULL; danger callout
  | 'dcr'            // dynamically registered; warning callout
  | 'open-metadata'  // cimd_cache; no callout
  | 'manual';        // admin-registered; no callout

{
  clientName: string;
  clientUri?: string | null;     // renders as external link when present
  trust: ConsentPromptTrust;
  approveDisabled?: boolean;     // disables Approve without showing loading
  approving: boolean;            // shows spinner on Approve, disables both buttons
  onApprove: () => void;
  onDeny: () => void;
  children?: Snippet;            // rendered between trust signals and action buttons
}
```

Trust signal behaviour:

| `trust` value | Rendered signal                                    |
| ------------- | -------------------------------------------------- |
| `unverified`  | `<Callout tone="danger">` — "not been verified"    |
| `dcr`         | `<Callout tone="warning">` — "recently registered" |
| all others    | no callout                                         |

Usage (OAuth consent page):

```svelte
<ConsentPrompt
  clientName={details.client_name}
  clientUri={details.client_uri}
  trust={clientTrust(details)}
  approveDisabled={submitting}
  approving={submitting}
  onApprove={handleAllow}
  onDeny={handleDeny}
>
  <!-- page-specific content: scope list, redirect warning, metadata notice -->
</ConsentPrompt>
```

Usage (device auth page):

```svelte
<ConsentPrompt
  clientName={lookup?.client_name ?? 'CLI'}
  trust="verified"
  approving={processing}
  onApprove={onApprove}
  onDeny={onDeny}
/>
```

Rules:

- Approve button: `variant="primary" loading={approving}`. Disabled when `approving` or `approveDisabled`.
- Deny button: `variant="secondary"`. Disabled when `approving` (no loading spinner).
- Button order: Deny left, Approve right (`flex justify-end gap-2`).
- Always renders `data-ui="consent-prompt"` on the root element for test selectors.
- Do not render `ConsentPrompt` inside a `SectionCard` — it is a standalone card-level unit.

---

### ModalShell

Re-exported as `ModalShell` from the barrel. Renders a centered dialog over a backdrop with an optional title and footer slot.

```typescript
// frontend/src/lib/components/Modal.svelte
{
  onclose: () => void;
  title?: string;
  maxWidth?: string;    // Tailwind class, default: 'max-w-2xl'
  children: Snippet;
  footer?: Snippet;
}
```

Usage:

```svelte
<ModalShell {onclose} title="Confirm deletion">
  <p class="text-sm text-[var(--text-secondary)]">This cannot be undone.</p>
  {#snippet footer()}
    <Button variant="ghost" onclick={onclose}>Cancel</Button>
    <Button variant="danger" onclick={handleConfirm}>Delete</Button>
  {/snippet}
</ModalShell>
```

Rules:

- Backdrop: `rgba(0,0,0,.55)`, z-index `900`.
- Modal window: z-index `910`, `4px` radius, `--bg-surface` background, `--border-subtle` border.
- `max-h-[calc(100vh-4rem)]` with `overflow-y-auto` on the body region.
- Close on `Escape` or backdrop click via `ModalBackdrop`.
- Footer is always right-aligned with `gap-2`.
- `aria-modal="true"`, `role="dialog"`, `aria-labelledby` wired when `title` is provided.
- `ModalBackdrop` is portaled to `document.body` via the shared `{@attach portal}` attachment so the backdrop covers the full viewport
  regardless of any ancestor containing block (e.g. `contain: layout` on the app shell `<main>`). Stacked modals (e.g. a `ConfirmDialog`
  opened from inside a `ModalShell`) become body-children siblings; DOM order resolves stacking when the backdrop z-index ties.

---

## ProviderSelector

Dropdown for selecting a surface provider in targeted slots. Host-owned chrome — surfaces must not render this themselves; the slot host renders it
above the surface content.

```typescript
// frontend/src/lib/components/ui/ProviderSelector.svelte
export type ProviderOption = {
  id: string;
  label: string;
  description?: string;
  disabled?: boolean;
};

{
  label?: string;              // dropdown label, default: 'Provider'
  providers: ProviderOption[];
  selectedId?: string;         // controlled; omit for uncontrolled
  onSelect?: (id: string) => void;
  emptyMessage?: string;       // default: 'No options available.'
}
```

Used by `SurfaceReadPanel` for targeted `surface.page` and other targeted slots. Do not use in surface-rendered content — only in the host container
layer.

---

## Stat Card

Navigable summary card. Shows a metric with a label and sub-label, linking to a detail page. Used in the dashboard summary grid.

```typescript
// frontend/src/lib/components/ui/StatCard.svelte
export type StatCardTone = "muted" | "success" | "info" | "warning" | "danger";

let {
  href,
  label,
  value,
  valueTone = "muted",
  subLabel,
}: {
  href: string;
  label: string;
  value: string | number;
  valueTone?: StatCardTone;
  subLabel: string;
} = $props();
```

Tone → value color mapping:

| Tone      | CSS token         |
| --------- | ----------------- |
| `muted`   | `--text-muted`    |
| `success` | `--color-success` |
| `info`    | `--color-info`    |
| `warning` | `--color-warning` |
| `danger`  | `--color-danger`  |

Usage:

```svelte
<StatCard
  href="/hosts"
  label="Hosts"
  value={totalHosts}
  valueTone="success"
  subLabel="registered hosts"
/>
```

Rules:

- Always an `<a>` with required `href` — non-link stat display is out of scope.
- `3px` radius, `--bg-surface` background, `--border-subtle` border.
- Hover promotes border to `--accent` (no background change).
- Label: `7.5px` bold uppercase, `--text-secondary`.
- Value: `14px` bold; color follows `valueTone` (default `muted` → `--text-muted`).
- Sub-label: `10px`, `--text-secondary`.
- Standard transition and focus ring applied per `tokens.md`.
- Wrap in a grid (`grid-cols-1 sm:grid-cols-2 lg:grid-cols-4`) inside a `SectionCard`.

---

## Icons

The Dashboard uses [lucide-svelte](https://lucide.dev) (v1.0.1) for all icons.

### Importing icons

Always use named static imports. Tree-shaking keeps unused icons out of the bundle.

```typescript
import { Package, Server, Settings } from "lucide-svelte";
```

Do **not** use `<Icon name="string">` to render icons — the `name` prop on the `Icon` wrapper only sets a CSS class and does not render SVG paths.
Always use the named component directly.

### Standard usage

```svelte
<!-- Standalone decorative icon -->
<Package size={16} aria-hidden="true" />

<!-- Leading icon in a Button -->
<Button variant="primary">
  {#snippet leadingIcon()}
    <Package size={14} aria-hidden="true" />
  {/snippet}
  Install
</Button>

<!-- Icon in EmptyState -->
<EmptyState title="No software items" icon={Package} />
```

### Sizing conventions

| Context                         | Size |
| ------------------------------- | ---- |
| Inline with body text / button  | `14` |
| Nav sidebar item                | `16` |
| Standalone decorative / callout | `16` |
| Mobile bottom nav               | `20` |
| EmptyState hero                 | `32` |
| Theme toggle / header controls  | `20` |

### Icon component type

When accepting a lucide icon as a prop, use `ComponentType<SvelteComponent>` from `'svelte'` (the Svelte 4–compatible class-constructor type, matching
lucide-svelte 1.0.1's exports):

```typescript
import type { ComponentType, SvelteComponent } from "svelte";

let { icon: IconComponent }: { icon?: ComponentType<SvelteComponent> } =
  $props();
```

Render with a **capitalized** variable name — Svelte treats lowercase tags as HTML elements:

```svelte
{#if IconComponent}
  <IconComponent size={16} aria-hidden="true" />
{/if}
```

When `lucide-svelte` ships runes-native exports, migrate to `Component<IconProps>` from `'svelte'`.

### Surface nav icon allowlist

Plugins that declare a `nav_icon` on their `SurfaceDescriptor` must use a key from `SURFACE_NAV_ICONS` in `frontend/src/lib/nav-icons.ts`. Unknown
names fall back to `Box`. Use `resolveNavIcon(name)` to resolve a string to a component at render time.

Permitted keys: `Box`, `Cpu`, `Database`, `FileText`, `Globe`, `HardDrive`, `History`, `Layers`, `Package`, `Puzzle`, `ScrollText`, `Server`,
`ServerCog`, `Settings`, `Shield`, `Tag`, `Tags`, `Wrench`.

---
