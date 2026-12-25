<script lang="ts">
	import { untrack } from 'svelte';
	import { SvelteSet, SvelteMap } from 'svelte/reactivity';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { getUser } from '#lib/auth.svelte.ts';
	import {
		listServices,
		approveService,
		rejectService,
		deactivateService,
		mergeService,
		updateService,
		batchServices,
		executeBatchChunked,
		ApiError
	} from '#lib/api/index.ts';
	import type { ServiceResponse, BatchActionResponse } from '#lib/api/index.ts';
	import { Actions, hasAnyAction } from '#lib/api/index.ts';
	import { formatDate, parseUrlPage, nextValidPage } from '#lib/utils.ts';
	import { showSuccess, showError } from '#lib/notifications.svelte.ts';
	import { subscribeToEvent } from '#lib/stores/events.svelte.ts';
	import { AdminEventType } from '#lib/sse.ts';
	import Button from '#lib/components/Button.svelte';
	import EllipsisIcon from '#lib/components/icons/EllipsisIcon.svelte';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import BatchActionBar from '#lib/components/BatchActionBar.svelte';
	import BatchResultDialog from '#lib/components/BatchResultDialog.svelte';
	import {
		ContextMenuItem,
		ContextMenuShell,
		DataTable,
		FilterBar,
		ModalShell,
		PageShell,
		SectionCard,
		StatusBadge,
		TableFooterBar
	} from '#lib/components/ui/index.ts';
	import { FormFieldRow, Input, Checkbox, Select } from '#lib/components/forms/index.ts';
	import { createUrlParam } from '#lib/url-params.svelte.ts';

	const CAPABILITY_FILTER_VALUES = ['all', 'software_discovery', 'ssh_remote'] as const;
	type CapabilityFilter = (typeof CAPABILITY_FILTER_VALUES)[number];

	let services: ServiceResponse[] = $state([]);
	let error: string | null = $state(null);
	let openMenuId: string | null = $state(null);
	let menuAnchor: DOMRect | null = $state(null);
	let confirmAction: {
		serviceId: string;
		action: 'approve' | 'reject' | 'delete';
		name: string;
		capabilities: string[];
	} | null = $state(null);
	let mergeSource: { id: string; name: string; capabilities: string[] } | null = $state(null);
	let mergeTargetId = $state('');
	let editPingService: { id: string; name: string; pingInterval: string } | null = $state(null);
	let submitting: boolean = $state(false);
	let isRetrying: boolean = $state(false);
	const currentPage = $derived(parseUrlPage(page.url));
	let totalPages: number = $state(1);
	let totalItems: number = $state(0);
	const capabilityParam = createUrlParam<CapabilityFilter>('capability', {
		parse: (r): CapabilityFilter =>
			CAPABILITY_FILTER_VALUES.includes(r as CapabilityFilter) ? (r as CapabilityFilter) : 'all',
		serialize: (v) => (v === 'all' ? null : v)
	});

	let selectedIds = new SvelteSet<string>();
	const selectedItemsMap = new SvelteMap<string, ServiceResponse>();
	let batchConfirmAction: string | null = $state(null);
	let batchResult: BatchActionResponse | null = $state(null);
	let selectingAllPages = $state(false);

	function canSelect(service: ServiceResponse) {
		return !service.is_embedded;
	}

	function hasActions(service: ServiceResponse) {
		if (service.status === 'pending') return true;
		if (service.status === 'deactivated') return false;
		if (service.is_embedded) return service.status === 'approved';
		return true;
	}

	const selectableServices = $derived(services.filter(canSelect));

	const allPageSelected = $derived(
		selectableServices.length > 0 && selectableServices.every((s) => selectedIds.has(s.id))
	);

	const selectAllPagesInfo = $derived(
		allPageSelected && totalItems > services.length && selectedIds.size < totalItems
			? { total: totalItems, loading: selectingAllPages, onSelect: selectAllPages }
			: undefined
	);

	const canManage = $derived(
		hasAnyAction(
			getUser(),
			Actions.SERVICES_APPROVE,
			Actions.SERVICES_REJECT,
			Actions.SERVICES_DELETE,
			Actions.SERVICES_UPDATE
		)
	);

	const batchActions = $derived.by(() => {
		const acts: { id: string; label: string; destructive?: boolean }[] = [];
		const selected = [...selectedItemsMap.values()];
		if (selected.some((s) => s.status === 'pending')) {
			acts.push({ id: 'approve', label: 'Approve' });
			acts.push({ id: 'reject', label: 'Reject', destructive: true });
		}
		if (selected.some((s) => s.status !== 'deactivated' && !s.is_embedded)) {
			acts.push({ id: 'deactivate', label: 'Deactivate', destructive: true });
		}
		return acts;
	});

	const mergeTargetOptions = $derived(
		services
			.filter(
				(s) =>
					s.status === 'approved' &&
					s.capabilities.includes('software_discovery') &&
					!s.is_embedded &&
					s.id !== mergeSource?.id
			)
			.map((t) => ({
				value: t.id,
				label: `${t.friendly_name} (${t.hostname})`
			}))
	);

	$effect(() => {
		void capabilityParam.value;
		const pg = currentPage;
		untrack(() => loadServices(pg));

		const interval = setInterval(() => {
			if (document.visibilityState === 'visible') loadServices(pg, true);
		}, 300_000);
		const unsubStatusChanged = subscribeToEvent(AdminEventType.ServiceStatusChanged, () => loadServices(pg, true));

		return () => {
			clearInterval(interval);
			unsubStatusChanged();
		};
	});

	async function loadServices(pg: number, background = false, retry = false) {
		try {
			if (!background && !retry) error = null;
			const { data: result } = await listServices({
				query: {
					capability: capabilityParam.value === 'all' ? undefined : capabilityParam.value,
					page: pg
				}
			});
			services = result.items;
			for (const service of result.items) {
				if (selectedIds.has(service.id)) selectedItemsMap.set(service.id, service);
			}
			totalPages = result.total_pages;
			totalItems = result.total;
			error = null;
		} catch (e) {
			if (!background) {
				error = e instanceof Error ? e.message : 'Failed to load services';
			}
		}
	}

	function setPage(p: number) {
		const next = new URL(page.url.href);
		if (p <= 1) {
			next.searchParams.delete('page');
		} else {
			next.searchParams.set('page', String(p));
		}
		void goto(next, { replace: true, reset: false });
	}

	function toggleMenu(id: string, button: HTMLElement) {
		if (openMenuId === id) {
			openMenuId = null;
			return;
		}
		menuAnchor = button.getBoundingClientRect();
		openMenuId = id;
	}

	function closeMenu() {
		openMenuId = null;
	}

	function requestConfirm(
		serviceId: string,
		action: 'approve' | 'reject' | 'delete',
		name: string,
		capabilities: string[] = []
	) {
		closeMenu();
		confirmAction = { serviceId, action, name, capabilities };
	}

	function getCredentialWarnings(capabilities: string[]): string[] {
		const warnings: string[] = [];
		if (capabilities.includes('database_access')) {
			warnings.push('This service will receive direct database access credentials.');
		}
		if (capabilities.includes('master_key_access')) {
			warnings.push('This service will receive the master encryption key.');
		}
		if (capabilities.includes('nats_access')) {
			warnings.push('This service will receive NATS connection details.');
		}
		if (capabilities.includes('ca_management')) {
			warnings.push('This service can request CA certificate rotation.');
		}
		return warnings;
	}

	function cancelConfirm() {
		confirmAction = null;
	}

	function openMergeDialog(service: ServiceResponse) {
		closeMenu();
		mergeSource = { id: service.id, name: service.friendly_name, capabilities: service.capabilities };
		mergeTargetId = '';
	}

	function cancelMerge() {
		mergeSource = null;
		mergeTargetId = '';
	}

	async function executeMerge() {
		if (!mergeSource || !mergeTargetId || submitting) return;
		const sourceId = mergeSource.id;
		submitting = true;
		try {
			error = null;
			await mergeService({ path: { target_id: mergeTargetId }, body: { source_id: sourceId } });
			mergeSource = null;
			mergeTargetId = '';
			await loadServices(currentPage);
			const p = nextValidPage(currentPage, totalPages);
			if (p !== null) await loadServices(p);
		} catch (e) {
			const apiCode = e instanceof ApiError ? (e.errorCode ?? undefined) : undefined;
			error = describeMergeError(apiCode) ?? (e instanceof Error ? e.message : 'Failed to merge service');
		} finally {
			submitting = false;
		}
	}

	async function executeConfirmed() {
		if (!confirmAction || submitting) return;
		const { serviceId, action } = confirmAction;
		confirmAction = null;
		submitting = true;

		try {
			error = null;
			if (action === 'approve') {
				const { data: updated } = await approveService({ path: { id: serviceId } });
				services = services.map((service) => (service.id === serviceId ? updated : service));
			} else if (action === 'reject') {
				await rejectService({ path: { id: serviceId } });
				await loadServices(currentPage);
				const p = nextValidPage(currentPage, totalPages);
				if (p !== null) await loadServices(p);
			} else if (action === 'delete') {
				await deactivateService({ path: { id: serviceId } });
				await loadServices(currentPage);
				const p = nextValidPage(currentPage, totalPages);
				if (p !== null) await loadServices(p);
			}
		} catch (e) {
			error = e instanceof Error ? e.message : `Failed to ${action} service`;
		} finally {
			submitting = false;
		}
	}

	function openPingDialog(service: ServiceResponse) {
		closeMenu();
		editPingService = {
			id: service.id,
			name: service.friendly_name,
			pingInterval: service.ping_interval_seconds != null ? String(service.ping_interval_seconds) : ''
		};
	}

	function cancelPingEdit() {
		editPingService = null;
	}

	async function executePingEdit() {
		if (!editPingService || submitting) return;
		const val = editPingService.pingInterval.trim();
		const seconds = val === '' ? 0 : parseInt(val, 10);
		if (val !== '' && (isNaN(seconds) || seconds < 0)) {
			error = 'Ping interval must be a positive number or empty to clear.';
			return;
		}
		submitting = true;
		try {
			error = null;
			const { data: updated } = await updateService({
				path: { id: editPingService.id },
				body: { ping_interval_seconds: val === '' ? 0 : seconds }
			});
			services = services.map((s) => (s.id === updated.id ? updated : s));
			editPingService = null;
		} catch (e) {
			error = e instanceof Error ? e.message : 'Failed to update ping interval';
		} finally {
			submitting = false;
		}
	}

	function toggleSelectAll() {
		if (allPageSelected) {
			for (const s of selectableServices) {
				selectedIds.delete(s.id);
				selectedItemsMap.delete(s.id);
			}
		} else {
			for (const s of selectableServices) {
				selectedIds.add(s.id);
				selectedItemsMap.set(s.id, s);
			}
		}
	}

	function toggleSelect(id: string) {
		const service = services.find((s) => s.id === id);
		if (!service || !canSelect(service)) return;
		if (selectedIds.has(id)) {
			selectedIds.delete(id);
			selectedItemsMap.delete(id);
		} else {
			selectedIds.add(id);
			selectedItemsMap.set(id, service);
		}
	}

	function requestBatchAction(actionId: string) {
		batchConfirmAction = actionId;
	}

	async function selectAllPages() {
		selectingAllPages = true;
		try {
			let p = 1;
			while (true) {
				const { data: result } = await listServices({
					query: {
						capability: capabilityParam.value === 'all' ? undefined : capabilityParam.value,
						page: p,
						per_page: 100
					}
				});
				for (const service of result.items) {
					if (!canSelect(service)) continue;
					selectedIds.add(service.id);
					selectedItemsMap.set(service.id, service);
				}
				if (p >= result.total_pages) break;
				p++;
			}
		} catch {
			showError('Failed to select all items');
		} finally {
			selectingAllPages = false;
		}
	}

	async function executeBatchAction() {
		if (!batchConfirmAction || submitting) return;
		const action = batchConfirmAction;
		batchConfirmAction = null;
		submitting = true;
		try {
			const response = await executeBatchChunked(
				action,
				[...selectedIds],
				async (a, i) => (await batchServices({ body: { action: a, ids: i } })).data!
			);
			if (response.failed.length > 0) {
				batchResult = response;
			} else {
				showSuccess(`${response.succeeded.length} service(s) ${action}d successfully.`);
			}
			selectedIds.clear();
			selectedItemsMap.clear();
			await loadServices(currentPage);
			const p = nextValidPage(currentPage, totalPages);
			if (p !== null) await loadServices(p);
		} catch (e) {
			showError(e instanceof Error ? e.message : `Failed to ${action} services`);
		} finally {
			submitting = false;
		}
	}

	function handleWindowClick(event: MouseEvent) {
		if (openMenuId && !(event.target as HTMLElement).closest('.actions-menu, [data-ui="context-menu-shell"]')) {
			closeMenu();
		}
	}

	function describeMergeError(code: string | undefined): string | undefined {
		switch (code) {
			case 'service.embedded_target':
				return 'Cannot merge into an embedded service.';
			case 'service.embedded_source':
				return 'Cannot merge from an embedded service.';
			case 'service.merge_invariant':
				return 'Service merge state is inconsistent. Contact an administrator.';
			default:
				return undefined;
		}
	}

	const confirmLabels = {
		approve: { title: 'Approve Service', verb: 'approve', confirmVariant: 'primary' as const },
		reject: { title: 'Reject Service', verb: 'reject', confirmVariant: 'danger' as const },
		delete: { title: 'Delete Service', verb: 'permanently delete', confirmVariant: 'danger' as const }
	} as const;
