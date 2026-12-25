<script lang="ts">
	import { onMount, onDestroy } from 'svelte';
	import { getUser } from '#lib/auth.svelte.ts';
	import { listHosts, listServices, listSoftwareItems, listUpdateHistory } from '#lib/api/index.ts';
	import { formatDate } from '#lib/utils.ts';
	import { subscribeToEvent } from '#lib/stores/events.svelte.ts';
	import { AdminEventType } from '#lib/sse.ts';
	import { Actions, hasAction } from '#lib/api/index.ts';
	import type { UpdateHistoryResponse } from '#lib/api/index.ts';
	import type { ServiceResponse } from '#lib/api/index.ts';
	import { Callout, DataTable, PageShell, SectionCard, StatCard, StatusBadge } from '#lib/components/ui/index.ts';
	import Button from '#lib/components/Button.svelte';

	// --- Dashboard state ---
	let loading = $state(true);
	let error: string | null = $state(null);

	let totalHosts = $state(0);
	let services: ServiceResponse[] = $state([]);
	let totalServices = $state(0);
	let totalSoftwareItems = $state(0);
	let unfeaturedSoftwareCount = $state(0);
	let recentUpdates: UpdateHistoryResponse[] = $state([]);
	let totalRecentUpdates = $state(0);

	// --- Derived stats ---
	const pendingServices = $derived(services.filter((s) => s.status === 'pending').length);
	const pendingUpdateCount = $derived(
		recentUpdates.filter((u) => u.status === 'queued' || u.status === 'pending' || u.status === 'in_progress').length
	);
	const failedUpdates = $derived(recentUpdates.filter((u) => u.status === 'failed').length);
	const hasAttentionItems = $derived(pendingServices > 0 || failedUpdates > 0);

	// --- Actions ---
	const canViewHosts = $derived(hasAction(getUser(), Actions.HOSTS_READ));
	const canViewAgents = $derived(hasAction(getUser(), Actions.SERVICES_READ));
	const canViewSoftware = $derived(hasAction(getUser(), Actions.SOFTWARE_READ));

	let refreshInterval: ReturnType<typeof setInterval> | null = null;
	let unsubscribers: (() => void)[] = [];

	onMount(() => {
		loadDashboard();

		unsubscribers.push(
			subscribeToEvent(AdminEventType.HostUpdated, () => loadDashboard(true)),
			subscribeToEvent(AdminEventType.HostCreated, () => loadDashboard(true)),
			subscribeToEvent(AdminEventType.ServiceStatusChanged, () => loadDashboard(true)),
			subscribeToEvent(AdminEventType.SoftwareItemUpdated, () => loadDashboard(true)),
			subscribeToEvent(AdminEventType.SoftwareItemCreated, () => loadDashboard(true)),
			subscribeToEvent(AdminEventType.VersionCheckCompleted, () => loadDashboard(true)),
			subscribeToEvent(AdminEventType.UpdateCompleted, () => loadDashboard(true))
		);

		refreshInterval = setInterval(() => {
			if (document.visibilityState === 'visible') loadDashboard(true);
		}, 300_000);
	});

	onDestroy(() => {
		for (const unsub of unsubscribers) unsub();
		if (refreshInterval) clearInterval(refreshInterval);
	});

	async function loadDashboard(background = false) {
		if (!background) {
			loading = true;
			error = null;
		}

		// Build promises based on permissions, using large perPage to get good counts
		const promises: Promise<void>[] = [];

		const swallowOnBackground = <T,>(p: Promise<T>): Promise<T | void> => (background ? p.catch(() => undefined) : p);

		if (canViewHosts) {
			promises.push(
				swallowOnBackground(
					listHosts({ query: { page: 1, per_page: 1 } }).then(({ data: result }) => {
						totalHosts = result.total;
					})
				)
			);
		}

		if (canViewAgents) {
			promises.push(
				swallowOnBackground(
					listServices({ query: { page: 1, per_page: 100 } }).then(({ data: result }) => {
						services = result.items;
						totalServices = result.total;
					})
				)
			);
		}

		if (canViewSoftware) {
			promises.push(
				swallowOnBackground(
					listSoftwareItems({ query: { page: 1, per_page: 1, featured: true } }).then(({ data: result }) => {
						totalSoftwareItems = result.total;
					})
				)
			);

			promises.push(
				swallowOnBackground(
					listSoftwareItems({ query: { page: 1, per_page: 1, featured: false } }).then(({ data: result }) => {
						unfeaturedSoftwareCount = result.total;
					})
				)
			);

			promises.push(
				swallowOnBackground(
					listUpdateHistory({ query: { page: 1, per_page: 5 } }).then(({ data: result }) => {
						recentUpdates = result.items;
						totalRecentUpdates = result.total;
					})
				)
			);
		}

		try {
			await Promise.all(promises);
			if (background) error = null;
		} catch (e) {
			if (!background) {
				error = e instanceof Error ? e.message : 'Failed to load dashboard data';
			}
		} finally {
			if (!background) loading = false;
		}
	}

	function statusBadgeTone(status: string): 'neutral' | 'info' | 'success' | 'warning' | 'danger' {
		switch (status) {
			case 'completed':
				return 'success';
			case 'failed':
				return 'danger';
			case 'in_progress':
				return 'info';
			case 'pending':
			case 'queued':
				return 'warning';
			default:
				return 'neutral';
		}
	}
