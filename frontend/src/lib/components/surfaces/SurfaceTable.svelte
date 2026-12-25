<script lang="ts">
	import DataTable from '#lib/components/ui/DataTable.svelte';
	import TableFooterBar from '#lib/components/ui/TableFooterBar.svelte';
	import SurfaceInteractionButton from './SurfaceInteractionButton.svelte';
	import {
		buildSurfaceInteractionRequest,
		dispatchSurfaceInteraction,
		resolveInteraction,
		type SurfaceEncryptionContext
	} from '#lib/surfaces/interactions.ts';
	import type {
		DataSourceDescriptor,
		InteractionDescriptor,
		SurfaceNode,
		SurfaceTableColumn,
		SurfaceTableRowAction,
		SurfaceEntityRef
	} from '#lib/surfaces/contract.ts';
	import StatusBadge from '#lib/components/ui/StatusBadge.svelte';
	import { entityRoute } from '#lib/surfaces/entity-routes.ts';
	import { untrack } from 'svelte';

	let {
		surfaceId,
		node,
		dataSource,
		dataLoadInteraction,
		interactions = [],
		targetProviderId,
		encryptionContext,
		baseParams = {},
		rows = [],
		initialPage = 1,
		onPageChange
	}: {
		surfaceId: string;
		node: Extract<SurfaceNode, { kind: 'table' }>;
		dataSource?: DataSourceDescriptor;
		dataLoadInteraction?: InteractionDescriptor;
		interactions?: InteractionDescriptor[];
		targetProviderId?: string;
		encryptionContext?: SurfaceEncryptionContext;
		baseParams?: Record<string, unknown>;
		rows?: Record<string, unknown>[];
		initialPage?: number;
		onPageChange?: (dataSourceId: string, page: number) => void;
	} = $props();

	let loading = $state(false);
	let loadError = $state<string | null>(null);
	let tableRows = $state<Record<string, unknown>[]>([]);
	let currentPage = $state(untrack(() => initialPage));
	let totalPages = $state(1);
	let total = $state(0);
	let perPage = $derived(dataSource?.pagination?.default_page_size ?? 20);
	let latestRequestId = 0;

	const resolvedRowActions = $derived(
		(node.row_actions ?? [])
			.map((rowAction) => ({
				rowAction,
				interaction: resolveInteraction(interactions, rowAction.interaction_id, rowAction.http_method)
			}))
			.filter((candidate): candidate is { rowAction: SurfaceTableRowAction; interaction: InteractionDescriptor } =>
				Boolean(candidate.interaction)
			)
	);

	function rowItemId(row: Record<string, unknown>): string | undefined {
		return typeof row.id === 'string' || typeof row.id === 'number' ? String(row.id) : undefined;
	}

	function rowActionItemId(rowAction: SurfaceTableRowAction, row: Record<string, unknown>): string | undefined {
		return rowAction.http_method === 'put' || rowAction.http_method === 'delete' ? rowItemId(row) : undefined;
	}
	const hasRowActions = $derived(resolvedRowActions.length > 0);
	const resolvedColumns = $derived<SurfaceTableColumn[]>(
		(node.columns?.length ?? 0) > 0
			? (node.columns ?? [])
			: tableRows.length > 0
				? Object.keys(tableRows[0]).map((key) => ({ key, label: key }))
				: []
	);
	const showProviderFooter = $derived(
		dataSource?.kind.kind === 'provider_query' &&
			!loadError &&
			!loading &&
			(tableRows.length > 0 || totalPages > 1 || total > perPage)
	);
	const showInlineFooter = $derived(showProviderFooter && tableRows.length > 0);
	const showStandaloneFooter = $derived(showProviderFooter && tableRows.length === 0);
	const hasEntityLinkColumns = $derived(resolvedColumns.some((col) => col.cell_type?.kind === 'entity_link'));

	$effect(() => {
		if (dataSource?.kind.kind !== 'static') {
			return;
		}
		latestRequestId += 1;
		loading = false;
		const staticRows = Array.isArray(dataSource.kind.data) ? (dataSource.kind.data as Record<string, unknown>[]) : rows;
		tableRows = staticRows;
		total = staticRows.length;
		totalPages = 1;
		currentPage = 1;
		loadError = null;
	});

	$effect(() => {
		if (!dataSource || dataSource.kind.kind !== 'provider_query' || !dataLoadInteraction) {
			return;
		}
		void loadPage(currentPage);
	});

	$effect(() => {
		if (typeof window === 'undefined') {
			return;
		}
		const handleReload = (event: Event) => {
			if (!dataSource || dataSource.kind.kind !== 'provider_query' || !dataLoadInteraction) {
				return;
			}
			const detail = (event as CustomEvent<{ surfaceId?: string; targetProviderId?: string | null }>).detail;
			if (!detail || detail.surfaceId !== surfaceId) {
				return;
			}
			if ((detail.targetProviderId ?? null) !== (targetProviderId ?? null)) {
				return;
			}
			void loadPage(currentPage);
		};
		window.addEventListener('surface:reload', handleReload);
		return () => {
			window.removeEventListener('surface:reload', handleReload);
		};
	});

	$effect(() => {
		const propPage = initialPage;
		if (propPage !== untrack(() => currentPage)) {
			currentPage = propPage;
		}
	});

	function isRowActionVisible(rowAction: SurfaceTableRowAction, row: Record<string, unknown>): boolean {
		if (!rowAction.visible_when) {
			return true;
		}
		const value = row[rowAction.visible_when.field];
		const isPresent = value != null && value !== '';
		return rowAction.visible_when.condition === 'present' ? isPresent : !isPresent;
	}

	function rowParams(row: Record<string, unknown>): Record<string, unknown> {
		return {
			...baseParams,
			...row
		};
	}

	async function loadPage(page: number): Promise<void> {
		if (!dataSource || dataSource.kind.kind !== 'provider_query' || !dataLoadInteraction) {
			return;
		}

		const requestId = ++latestRequestId;
		loading = true;
		loadError = null;
		try {
			const request = await buildSurfaceInteractionRequest(
				dataLoadInteraction,
				{
					...baseParams,
					page,
					per_page: perPage
				},
				{
					targetProviderId,
					encryption: encryptionContext
				}
			);
			const result = await dispatchSurfaceInteraction(surfaceId, dataLoadInteraction, request);
			const resultObj = result as Record<string, unknown>;
			if (requestId !== latestRequestId) {
				return;
			}

			if (resultObj?.items && resultObj?.total_pages != null) {
				tableRows = (resultObj.items as Record<string, unknown>[]) ?? [];
				total = (resultObj.total as number) ?? tableRows.length;
				currentPage = (resultObj.page as number) ?? page;
				perPage = (resultObj.per_page as number) ?? perPage;
				totalPages = (resultObj.total_pages as number) ?? 1;
			} else {
				tableRows = Array.isArray(result) ? (result as Record<string, unknown>[]) : [];
				total = tableRows.length;
				currentPage = 1;
				totalPages = 1;
			}
		} catch (error) {
			if (requestId !== latestRequestId) {
				return;
			}
			loadError = error instanceof Error ? error.message : 'Failed to load table data.';
			tableRows = [];
			total = 0;
			totalPages = 1;
		} finally {
			if (requestId === latestRequestId) {
				loading = false;
			}
		}
	}

	function handlePageChange(page: number): void {
		currentPage = page;
		onPageChange?.(node.data_source_id, page);
	}