</script>

<svelte:window onclick={handleWindowClick} />

{#if getUser()}
	<PageShell title="Services" description="Review enrolled runtime services and manage approvals.">
		<SectionCard title="Registered Services">
			{#snippet filterBar()}
				<FilterBar>
					{#snippet filters()}
						<Select
							id="services-capability-filter"
							width="auto"
							aria-label="Filter by capability"
							value={capabilityParam.value}
							options={[
								{ value: 'all', label: 'All' },
								{ value: 'software_discovery', label: 'Software Discovery' },
								{ value: 'ssh_remote', label: 'SSH Remote' }
							]}
							onchange={(e) => {
								capabilityParam.set((e.currentTarget as HTMLSelectElement).value as CapabilityFilter);
							}}
						/>
					{/snippet}
				</FilterBar>
			{/snippet}
			<DataTable
				columns={[]}
				rows={services as unknown as Record<string, unknown>[]}
				{error}
				emptyTitle="No services registered yet"
				emptyDescription="Agents, MQTT services, SSH agents, and schedulers appear here when they enroll with the controller."
				rowKey={(row) => (row as unknown as ServiceResponse).id}
			>
				{#snippet header()}
					<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
						{#if canManage}
							<th
								class="w-10 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
								scope="col"
							>
								<Checkbox
									id="services-batch-select-all"
									checked={allPageSelected}
									indeterminate={!allPageSelected && selectedIds.size > 0}
									disabled={selectableServices.length === 0}
									onchange={toggleSelectAll}
									aria-label="Select all"
								/>
							</th>
						{/if}
						<th
							class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
							scope="col"
						>
							Name
						</th>
						<th
							class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
							scope="col"
						>
							Label
						</th>
						<th
							class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
							scope="col"
						>
							Hostname
						</th>
						<th
							class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
							scope="col"
						>
							IP
						</th>
						<th
							class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
							scope="col"
						>
							Status
						</th>
						<th
							class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
							scope="col"
						>
							Last Seen
						</th>
						{#if canManage}
							<th
								class="w-20 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
								scope="col"
							></th>
						{/if}
					</tr>
				{/snippet}
				{#snippet row(rowValue, _index)}
					{const service = $derived(rowValue as unknown as ServiceResponse)}
					<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
						{#if canManage}
							<td class="table-cell-pad">
								{#if canSelect(service)}
									<Checkbox
										id="service-row-{service.id}"
										checked={selectedIds.has(service.id)}
										onchange={() => toggleSelect(service.id)}
										aria-label="Select {service.friendly_name}"
									/>
								{:else}
									<span class="text-[var(--text-muted)]">-</span>
								{/if}
							</td>
						{/if}
						<td class="table-cell-pad text-[var(--text-primary)]">{service.friendly_name}</td>
						<td class="table-cell-pad text-[var(--text-primary)]">
							<StatusBadge tone="neutral" label={service.service_label} />
						</td>
						<td class="table-cell-pad text-[var(--text-primary)]">{service.hostname}</td>
						<td class="table-cell-pad text-[var(--text-primary)]">{service.ip_address ?? '\u2014'}</td>
						<td class="table-cell-pad text-[var(--text-primary)]">
							<div class="flex flex-col items-start gap-1.5" data-ui="status-badge-stack">
								{#if service.status === 'pending'}
									<StatusBadge tone="warning" label="Pending" />
								{:else if service.status === 'approved'}
									<StatusBadge tone="success" label="Approved" />
								{:else if service.status === 'deactivated'}
									<StatusBadge tone="neutral" label="Deactivated" />
								{:else}
									<StatusBadge tone="danger" label="Rejected" />
								{/if}
								{#if service.is_embedded}
									<StatusBadge tone="neutral" label="Embedded" />
								{/if}
								{#if service.yielded_to && service.yielded_to.length > 0}
									<StatusBadge tone="warning" label={`Yielded (${service.yielded_to.length})`} />
								{/if}
							</div>
						</td>
						<td class="table-cell-pad text-[var(--text-primary)]">{formatDate(service.last_seen_at)}</td>
						{#if canManage}
							<td class="table-cell-pad">
								{#if hasActions(service)}
									<div class="actions-menu">
										<Button
											variant="ghost"
											size="sm"
											ariaLabel="Actions for {service.friendly_name}"
											onclick={(e) => {
												e.stopPropagation();
												toggleMenu(service.id, e.currentTarget);
											}}
										>
											{#snippet leadingIcon()}<EllipsisIcon />{/snippet}
											<span class="sr-only">Actions for {service.friendly_name}</span>
										</Button>
									</div>
								{/if}
							</td>
						{/if}
					</tr>
				{/snippet}
				{#snippet errorActions()}
					<Button
						variant="primary"
						class="mt-3"
						loading={isRetrying}
						onclick={async () => {
							isRetrying = true;
							try {
								await loadServices(currentPage, false, true);
							} finally {
								isRetrying = false;
							}
						}}
					>
						Retry
					</Button>
				{/snippet}
				{#snippet footer()}
					{#if !error}
						<TableFooterBar {currentPage} {totalPages} total={totalItems} onPageChange={setPage} />
					{/if}
				{/snippet}
			</DataTable>
		</SectionCard>
	</PageShell>

	{#if canManage && selectedIds.size > 0}
		<BatchActionBar
			selectedCount={selectedIds.size}
			actions={batchActions}
			onaction={requestBatchAction}
			oncancel={() => {
				selectedIds.clear();
				selectedItemsMap.clear();
			}}
			selectAllPages={selectAllPagesInfo}
		/>
	{/if}

	{#if batchConfirmAction}
		<ConfirmDialog
			title="Batch {batchConfirmAction}"
			messagePrefix="Are you sure you want to {batchConfirmAction}"
			entityName="{selectedIds.size} service(s)"
			confirmLabel={submitting
				? 'Processing...'
				: batchConfirmAction === 'approve'
					? 'Approve'
					: batchConfirmAction === 'reject'
						? 'Reject'
						: 'Deactivate'}
			confirmVariant={batchConfirmAction === 'approve' ? 'primary' : 'danger'}
			confirmDisabled={submitting}
			onconfirm={executeBatchAction}
			oncancel={() => (batchConfirmAction = null)}
		/>
	{/if}

	{#if batchResult}
		<BatchResultDialog title="Batch Action Results" response={batchResult} onclose={() => (batchResult = null)} />
	{/if}

	{#if openMenuId && menuAnchor}
		{const service = $derived(services.find((s) => s.id === openMenuId))}
		{#if service}
			<ContextMenuShell anchorRect={menuAnchor} onclose={closeMenu}>
				{#if service.status === 'pending'}
					{#if !service.is_embedded}
						<li>
							<ContextMenuItem label="Merge Into..." onclick={() => openMergeDialog(service)} />
						</li>
					{/if}
					<li>
						<ContextMenuItem
							label="Approve"
							onclick={() => requestConfirm(service.id, 'approve', service.friendly_name, service.capabilities)}
						/>
					</li>
					<li>
						<ContextMenuItem
							label="Reject"
							destructive
							onclick={() => requestConfirm(service.id, 'reject', service.friendly_name)}
						/>
					</li>
				{:else}
					<li>
						<ContextMenuItem label="Edit Ping Interval" onclick={() => openPingDialog(service)} />
					</li>
					{#if !service.is_embedded}
						<li>
							<ContextMenuItem
								label="Delete"
								destructive
								onclick={() => requestConfirm(service.id, 'delete', service.friendly_name)}
							/>
						</li>
					{/if}
				{/if}
			</ContextMenuShell>
		{/if}
	{/if}

	{#if confirmAction}
		{const labels = $derived(confirmLabels[confirmAction.action])}
		<ConfirmDialog
			title={labels.title}
			messagePrefix="Are you sure you want to {labels.verb}"
			entityName={confirmAction.name}
			confirmLabel={submitting ? 'Processing...' : labels.title}
			confirmVariant={labels.confirmVariant}
			confirmDisabled={submitting}
			warnings={confirmAction.action === 'approve' ? getCredentialWarnings(confirmAction.capabilities) : []}
			onconfirm={executeConfirmed}
			oncancel={cancelConfirm}
		/>
	{/if}

	{#if mergeSource}
		<ModalShell title="Merge Service" onclose={cancelMerge}>
			{#snippet subtitle()}Merge <strong>{mergeSource!.name}</strong> into an existing service. The source service's enrollment
				will be transferred to the target, preserving the target's history.{/snippet}
			<FormFieldRow label="Select target service">
				<Select
					id="merge-target"
					bind:value={mergeTargetId}
					placeholder="-- Select a service --"
					options={mergeTargetOptions}
				/>
			</FormFieldRow>
			{#snippet footer()}
				<Button variant="secondary" onclick={cancelMerge}>Cancel</Button>
				<Button variant="primary" loading={submitting} disabled={!mergeTargetId} onclick={executeMerge}>Merge</Button>
			{/snippet}
		</ModalShell>
	{/if}

	{#if editPingService}
		<ModalShell title="Edit Ping Interval" onclose={cancelPingEdit}>
			{#snippet subtitle()}Set a custom ping interval for <strong>{editPingService!.name}</strong>. Leave empty to use
				the service-profile default.{/snippet}
			<FormFieldRow label="Ping interval (seconds)">
				<Input
					id="services-ping-interval"
					type="number"
					min="0"
					placeholder="Default"
					class="w-full"
					bind:value={editPingService.pingInterval}
				/>
			</FormFieldRow>
			{#snippet footer()}
				<Button variant="secondary" onclick={cancelPingEdit}>Cancel</Button>
				<Button variant="primary" loading={submitting} onclick={executePingEdit}>Save</Button>
			{/snippet}
		</ModalShell>
	{/if}
{/if}
