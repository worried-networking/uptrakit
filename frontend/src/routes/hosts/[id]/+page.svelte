<script lang="ts">
	import { onMount, onDestroy, untrack } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { getUser } from '#lib/auth.svelte.ts';
	import {
		getHost,
		listUpdateHistory,
		updateHost,
		deactivateHost,
		discoverHost,
		listHostDiscoveryAllowlist,
		addHostDiscoveryAllowlistEntry,
		removeHostDiscoveryAllowlistEntry,
		listPluginTypes,
		listHostTags,
		setHostTags,
		listSoftwareItems
	} from '#lib/api/index.ts';
	import { formatDate, formatVersion, resolveDisplayVersion } from '#lib/utils.ts';
	import { showError, showSuccess } from '#lib/notifications.svelte.ts';
	import { subscribeToEvent } from '#lib/stores/events.svelte.ts';
	import { AdminEventType } from '#lib/sse.ts';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import Pagination from '#lib/components/Pagination.svelte';
	import {
		Actions,
		PluginCapability,
		hasAction,
		hasAnyAction,
		hasActionValue,
		isAuthorityUnavailable
	} from '#lib/api/index.ts';
	import SurfaceReadPanel from '#lib/components/surfaces/SurfaceReadPanel.svelte';
	import {
		getSurfaceReadModel,
		getSurfacesBySlot,
		loadSurfaceReadModels,
		refreshSurfaceReadModel
	} from '#lib/surfaces/registry.svelte.ts';
	import type {
		HostAgentSummary,
		HostResponse,
		UpdateHistoryResponse,
		ServiceStatus,
		UpdateHistoryStatus,
		HostDiscoveryAllowlistEntry,
		HostTagResponse,
		SoftwareItemResponse
	} from '#lib/api/index.ts';
	import type { PluginTypeInfo } from '#lib/api/index.ts';
	import Button from '#lib/components/Button.svelte';
	import TagBadge from '#lib/components/TagBadge.svelte';
	import { CheckboxList } from '#lib/components/forms/index.ts';
	import type { CheckboxListItem } from '#lib/components/forms/index.ts';
	import {
		Callout,
		DataTable,
		ModalShell,
		PageShell,
		SectionCard,
		StatusBadge,
		type DataTableColumn,
		type StatusBadgeTone
	} from '#lib/components/ui/index.ts';
	import { FormFieldRow, Input, Select } from '#lib/components/forms/index.ts';

	const id = $derived(page.params.id as string);

	let host: HostResponse | null = $state(null);
	let recentHistory: UpdateHistoryResponse[] = $state([]);
	let loading: boolean = $state(true);
	let error: string | null = $state(null);

	let editHost: { friendlyName: string } | null = $state(null);
	let submitting: boolean = $state(false);
	let confirmDeactivate: boolean = $state(false);
	let discovering: boolean = $state(false);
	let isRetrying: boolean = $state(false);

	// Plugin types (loaded lazily when canViewSoftware)
	let pluginTypes: PluginTypeInfo[] = $state([]);
	const discoveryPluginTypes = $derived(
		pluginTypes.filter((t) => t.capabilities.includes(PluginCapability.DISCOVER_LOCAL_SOFTWARE))
	);

	// Discovery allowlist state
	let hostAllowlist: HostDiscoveryAllowlistEntry[] = $state([]);
	let hostAllowlistLoading: boolean = $state(false);
	let showAllowlistModal: boolean = $state(false);
	let allowlistForm = $state({ plugin_type: '' });
	let allowlistDeleteConfirm: { id: string; plugin_type: string } | null = $state(null);

	// Tags state
	let allTags: HostTagResponse[] = $state([]);
	let showSetTagsModal: boolean = $state(false);
	const selectedTagIds = new SvelteSet<string>();
	const tagItems = $derived<CheckboxListItem[]>(
		allTags.map((t) => ({ value: t.id, label: t.name, sublabel: t.description ?? undefined, color: t.color }))
	);

	// Assigned software state
	let assignedSoftware: SoftwareItemResponse[] = $state([]);
	let assignedSoftwareTotal = $state(0);
	let assignedSoftwarePage = $state(1);
	let assignedSoftwareLoading = $state(false);
	let assignedSoftwareError: string | null = $state(null);
	const assignedSoftwareTotalPages = $derived(Math.ceil(assignedSoftwareTotal / 20));

	const canManage = $derived(hasAnyAction(getUser(), Actions.HOSTS_UPDATE, Actions.HOSTS_DELETE));
	const canManageSoftware = $derived(
		hasAnyAction(
			getUser(),
			Actions.SOFTWARE_CREATE,
			Actions.SOFTWARE_UPDATE,
			Actions.SOFTWARE_DELETE,
			Actions.CHECKS_TRIGGER,
			Actions.UPDATES_TRIGGER
		)
	);
	const canViewSoftware = $derived(hasAction(getUser(), Actions.SOFTWARE_READ));
	const hostDetailSlotSurfaces = $derived(getSurfacesBySlot('host_detail.tabs'));
	const hostDetailSlotRenderableSurfaces = $derived(
		hostDetailSlotSurfaces.filter((surface) => hasActionValue(getUser(), surface.required_action))
	);
	const hostDetailSlotReads = $derived.by(() => {
		const result: Record<string, NonNullable<ReturnType<typeof getSurfaceReadModel>>> = {};
		for (const surface of hostDetailSlotRenderableSurfaces) {
			const read = getSurfaceReadModel(surface.surface_id);
			if (read) {
				result[surface.surface_id] = read;
			}
		}
		return result;
	});
	const hostDetailBaseParams = $derived.by<Record<string, string | undefined>>(() =>
		host ? { host_id: host.id } : {}
	);
	let hostDetailReloadToken = $state(0);

	let refreshInterval: ReturnType<typeof setInterval> | null = null;
	let unsubscribers: (() => void)[] = [];

	onMount(() => {
		if (!getUser()) {
			return;
		}
		loadAllTags();
		unsubscribers.push(
			subscribeToEvent(AdminEventType.HostUpdated, (data) => {
				if (data.id === id) loadData(true);
			}),
			subscribeToEvent(AdminEventType.DiscoveryCompleted, (data) => {
				if (data.host_id === id) loadData(true);
			}),
			subscribeToEvent(AdminEventType.UpdateCompleted, (data) => {
				if (data.host_id === id) loadData(true);
			})
		);
		refreshInterval = setInterval(() => {
			if (document.visibilityState === 'visible') loadData(true);
		}, 300_000);
	});

	onDestroy(() => {
		for (const unsub of unsubscribers) unsub();
		if (refreshInterval) clearInterval(refreshInterval);
	});

	$effect(() => {
		void id;
		if (!getUser()) {
			return;
		}
		untrack(() => {
			void loadData();
			if (canViewSoftware) {
				void loadPluginTypes();
				void loadHostAllowlist();
				void loadAssignedSoftware();
			}
		});
	});

	$effect(() => {
		const ids = hostDetailSlotRenderableSurfaces.map((surface) => surface.surface_id);
		if (ids.length === 0) {
			return;
		}
		untrack(() => {
			for (const id of ids) {
				void refreshSurfaceReadModel(id);
			}
			void loadSurfaceReadModels(ids);
		});
	});

	async function loadData(background = false) {
		const requestedId = id;
		if (!background) {
			loading = true;
			error = null;
		}
		try {
			const [hostData, { data: histResult }] = await Promise.all([
				getHost({ path: { id: requestedId } }),
				listUpdateHistory({ query: { host_id: requestedId, per_page: 5 } })
			]);
			if (requestedId !== id) {
				// A newer navigation started before this response resolved; discard —
				// committing would clobber the current id's state with stale data
				// (out-of-order resolution guard).
				return;
			}
			host = hostData.data as unknown as HostResponse;
			recentHistory = histResult.items;
			hostDetailReloadToken += 1;
		} catch (e) {
			if (!background && requestedId === id) {
				error = e instanceof Error ? e.message : 'Failed to load host';
			}
		} finally {
			if (!background && requestedId === id) loading = false;
		}
	}

	async function retryLoad() {
		isRetrying = true;
		try {
			await loadData();
		} finally {
			isRetrying = false;
		}
	}

	async function loadPluginTypes() {
		try {
			const { data } = await listPluginTypes();
			pluginTypes = data;
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to load plugin types');
		}
	}

	async function loadHostAllowlist() {
		const requestedId = id;
		hostAllowlistLoading = true;
		try {
			const { data: allowlistData } = await listHostDiscoveryAllowlist({ path: { id: requestedId } });
			if (requestedId !== id) {
				// A newer navigation started before this response resolved; discard —
				// committing would clobber the current id's state with stale data
				// (out-of-order resolution guard).
				return;
			}
			hostAllowlist = allowlistData;
		} catch (e) {
			if (requestedId === id) {
				showError(e instanceof Error ? e.message : 'Failed to load host discovery allowlist');
			}
		} finally {
			if (requestedId === id) hostAllowlistLoading = false;
		}
	}

	async function loadAssignedSoftware(page = 1) {
		const requestedId = id;
		assignedSoftwareLoading = true;
		assignedSoftwareError = null;
		try {
			const { data: result } = await listSoftwareItems({ query: { page, per_page: 20, host_id: requestedId } });
			if (requestedId !== id) {
				// A newer navigation started before this response resolved; discard —
				// committing would clobber the current id's state with stale data
				// (out-of-order resolution guard).
				return;
			}
			assignedSoftware = result.items;
			assignedSoftwareTotal = result.total;
			assignedSoftwarePage = page;
		} catch (e) {
			if (requestedId === id) {
				assignedSoftwareError = e instanceof Error ? e.message : 'Failed to load assigned software';
			}
		} finally {
			if (requestedId === id) assignedSoftwareLoading = false;
		}
	}

	async function loadAllTags() {
		try {
			const { data: result } = await listHostTags({ query: { page: 1, per_page: 100 } });
			allTags = result.items as unknown as HostTagResponse[];
		} catch {
			// Tags are non-critical — silently ignore
		}
	}

	function openSetTagsModal() {
		if (!host) return;
		selectedTagIds.clear();
		for (const t of host.tags ?? []) selectedTagIds.add(t.id);
		showSetTagsModal = true;
	}

	async function executeSetTags() {
		if (!host || submitting) return;
		submitting = true;
		try {
			const { data: updatedTags } = await setHostTags({
				path: { id: host.id },
				body: { tag_ids: [...selectedTagIds] }
			});
			host = { ...host, tags: updatedTags };
			showSetTagsModal = false;
			showSuccess('Tags updated');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to set tags');
		} finally {
			submitting = false;
		}
	}

	function openAddAllowlistEntry() {
		allowlistForm = { plugin_type: discoveryPluginTypes[0]?.plugin_type ?? '' };
		showAllowlistModal = true;
	}

	function closeAllowlistModal() {
		showAllowlistModal = false;
	}

	async function saveAllowlistEntry() {
		const pluginType = allowlistForm.plugin_type.trim();
		if (!pluginType) {
			showError('Select a plugin type before adding an allowlist entry.');
			return;
		}
		try {
			const { data: created } = await addHostDiscoveryAllowlistEntry({
				path: { id },
				body: { plugin_type: pluginType }
			});
			if (!hostAllowlist.some((e) => e.id === created.id)) {
				hostAllowlist = [...hostAllowlist, created];
			}
			showSuccess('Allowlist entry added.');
			closeAllowlistModal();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to add allowlist entry');
		}
	}

	async function executeDeleteAllowlistEntry() {
		if (!allowlistDeleteConfirm) return;
		const { id: entryId } = allowlistDeleteConfirm;
		allowlistDeleteConfirm = null;
		try {
			await removeHostDiscoveryAllowlistEntry({ path: { id, entry_id: entryId } });
			hostAllowlist = hostAllowlist.filter((e) => e.id !== entryId);
			showSuccess('Allowlist entry removed.');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to remove allowlist entry');
		}
	}

	function openEditDialog() {
		if (!host) return;
		editHost = { friendlyName: host.friendly_name };
	}

	function cancelEdit() {
		editHost = null;
	}

	async function executeEdit() {
		if (!editHost || !host || submitting) return;
		submitting = true;
		try {
			const { data: updated } = await updateHost({
				path: { id: host.id },
				body: { friendly_name: editHost.friendlyName }
			});
			host = updated as unknown as HostResponse;
			editHost = null;
			showSuccess('Host name updated');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to update host');
		} finally {
			submitting = false;
		}
	}

	async function executeDeactivate() {
		if (!host || submitting) return;
		confirmDeactivate = false;
		submitting = true;
		try {
			await deactivateHost({ path: { id: host.id } });
			showSuccess(`Host "${host.friendly_name}" deactivated`);
			goto('/hosts');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to deactivate host');
			submitting = false;
		}
	}

	async function triggerDiscovery() {
		if (!host || discovering) return;
		discovering = true;
		try {
			const { data: result } = await discoverHost({ path: { id: host.id } });
			if (result.plugins_queued > 0) {
				showSuccess(`Discovery triggered — ${result.plugins_queued} plugin(s) queued`);
			} else {
				showSuccess('Discovery triggered — no plugins queued');
			}
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to trigger discovery');
		} finally {
			discovering = false;
		}
	}

	function agentStatusTone(status: ServiceStatus): StatusBadgeTone {
		switch (status) {
			case 'approved':
				return 'success';
			case 'pending':
				return 'neutral';
			case 'rejected':
				return 'danger';
			case 'deactivated':
				return 'neutral';
		}
	}

	function historyStatusTone(status: UpdateHistoryStatus): StatusBadgeTone {
		switch (status) {
			case 'completed':
				return 'success';
			case 'failed':
				return 'danger';
			case 'in_progress':
				return 'warning';
			case 'interrupted':
				return 'warning';
			case 'awaiting_restart':
			case 'queued':
			case 'pending':
				return 'neutral';
		}
	}

	function historyStatusLabel(status: UpdateHistoryStatus): string {
		switch (status) {
			case 'completed':
				return 'Done';
			case 'failed':
				return 'Failed';
			case 'in_progress':
				return 'Running';
			case 'interrupted':
				return 'Interrupted';
			case 'awaiting_restart':
				return 'Awaiting Restart';
			case 'queued':
				return 'Queued';
			case 'pending':
				return 'Pending';
		}
	}