</script>

<div class="space-y-4">
	{#if hasEntityLinkColumns}
		{#snippet entityLinkHeader()}
			<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
				{#each resolvedColumns as col (col.key)}
					<th
						class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
						scope="col"
					>
						{col.label}
					</th>
				{/each}
				{#if hasRowActions}
					<th
						class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
						scope="col"
					>
						Actions
					</th>
				{/if}
			</tr>
		{/snippet}
		{#snippet entityLinkRow(rowRecord: Record<string, unknown>, _index: number)}
			<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
				{#each resolvedColumns as col (col.key)}
					<td class="table-cell-pad text-[var(--text-primary)]">
						{#if col.cell_type?.kind === 'entity_link'}
							{const entityRef = $derived(rowRecord[col.key] as SurfaceEntityRef | null | undefined)}
							{#if entityRef == null}
								<span class="text-[var(--text-muted)]">—</span>
							{:else if entityRef.found === true}
								{const route = $derived(entityRoute(col.cell_type.entity_type, entityRef.entity_id))}
								{#if route}
									<a href={route} class="hover:underline font-medium">{entityRef.label}</a>
								{:else}
									{entityRef.label}
								{/if}
							{:else if entityRef.found === false}
								<StatusBadge tone="warning" label="Unknown entity" />
							{:else}
								{entityRef.entity_id}
							{/if}
						{:else}
							{String(rowRecord[col.key] ?? '')}
						{/if}
					</td>
				{/each}
				{#if hasRowActions}
					<td class="table-cell-pad whitespace-nowrap">
						<div class="@container/buttons flex flex-nowrap items-center gap-1">
							{#each resolvedRowActions as { rowAction, interaction } (`${rowAction.interaction_id}:${rowAction.http_method}`)}
								{#if isRowActionVisible(rowAction, rowRecord)}
									<SurfaceInteractionButton
										{surfaceId}
										{interaction}
										{interactions}
										{targetProviderId}
										{encryptionContext}
										baseParams={rowParams(rowRecord)}
										rowSeed={rowRecord}
										itemId={rowActionItemId(rowAction, rowRecord)}
										size="sm"
										labelDisplay={interaction.icon ? 'icon-only' : 'always'}
										oncomplete={async () => {
											await loadPage(currentPage);
										}}
									/>
								{/if}
							{/each}
						</div>
					</td>
				{/if}
			</tr>
		{/snippet}
		<!-- Entity-link path: custom row snippet handles cells + row actions internally. -->
		<DataTable
			columns={resolvedColumns}
			rows={tableRows}
			{loading}
			error={loadError}
			emptyTitle={dataSource?.empty_state?.title ?? 'No rows available'}
			emptyDescription={dataSource?.empty_state?.description}
			header={entityLinkHeader}
			row={entityLinkRow}
		>
			{#snippet footer()}
				{#if showInlineFooter}
					<TableFooterBar {total} {currentPage} {totalPages} onPageChange={handlePageChange} />
				{/if}
			{/snippet}
		</DataTable>
	{:else if hasRowActions}
		<!-- Plain cells with row actions: DataTable renders default tr + rowActions snippet. -->
		<DataTable
			columns={resolvedColumns}
			rows={tableRows}
			{loading}
			error={loadError}
			emptyTitle={dataSource?.empty_state?.title ?? 'No rows available'}
			emptyDescription={dataSource?.empty_state?.description}
		>
			{#snippet rowActions(row)}
				<div class="@container/buttons flex flex-nowrap items-center gap-1">
					{#each resolvedRowActions as { rowAction, interaction } (`${rowAction.interaction_id}:${rowAction.http_method}`)}
						{#if isRowActionVisible(rowAction, row)}
							<SurfaceInteractionButton
								{surfaceId}
								{interaction}
								{interactions}
								{targetProviderId}
								{encryptionContext}
								baseParams={rowParams(row)}
								rowSeed={row}
								itemId={rowActionItemId(rowAction, row)}
								size="sm"
								labelDisplay={interaction.icon ? 'icon-only' : 'always'}
								oncomplete={async () => {
									await loadPage(currentPage);
								}}
							/>
						{/if}
					{/each}
				</div>
			{/snippet}
			{#snippet footer()}
				{#if showInlineFooter}
					<TableFooterBar {total} {currentPage} {totalPages} onPageChange={handlePageChange} />
				{/if}
			{/snippet}
		</DataTable>
	{:else}
		<!-- Plain cells, no row actions. -->
		<DataTable
			columns={resolvedColumns}
			rows={tableRows}
			{loading}
			error={loadError}
			emptyTitle={dataSource?.empty_state?.title ?? 'No rows available'}
			emptyDescription={dataSource?.empty_state?.description}
		>
			{#snippet footer()}
				{#if showInlineFooter}
					<TableFooterBar {total} {currentPage} {totalPages} onPageChange={handlePageChange} />
				{/if}
			{/snippet}
		</DataTable>
	{/if}

	{#if showStandaloneFooter}
		<TableFooterBar {total} {currentPage} {totalPages} onPageChange={handlePageChange} />
	{/if}
</div>
