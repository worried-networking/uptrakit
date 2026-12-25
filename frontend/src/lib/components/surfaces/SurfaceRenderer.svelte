<script lang="ts">
	import SurfaceActionBar from './SurfaceActionBar.svelte';
	import SurfaceForm from './SurfaceForm.svelte';
	import SurfaceInteractionButton from './SurfaceInteractionButton.svelte';
	import SurfaceKeyValue from './SurfaceKeyValue.svelte';
	import SurfaceModal from './SurfaceModal.svelte';
	import SurfaceRenderer from './SurfaceRenderer.svelte';
	import SurfaceTable from './SurfaceTable.svelte';
	import SurfaceWorkflow from './SurfaceWorkflow.svelte';
	import Button from '#lib/components/Button.svelte';
	import Callout from '#lib/components/ui/Callout.svelte';
	import EmptyState from '#lib/components/ui/EmptyState.svelte';
	import SectionCard from '#lib/components/ui/SectionCard.svelte';
	import TabStrip from '#lib/components/ui/TabStrip.svelte';
	import {
		clampSurfaceTabIndex,
		resolveInteraction,
		type SurfaceEncryptionContext
	} from '#lib/surfaces/interactions.ts';
	import type {
		DataSourceDescriptor,
		InteractionDescriptor,
		InteractionHttpMethod,
		SurfaceNode
	} from '#lib/surfaces/contract.ts';

	let {
		surfaceId,
		node,
		interactions = [],
		dataSources = [],
		targetProviderId,
		encryptionContext,
		dataBySource = {},
		baseParams = {},
		requiredContextParam,
		requiredForInteractionIds = [],
		pageBySource = {},
		onPageChange
	}: {
		surfaceId: string;
		node: SurfaceNode;
		interactions?: InteractionDescriptor[];
		dataSources?: DataSourceDescriptor[];
		targetProviderId?: string;
		encryptionContext?: SurfaceEncryptionContext;
		dataBySource?: Record<string, unknown>;
		baseParams?: Record<string, unknown>;
		requiredContextParam?: string;
		requiredForInteractionIds?: string[];
		pageBySource?: Record<string, number>;
		onPageChange?: (dataSourceId: string, page: number) => void;
	} = $props();

	let selectedTab = $state(0);
	let modalOpen = $state(false);

	const selectedTabIndex = $derived(
		node.kind === 'tabs' ? clampSurfaceTabIndex(selectedTab, (node.tabs ?? []).length) : 0
	);

	$effect(() => {
		if (node.kind !== 'tabs') return;
		const next = clampSurfaceTabIndex(selectedTab, (node.tabs ?? []).length);
		if (next !== selectedTab) {
			selectedTab = next;
		}
	});

	function findInteraction(
		interactionId: string,
		httpMethod?: InteractionHttpMethod
	): InteractionDescriptor | undefined {
		return resolveInteraction(interactions, interactionId, httpMethod);
	}

	function findDataSource(dataSourceId: string): DataSourceDescriptor | undefined {
		return dataSources.find((dataSource) => dataSource.data_source_id === dataSourceId);
	}

	function findTableDataLoadInteraction(dataSourceId: string): InteractionDescriptor | undefined {
		const dataSource = findDataSource(dataSourceId);
		if (!dataSource || dataSource.kind.kind !== 'provider_query') {
			return undefined;
		}
		return findInteraction(dataSource.kind.operation_id, 'get');
	}

	function calloutTone(level: 'info' | 'warning' | 'danger'): 'info' | 'warning' | 'danger' {
		switch (level) {
			default:
				return level;
		}
	}

	function renderUnavailableAction(message: string) {
		return {
			title: 'Action unavailable',
			message
		};
	}

	function interactionLabel(interaction: InteractionDescriptor): string {
		return typeof interaction.label === 'string' ? interaction.label.trim() : '';
	}

	function notifySurfaceReload(): void {
		if (typeof window === 'undefined') return;
		window.dispatchEvent(
			new CustomEvent('surface:reload', {
				detail: { surfaceId, targetProviderId: targetProviderId ?? null }
			})
		);
	}
</script>