</script>

{#if getUser()}
	<PageShell title="Dashboard" description="Overview of hosts, services, and update activity across your environment.">
		{#if error}
			<Callout tone="danger" message={error}>
				<Button variant="primary" class="mt-3" onclick={() => loadDashboard()}>Retry</Button>
			</Callout>
		{/if}

		{#if loading}
			<SectionCard>
				<p class="py-12 text-center text-[var(--text-muted)]">Loading dashboard...</p>
			</SectionCard>
		{:else}
			<SectionCard title="Summary">
				<div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
					{#if canViewHosts}
						<StatCard href="/hosts" label="Hosts" value={totalHosts} valueTone="success" subLabel="registered hosts" />
					{/if}

					{#if canViewAgents}
						<StatCard
							href="/services"
							label="Services"
							value={totalServices}
							subLabel={pendingServices > 0 ? `${pendingServices} pending approval` : 'No pending approvals'}
						/>
					{/if}

					{#if canViewSoftware}
						<StatCard
							href="/software"
							label="Updates pending"
							value={pendingUpdateCount}
							valueTone="info"
							subLabel={`${totalSoftwareItems + unfeaturedSoftwareCount} tracked software items`}
						/>

						<StatCard
							href="/history?status=failed"
							label="Errors"
							value={failedUpdates}
							valueTone="danger"
							subLabel={failedUpdates > 0
								? `${failedUpdates} failed updates in recent activity`
								: 'No recent update failures'}
						/>
					{/if}
				</div>
			</SectionCard>

			{#if hasAttentionItems}
				<SectionCard title="Attention Needed">
					<div class="space-y-3">
						{#if pendingServices > 0 && canViewAgents}
							<Callout tone="warning" title="Services awaiting approval">
								<div class="flex items-center justify-between gap-2">
									<div class="flex items-center gap-2">
										<StatusBadge
											tone="warning"
											label={pendingServices === 1 ? '1 pending service' : `${pendingServices} pending services`}
										/>
									</div>
									<Button variant="ghost" size="sm" href="/services?status=pending">Review</Button>
								</div>
							</Callout>
						{/if}

						{#if failedUpdates > 0 && canViewSoftware}
							<Callout tone="danger" title="Recent update failures">
								<div class="flex items-center justify-between gap-2">
									<StatusBadge
										tone="danger"
										label={failedUpdates === 1 ? '1 failed update' : `${failedUpdates} failed updates`}
									/>
									<Button variant="ghost" size="sm" href="/history?status=failed">Investigate</Button>
								</div>
							</Callout>
						{/if}
					</div>
				</SectionCard>
			{/if}

			{#if canViewSoftware}
				<SectionCard title="Recent Updates">
					{#snippet actions()}
						{#if totalRecentUpdates > 5}
							<Button variant="ghost" size="sm" href="/history">View all</Button>
						{/if}
					{/snippet}

					<DataTable
						columns={[]}
						rows={recentUpdates as unknown as Record<string, unknown>[]}
						emptyTitle="No updates yet"
						emptyDescription="Updates will appear here once triggered."
						rowKey={(row) => (row as unknown as UpdateHistoryResponse).id}
					>
						{#snippet header()}
							<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
								<th
									class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
									scope="col"
								>
									Software
								</th>
								<th
									class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
									scope="col"
								>
									Host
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
									Date
								</th>
							</tr>
						{/snippet}
						{#snippet row(rowValue, _index)}
							{const entry = $derived(rowValue as unknown as UpdateHistoryResponse)}
							<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
								<td class="table-cell-pad text-table-body text-[var(--text-primary)]">{entry.software_item_name}</td>
								<td class="table-cell-pad text-table-body text-[var(--text-secondary)]">{entry.host_name}</td>
								<td class="table-cell-pad text-[var(--text-primary)]">
									<StatusBadge tone={statusBadgeTone(entry.status)} label={entry.status} />
								</td>
								<td class="table-cell-pad text-table-body text-[var(--text-secondary)]">
									{formatDate(entry.created_at)}
								</td>
							</tr>
						{/snippet}
					</DataTable>
				</SectionCard>
			{/if}
		{/if}
	</PageShell>
{/if}