</script>

{#if getUser()}
	<PageShell
		title={host?.friendly_name ?? 'Host'}
		description={host ? `Last seen: ${formatDate(host.last_seen_at)}` : 'Inspect host details and update activity.'}
	>
		<div class="mb-2">
			<a href="/hosts" class="text-sm text-[var(--text-muted)] hover:underline">← Back to Hosts</a>
		</div>

		{#if loading}
			<SectionCard title="Host Details">
				<p>Loading...</p>
			</SectionCard>
		{:else if error}
			<Callout tone="danger" title="Unable to load host" message={error}>
				<Button variant="primary" class="mt-2" loading={isRetrying} onclick={retryLoad}>Retry</Button>
			</Callout>
		{:else if host}
			<!-- Header -->
			<div class="mb-6 flex flex-wrap items-start justify-between gap-4">
				<div>
					{#if host.friendly_name !== host.hostname}
						<p class="mt-1 text-sm text-[var(--text-muted)]">{host.hostname}</p>
					{/if}
				</div>
				<div class="flex flex-wrap items-center gap-2">
					{#if canManage}
						<Button variant="secondary" onclick={openEditDialog}>Edit Name</Button>
						<Button variant="danger" onclick={() => (confirmDeactivate = true)}>Deactivate</Button>
					{/if}
					{#if canManageSoftware}
						<Button variant="secondary" loading={discovering} onclick={triggerDiscovery}>Trigger Discovery</Button>
					{/if}
				</div>
			</div>

			<!-- Info grid -->
			<SectionCard title="Host Metadata">
				<div class="grid grid-cols-2 gap-x-8 gap-y-3 sm:grid-cols-4 text-sm">
					<div>
						<p class="text-[var(--text-muted)]">OS</p>
						<p class="font-medium">{host.os_version ?? host.os_type ?? '—'}</p>
					</div>
					<div>
						<p class="text-[var(--text-muted)]">Architecture</p>
						<p class="font-medium">{host.architecture ?? '—'}</p>
					</div>
					<div>
						<p class="text-[var(--text-muted)]">IP Address</p>
						<p class="font-medium">{host.ip_address ?? '—'}</p>
					</div>
					<div>
						<p class="text-[var(--text-muted)]">Machine ID</p>
						<p class="font-medium break-all">{host.machine_id}</p>
					</div>
					<div>
						<p class="text-[var(--text-muted)]">Registered</p>
						<p class="font-medium">{formatDate(host.created_at)}</p>
					</div>
					<div>
						<p class="text-[var(--text-muted)]">Updated</p>
						<p class="font-medium">{formatDate(host.updated_at)}</p>
					</div>
				</div>
			</SectionCard>

			{#if hostDetailSlotSurfaces.length > 0}
				<section class="mb-6" data-parity-region="host_detail.tabs">
					<div class="space-y-4">
						{#each hostDetailSlotSurfaces as surface (surface.surface_id)}
							<SectionCard title={surface.label}>
								{#if hasActionValue(getUser(), surface.required_action)}
									<SurfaceReadPanel
										{surface}
										read={hostDetailSlotReads[surface.surface_id]}
										baseParams={hostDetailBaseParams}
										reloadToken={hostDetailReloadToken}
									/>
								{:else if isAuthorityUnavailable(getUser())}
									<Callout
										tone="warning"
										title="Authorization unavailable"
										message="Your permissions could not be resolved right now, so this surface is hidden. Reload the page to retry."
									/>
								{:else}
									<Callout
										tone="danger"
										title="Access denied"
										message="You do not have permission to access this surface."
									/>
								{/if}
							</SectionCard>
						{/each}
					</div>
				</section>
			{/if}

			<!-- Tags -->
			<section class="mb-6">
				<SectionCard title="Tags">
					<div class="mb-3 flex flex-wrap items-center justify-end gap-2">
						{#if canManage}
							<Button variant="secondary" size="sm" onclick={openSetTagsModal}>Set Tags</Button>
						{/if}
					</div>
					{#if (host.tags ?? []).length === 0}
						<p class="text-sm text-[var(--text-muted)]">No tags assigned to this host.</p>
					{:else}
						<div class="flex flex-wrap gap-2">
							{#each host.tags ?? [] as tag (tag.id)}
								<TagBadge name={tag.name} color={tag.color} />
							{/each}
						</div>
					{/if}
				</SectionCard>
			</section>

			<!-- Connected Agents -->
			<section class="mb-6">
				<SectionCard title="Connected Agents">
					{const agentColumns: DataTableColumn[] = $derived([
						{ key: 'friendly_name', label: 'Name' },
						{ key: 'status', label: 'Status' }
					])}
					<DataTable
						columns={agentColumns}
						rows={host.agents as unknown as Record<string, unknown>[]}
						emptyTitle="No agents connected to this host."
						rowKey={(r) => r['id'] as string}
					>
						{#snippet row(r, _index)}
							{const agent = $derived(r as unknown as HostAgentSummary)}
							<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
								<td class="table-cell-pad text-table-body">{agent.friendly_name}</td>
								<td class="table-cell-pad text-table-body">
									<StatusBadge tone={agentStatusTone(agent.status)} label={agent.status} />
								</td>
							</tr>
						{/snippet}
					</DataTable>
				</SectionCard>
			</section>

			<!-- Assigned Software -->
			{#if canViewSoftware}
				<section class="mb-6">
					<SectionCard title="Assigned Software">
						{const softwareColumns: DataTableColumn[] = $derived([
							{ key: 'name', label: 'Name' },
							{ key: 'installed_version', label: 'Installed Version' },
							{ key: 'latest_version', label: 'Latest Version' },
							{ key: 'status', label: 'Status' },
							{ key: 'actions', label: 'Details' }
						])}
						<DataTable
							columns={softwareColumns}
							rows={assignedSoftware as unknown as Record<string, unknown>[]}
							loading={assignedSoftwareLoading}
							error={assignedSoftwareError}
							emptyTitle="No software assigned to this host yet."
							rowKey={(r) => r['id'] as string}
						>
							{#snippet row(r, _index)}
								{const item = $derived(r as unknown as SoftwareItemResponse)}
								<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
									<td class="table-cell-pad text-table-body font-medium">{item.name}</td>
									<td
										class="table-cell-pad text-table-body text-[var(--text-muted)]"
										title={item.installed_version ?? undefined}
									>
										{formatVersion(resolveDisplayVersion(item.installed_version, item.installed_display_version)) ??
											'—'}
									</td>
									<td
										class="table-cell-pad text-table-body text-[var(--text-muted)]"
										title={item.latest_version ?? undefined}
									>
										{formatVersion(
											resolveDisplayVersion(
												item.latest_version,
												(item.latest_release_metadata as Record<string, unknown> | null | undefined)
													?.display_version as string | undefined
											)
										) ?? '—'}
									</td>
									<td class="table-cell-pad text-table-body">
										{#if item.update_available}
											<StatusBadge tone="warning" label="Update Available" />
										{:else if item.latest_version}
											<StatusBadge tone="success" label="Up to date" />
										{:else}
											<StatusBadge tone="neutral" label="Unknown" />
										{/if}
									</td>
									<td class="table-cell-pad text-table-body">
										<Button variant="ghost" size="sm" href="/software/{item.id}">View</Button>
									</td>
								</tr>
							{/snippet}
						</DataTable>
						{#if !assignedSoftwareLoading && !assignedSoftwareError && assignedSoftware.length > 0}
							<Pagination
								currentPage={assignedSoftwarePage}
								totalPages={assignedSoftwareTotalPages}
								total={assignedSoftwareTotal}
								onPageChange={(p) => loadAssignedSoftware(p)}
							/>
						{/if}
					</SectionCard>
				</section>
			{/if}

			<!-- Discovery Allowlist -->
			{#if canViewSoftware}
				<section class="mb-6">
					<SectionCard title="Discovery Allowlist">
						<div class="mb-3 flex flex-wrap items-center justify-between gap-2">
							<p class="mt-1 text-sm text-[var(--text-muted)]">
								{#if hostAllowlist.length === 0}
									No host-specific restrictions — tenant-wide allowlist applies, or all plugins run if none is
									configured.
								{:else}
									Host-specific entries are active. Only listed plugin types run discovery on this host, overriding
									tenant defaults.
								{/if}
							</p>
							{#if canManageSoftware}
								<Button variant="primary" size="sm" onclick={openAddAllowlistEntry}>Add Plugin Type</Button>
							{/if}
						</div>

						{const allowlistColumns: DataTableColumn[] = $derived([
							{ key: 'plugin_type', label: 'Plugin Type' },
							{ key: 'created_at', label: 'Added' },
							...(canManageSoftware ? [{ key: 'actions', label: 'Actions' }] : [])
						])}
						{#if hostAllowlistLoading}
							<p class="text-sm text-center py-4">Loading...</p>
						{:else if hostAllowlist.length === 0}
							<Callout
								tone="info"
								message="No host-specific allowlist configured. Add an entry to restrict which discovery plugins run on this host — any host-specific entries will override the tenant-wide allowlist completely."
							/>
						{:else}
							<DataTable
								columns={allowlistColumns}
								rows={hostAllowlist as unknown as Record<string, unknown>[]}
								emptyTitle="No allowlist entries."
								rowKey={(r) => r['id'] as string}
							>
								{#snippet row(r, _index)}
									{const entry = $derived(r as unknown as HostDiscoveryAllowlistEntry)}
									<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
										<td class="table-cell-pad text-table-body">
											<StatusBadge tone="info" label={entry.plugin_type} />
										</td>
										<td class="table-cell-pad text-table-body">{formatDate(entry.created_at)}</td>
										{#if canManageSoftware}
											<td class="table-cell-pad text-table-body">
												<Button
													variant="danger"
													size="sm"
													onclick={() => (allowlistDeleteConfirm = { id: entry.id, plugin_type: entry.plugin_type })}
												>
													Remove
												</Button>
											</td>
										{/if}
									</tr>
								{/snippet}
							</DataTable>
						{/if}
					</SectionCard>
				</section>
			{/if}

			<!-- Recent Update History -->
			<section class="mb-6">
				<SectionCard title="Recent Update History">
					<div class="mb-3 flex items-center justify-between">
						<a href="/history?host_id={host.id}" class="text-sm text-[var(--accent)] hover:underline"> View all → </a>
					</div>
					{const historyColumns: DataTableColumn[] = $derived([
						{ key: 'software_item_name', label: 'Software Item' },
						{ key: 'from_version', label: 'From' },
						{ key: 'to_version', label: 'To' },
						{ key: 'status', label: 'Status' },
						{ key: 'created_at', label: 'Date' }
					])}
					<DataTable
						columns={historyColumns}
						rows={recentHistory as unknown as Record<string, unknown>[]}
						emptyTitle="No update history for this host."
						rowKey={(r) => r['id'] as string}
					>
						{#snippet row(r, _index)}
							{const entry = $derived(r as unknown as UpdateHistoryResponse)}
							<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
								<td class="table-cell-pad text-table-body">
									<a href="/software/{entry.software_item_id}" class="hover:underline font-medium">
										{entry.software_item_name}
									</a>
								</td>
								<td class="table-cell-pad text-table-body" title={entry.from_version ?? undefined}>
									{formatVersion(entry.from_version)}
								</td>
								<td class="table-cell-pad text-table-body" title={entry.to_version}>
									{formatVersion(entry.to_version)}
								</td>
								<td class="table-cell-pad text-table-body">
									<StatusBadge tone={historyStatusTone(entry.status)} label={historyStatusLabel(entry.status)} />
								</td>
								<td class="table-cell-pad text-table-body">{formatDate(entry.created_at)}</td>
							</tr>
						{/snippet}
					</DataTable>
				</SectionCard>
			</section>
		{/if}
	</PageShell>
{/if}

{#if confirmDeactivate && host}
	<ConfirmDialog
		title="Deactivate Host"
		messagePrefix="Are you sure you want to deactivate"
		entityName={host.friendly_name}
		confirmLabel="Deactivate"
		confirmDisabled={submitting}
		onconfirm={executeDeactivate}
		oncancel={() => (confirmDeactivate = false)}
	/>
{/if}

{#if editHost}
	<ModalShell title="Edit Host Name" onclose={cancelEdit}>
		<FormFieldRow label="Friendly Name" inputId="edit-host-friendly-name">
			<Input
				id="edit-host-friendly-name"
				type="text"
				value={editHost.friendlyName}
				oninput={(e) => {
					if (editHost) editHost.friendlyName = (e.target as HTMLInputElement).value;
				}}
			/>
		</FormFieldRow>
		{#snippet footer()}
			<Button variant="secondary" onclick={cancelEdit}>Cancel</Button>
			<Button variant="primary" loading={submitting} onclick={executeEdit}>Save</Button>
		{/snippet}
	</ModalShell>
{/if}

<!-- Discovery allowlist modal -->
{#if showAllowlistModal}
	<ModalShell title="Add Discovery Plugin Type" onclose={closeAllowlistModal}>
		{#snippet subtitle()}Once any entry exists, only the listed plugin types will run discovery on this host.{/snippet}

		<FormFieldRow label="Plugin Type" inputId="allowlist-plugin-type">
			<Select
				id="allowlist-plugin-type"
				bind:value={allowlistForm.plugin_type}
				options={discoveryPluginTypes.map((t) => ({ value: t.plugin_type, label: t.display_name }))}
			/>
		</FormFieldRow>

		{#snippet footer()}
			<Button variant="secondary" onclick={closeAllowlistModal}>Cancel</Button>
			<Button variant="primary" disabled={!allowlistForm.plugin_type.trim()} onclick={saveAllowlistEntry}>Add</Button>
		{/snippet}
	</ModalShell>
{/if}

{#if showSetTagsModal}
	<ModalShell title="Set Tags" onclose={() => (showSetTagsModal = false)}>
		{#if allTags.length === 0}
			<p class="text-sm text-[var(--text-muted)]">
				No tags available. <a href="/host-tags" class="text-[var(--accent)] hover:underline">Create a tag</a> first.
			</p>
		{:else}
			<p class="mb-3 text-sm text-[var(--text-muted)]">Select the tags to assign to this host.</p>
			<CheckboxList items={tagItems} selected={selectedTagIds} maxHeight="max-h-64" showCounter={false} />
		{/if}
		{#snippet footer()}
			<Button variant="secondary" onclick={() => (showSetTagsModal = false)}>Cancel</Button>
			<Button variant="primary" loading={submitting} onclick={executeSetTags}>Save</Button>
		{/snippet}
	</ModalShell>
{/if}

{#if allowlistDeleteConfirm}
	<ConfirmDialog
		title="Remove Allowlist Entry"
		messagePrefix="Remove discovery plugin type"
		entityName={allowlistDeleteConfirm.plugin_type}
		confirmLabel="Remove"
		onconfirm={executeDeleteAllowlistEntry}
		oncancel={() => (allowlistDeleteConfirm = null)}
	/>
{/if}