{#if node.kind === 'section'}
	{#if (node.header_action_ids ?? []).length > 0}
		<SectionCard title={node.title}>
			{#snippet actions()}
				{#each node.header_action_ids ?? [] as actionId (actionId)}
					{const headerInteraction = $derived(findInteraction(actionId))}
					{#if headerInteraction}
						<SurfaceInteractionButton
							{surfaceId}
							interaction={headerInteraction}
							{interactions}
							{targetProviderId}
							{encryptionContext}
							{baseParams}
							size="sm"
							oncomplete={async () => {
								notifySurfaceReload();
							}}
						/>
					{/if}
				{/each}
			{/snippet}
			{#each node.children ?? [] as child, idx (idx)}
				<SurfaceRenderer
					{surfaceId}
					node={child}
					{interactions}
					{dataSources}
					{targetProviderId}
					{encryptionContext}
					{dataBySource}
					{baseParams}
					{requiredContextParam}
					{requiredForInteractionIds}
					{pageBySource}
					{onPageChange}
				/>
			{/each}
		</SectionCard>
	{:else}
		<div class="space-y-4">
			{#if node.title}
				<h3 class="text-subsection-title font-bold text-[var(--text-primary)]">{node.title}</h3>
			{/if}
			{#each node.children ?? [] as child, idx (idx)}
				<SurfaceRenderer
					{surfaceId}
					node={child}
					{interactions}
					{dataSources}
					{targetProviderId}
					{encryptionContext}
					{dataBySource}
					{baseParams}
					{requiredContextParam}
					{requiredForInteractionIds}
					{pageBySource}
					{onPageChange}
				/>
			{/each}
		</div>
	{/if}
{:else if node.kind === 'text_block'}
	<p class="whitespace-pre-wrap text-sm">{node.text}</p>
{:else if node.kind === 'key_value'}
	<SurfaceKeyValue data={(dataBySource[node.data_source_id] as Record<string, unknown>) ?? {}} />
{:else if node.kind === 'table'}
	<SurfaceTable
		{surfaceId}
		{node}
		dataSource={findDataSource(node.data_source_id)}
		dataLoadInteraction={findTableDataLoadInteraction(node.data_source_id)}
		{interactions}
		{targetProviderId}
		{encryptionContext}
		{baseParams}
		rows={(dataBySource[node.data_source_id] as Record<string, unknown>[]) ?? []}
		initialPage={pageBySource[node.data_source_id] ?? 1}
		{onPageChange}
	/>
{:else if node.kind === 'form'}
	{const interaction = $derived(findInteraction(node.interaction_id, node.http_method))}
	{#if interaction}
		<SurfaceForm
			{surfaceId}
			{interaction}
			{interactions}
			preLoadInteraction={interaction.form_ui?.pre_load_interaction_id
				? findInteraction(interaction.form_ui.pre_load_interaction_id, 'get')
				: undefined}
			{targetProviderId}
			{encryptionContext}
			{baseParams}
		/>
	{:else}
		{const unavailable = $derived(renderUnavailableAction('This form is not available right now.'))}
		<Callout tone="warning" title={unavailable.title} message={unavailable.message} />
	{/if}
{:else if node.kind === 'action_bar'}
	<SurfaceActionBar
		{surfaceId}
		actionIds={node.action_ids ?? []}
		{interactions}
		{targetProviderId}
		{encryptionContext}
		{baseParams}
		{requiredContextParam}
		{requiredForInteractionIds}
	/>
{:else if node.kind === 'tabs'}
	{const tabs = $derived(node.tabs ?? [])}
	{#if tabs.length === 0}
		<EmptyState title="No tabs available" />
	{:else}
		<div class="space-y-4">
			<TabStrip
				items={tabs.map((tab) => ({
					id: tab.id,
					label: tab.label
				}))}
				activeId={tabs[selectedTabIndex]?.id}
				ariaLabel="Surface tabs"
				onSelect={(tabId) => {
					const nextIndex = tabs.findIndex((tab) => tab.id === tabId);
					if (nextIndex >= 0) {
						selectedTab = nextIndex;
					}
				}}
			/>
			<SurfaceRenderer
				{surfaceId}
				node={tabs[selectedTabIndex].root}
				{interactions}
				{dataSources}
				{targetProviderId}
				{encryptionContext}
				{dataBySource}
				{baseParams}
				{requiredContextParam}
				{requiredForInteractionIds}
				{pageBySource}
				{onPageChange}
			/>
		</div>
	{/if}
{:else if node.kind === 'callout'}
	<Callout tone={calloutTone(node.level)} message={node.text} />
{:else if node.kind === 'empty_state'}
	<EmptyState title={node.title} description={node.description} />
{:else if node.kind === 'modal_trigger'}
	{const interaction = $derived(findInteraction(node.interaction_id, node.http_method))}
	{#if interaction}
		{#if interactionLabel(interaction)}
			<Button variant="secondary" type="button" data-ui="modal-trigger" onclick={() => (modalOpen = true)}>
				{interactionLabel(interaction)}
			</Button>
			<SurfaceModal
				open={modalOpen}
				title={interactionLabel(interaction)}
				onclose={() => {
					modalOpen = false;
				}}
			>
				<div class="space-y-4">
					{#each node.modal_nodes ?? [] as child, idx (idx)}
						<SurfaceRenderer
							{surfaceId}
							node={child}
							{interactions}
							{dataSources}
							{targetProviderId}
							{encryptionContext}
							{dataBySource}
							{baseParams}
							{pageBySource}
							{onPageChange}
						/>
					{/each}
				</div>
			</SurfaceModal>
		{:else}
			{const unavailable = $derived(renderUnavailableAction('This action is not available right now.'))}
			<Callout tone="warning" title={unavailable.title} message={unavailable.message} />
		{/if}
	{:else}
		{const unavailable = $derived(renderUnavailableAction('This action is not available right now.'))}
		<Callout tone="warning" title={unavailable.title} message={unavailable.message} />
	{/if}
{:else if node.kind === 'workflow_trigger'}
	{const interaction = $derived(findInteraction(node.interaction_id))}
	{#if interaction}
		<SurfaceWorkflow {surfaceId} {interaction} {interactions} {targetProviderId} {encryptionContext} {baseParams} />
	{:else}
		{const unavailable = $derived(renderUnavailableAction('This action is not available right now.'))}
		<Callout tone="warning" title={unavailable.title} message={unavailable.message} />
	{/if}
{/if}
