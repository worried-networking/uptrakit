<script lang="ts">
	import Modal from '#lib/components/Modal.svelte';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import Button from '#lib/components/Button.svelte';
	import { Input } from '#lib/components/forms/index.ts';
	import { StatusBadge } from '#lib/components/ui/index.ts';
	import { showError } from '#lib/notifications.svelte.ts';
	import type {
		MergeSoftwareItemSummary,
		MergeSoftwareItemsExecuteRequest,
		MergeSoftwareItemsExecuteResponse,
		MergeSoftwareItemsPreviewRequest,
		MergeSoftwareItemsPreviewResponse
	} from '#lib/api/index.ts';

	type PreviewMergeFn = (request: MergeSoftwareItemsPreviewRequest) => Promise<MergeSoftwareItemsPreviewResponse>;
	type ExecuteMergeFn = (request: MergeSoftwareItemsExecuteRequest) => Promise<MergeSoftwareItemsExecuteResponse>;
	type SearchCandidatesFn = (query: string) => Promise<MergeSoftwareItemSummary[]>;

	let {
		candidates,
		seedItemId = null,
		searchCandidates = null,
		initialSearchQuery = '',
		onclose,
		onsuccess,
		previewMerge,
		executeMerge
	}: {
		candidates: MergeSoftwareItemSummary[];
		seedItemId?: string | null;
		searchCandidates?: SearchCandidatesFn | null;
		initialSearchQuery?: string;
		onclose: () => void;
		onsuccess: (result: MergeSoftwareItemsExecuteResponse) => void | Promise<void>;
		previewMerge: PreviewMergeFn;
		executeMerge: ExecuteMergeFn;
	} = $props();

	let step: 1 | 2 = $state(1);
	let loading = $state(false);
	let preview = $state<MergeSoftwareItemsPreviewResponse | null>(null);
	let previewSurvivorId = $state<string | null>(null);
	let survivorId = $state('');
	let selectedCandidates = $state<MergeSoftwareItemSummary[]>([]);
	let searchQuery = $state('');
	let searchResults = $state<MergeSoftwareItemSummary[]>([]);
	let searchLoading = $state(false);
	let showMergeConfirm = $state(false);
	let candidateResetVersion = $state(0);
	let lastCandidateResetKey = '';
	let searchRequestVersion = 0;

	const candidateIds = $derived(selectedCandidates.map((candidate) => candidate.id));
	const selectedCandidateIdSet = $derived(new Set(candidateIds));
	const availableSearchResults = $derived(
		searchResults.filter((candidate) => !selectedCandidateIdSet.has(candidate.id))
	);
	const candidateResetKey = $derived(
		`${seedItemId ?? ''}:${initialSearchQuery}:${candidates.map((candidate) => candidate.id).join(',')}`
	);

	$effect(() => {
		const nextCandidateResetKey = candidateResetKey;
		if (nextCandidateResetKey === lastCandidateResetKey) return;

		lastCandidateResetKey = nextCandidateResetKey;
		const nextCandidates = [...candidates];
		const defaultSurvivorId =
			(seedItemId && nextCandidates.some((candidate) => candidate.id === seedItemId)
				? seedItemId
				: nextCandidates[0]?.id) ?? '';

		candidateResetVersion += 1;
		step = 1;
		loading = false;
		preview = null;
		previewSurvivorId = null;
		selectedCandidates = nextCandidates;
		survivorId = defaultSurvivorId;
		searchQuery = initialSearchQuery.trim();
		searchResults = [];
		searchLoading = false;
		showMergeConfirm = false;

		if (searchCandidates && initialSearchQuery.trim()) {
			void runSearch();
		}
	});

	function pluginSummary(candidate: MergeSoftwareItemSummary): string {
		return candidate.plugins.join(', ') || '\u2014';
	}

	async function runSearch() {
		if (!searchCandidates || loading) return;

		const query = searchQuery.trim();
		const resetVersion = candidateResetVersion;
		const requestVersion = ++searchRequestVersion;

		searchLoading = true;
		try {
			const nextResults = await searchCandidates(query);
			if (resetVersion !== candidateResetVersion || requestVersion !== searchRequestVersion) return;
			searchResults = nextResults;
		} catch (error) {
			if (resetVersion === candidateResetVersion && requestVersion === searchRequestVersion) {
				showError(error instanceof Error ? error.message : 'Failed to search software items');
				searchResults = [];
			}
		} finally {
			if (resetVersion === candidateResetVersion && requestVersion === searchRequestVersion) {
				searchLoading = false;
			}
		}
	}

	function addCandidate(candidate: MergeSoftwareItemSummary) {
		if (loading || selectedCandidateIdSet.has(candidate.id)) return;
		selectedCandidates = [...selectedCandidates, candidate];
		if (!survivorId) {
			survivorId = candidate.id;
		}
	}

	function removeCandidate(candidateId: string) {
		if (loading || candidateId === seedItemId) return;
		const nextCandidates = selectedCandidates.filter((candidate) => candidate.id !== candidateId);
		selectedCandidates = nextCandidates;
		if (survivorId === candidateId) {
			survivorId = nextCandidates[0]?.id ?? '';
		}
	}

	async function goToPreview() {
		if (loading) return;
		if (selectedCandidates.length < 2) {
			showError('Choose at least two software items to merge before continuing.');
			return;
		}
		if (!survivorId) {
			showError('Choose which software item to keep before continuing.');
			return;
		}
		if (!selectedCandidateIdSet.has(survivorId)) {
			showError('The survivor must stay within the selected candidate set.');
			return;
		}

		const requestedSurvivorId = survivorId;
		const resetVersion = candidateResetVersion;
		loading = true;
		try {
			const nextPreview = await previewMerge({
				candidate_ids: candidateIds,
				survivor_id: requestedSurvivorId,
				...(seedItemId ? { seed_item_id: seedItemId } : {})
			});
			if (resetVersion !== candidateResetVersion) return;
			preview = nextPreview;
			previewSurvivorId = requestedSurvivorId;
			step = 2;
		} catch (error) {
			if (resetVersion === candidateResetVersion) {
				showError(error instanceof Error ? error.message : 'Failed to preview software item merge');
			}
		} finally {
			if (resetVersion === candidateResetVersion) {
				loading = false;
			}
		}
	}

	async function merge() {
		if (loading) return;
		showMergeConfirm = false;

		const executeSurvivorId = previewSurvivorId ?? survivorId;
		const resetVersion = candidateResetVersion;
		loading = true;
		try {
			const result = await executeMerge({
				candidate_ids: candidateIds,
				survivor_id: executeSurvivorId
			});
			if (resetVersion !== candidateResetVersion) return;
			await onsuccess(result);
		} catch (error) {
			if (resetVersion === candidateResetVersion) {
				showError(error instanceof Error ? error.message : 'Failed to merge software items');
			}
		} finally {
			if (resetVersion === candidateResetVersion) {
				loading = false;
			}
		}
	}

	function requestMerge() {
		if (loading) return;
		showMergeConfirm = true;
	}
</script>

<Modal title="Merge Software Items" maxWidth="max-w-3xl" {onclose}>
	<div
		aria-label="Merge wizard steps"
		role="group"
		data-ui="software-merge-workflow"
		class="mb-6 flex items-center gap-2"
	>
		<div class="flex items-center gap-2">
			<div
				class="flex h-7 w-7 items-center justify-center rounded-full text-xs font-bold {step === 1
					? 'bg-[var(--accent)] text-[var(--text-inverted)]'
					: 'bg-[var(--bg-raised)] text-[var(--text-muted)]'}"
			>
				1
			</div>
			<span class="text-sm {step === 1 ? 'font-semibold' : 'text-[var(--text-muted)]'}">Choose survivor</span>
		</div>
		<div class="h-px w-8 bg-[var(--border-subtle)]"></div>
		<div class="flex items-center gap-2">
			<div
				class="flex h-7 w-7 items-center justify-center rounded-full text-xs font-bold {step === 2
					? 'bg-[var(--accent)] text-[var(--text-inverted)]'
					: 'bg-[var(--bg-raised)] text-[var(--text-muted)]'}"
			>
				2
			</div>
			<span class="text-sm {step === 2 ? 'font-semibold' : 'text-[var(--text-muted)]'}">Review preview</span>
		</div>
	</div>

	{#if step === 1}
		<div class="space-y-4">
			<div class="space-y-1">
				<h4 class="text-subsection-title font-bold text-[var(--text-primary)]">Choose the software item to keep</h4>
				<p class="text-sm text-[var(--text-muted)]">
					Adjust the candidate set if needed, then choose the survivor and preview which links will move and which
					duplicates will be skipped.
				</p>
			</div>

			{#if searchCandidates}
				<section class="space-y-3">
					<div class="space-y-1">
						<h5 class="font-semibold">Add candidates from this tenant</h5>
						<p class="text-sm text-[var(--text-muted)]">
							Search across all software items in the tenant and add the ones that belong in this merge. Edit the query
							or leave it blank to browse the tenant list.
						</p>
					</div>

					<div class="flex flex-wrap items-end gap-2">
						<label class="label flex-1">
							<span>Search software items</span>
							<Input
								id="software-merge-search"
								type="search"
								bind:value={searchQuery}
								placeholder="Search software items"
								aria-label="Search software items"
								disabled={loading}
								onkeydown={(event: KeyboardEvent) => {
									if (event.key !== 'Enter') return;
									event.preventDefault();
									void runSearch();
								}}
							/>
						</label>
						<Button variant="ghost" type="button" disabled={loading} onclick={runSearch}>Search</Button>
					</div>

					<div class="bg-[var(--bg-surface)] rounded-card border border-[var(--border-subtle)] p-4">
						{#if searchLoading}
							<p class="text-sm text-[var(--text-muted)]">Searching...</p>
						{:else if searchResults.length === 0}
							<p class="text-sm text-[var(--text-muted)]">Run a tenant-wide search to find more candidates.</p>
						{:else if availableSearchResults.length === 0}
							<p class="text-sm text-[var(--text-muted)]">No additional software items match this search.</p>
						{:else}
							<ul class="space-y-2 text-sm">
								{#each availableSearchResults as candidate (candidate.id)}
									<li class="flex items-start justify-between gap-3">
										<div class="min-w-0 flex-1">
											<p class="font-medium">{candidate.name}</p>
											<p class="text-[var(--text-muted)]">
												{candidate.host_count} host(s) · {pluginSummary(candidate)}
											</p>
										</div>
										<Button
											variant="ghost"
											size="sm"
											type="button"
											disabled={loading}
											ariaLabel={`Add ${candidate.name}`}
											onclick={() => addCandidate(candidate)}
										>
											Add
										</Button>
									</li>
								{/each}
							</ul>
						{/if}
					</div>
				</section>
			{/if}

			<div class="space-y-3">
				{#each selectedCandidates as candidate (candidate.id)}
					<div
						class="bg-[var(--bg-surface)] rounded-card border border-[var(--border-subtle)] flex items-start gap-3 p-4"
					>
						<input
							type="radio"
							class="radio mt-1"
							name="survivor"
							value={candidate.id}
							bind:group={survivorId}
							disabled={loading}
							aria-label={`Keep ${candidate.name}`}
						/>
						<div class="min-w-0 flex-1">
							<div class="flex flex-wrap items-center gap-2">
								<h5 class="font-semibold">{candidate.name}</h5>
								<StatusBadge tone="info" label="{candidate.host_count} host(s)" />
								{#if candidate.id === seedItemId}
									<StatusBadge tone="info" label="Seed item" />
								{/if}
							</div>
							<p class="mt-1 text-sm text-[var(--text-muted)]">Plugins: {pluginSummary(candidate)}</p>
						</div>
						{#if candidate.id !== seedItemId}
							<Button
								variant="ghost"
								size="sm"
								type="button"
								disabled={loading}
								ariaLabel={`Remove ${candidate.name}`}
								onclick={() => removeCandidate(candidate.id)}
							>
								Remove
							</Button>
						{/if}
					</div>
				{/each}
			</div>

			<p class="text-sm text-[var(--text-muted)]">
				{selectedCandidates.length} candidate(s) selected. You need at least 2 to continue.
			</p>
		</div>
	{:else if preview}
		<div class="space-y-5">
			<div class="bg-[rgba(var(--accent-rgb),0.08)] rounded-card border border-[rgba(var(--accent-rgb),0.15)] p-4">
				<p class="text-sm text-[var(--text-primary)]">
					Preview prepared for {preview.candidate_count} candidate(s). {preview.moved_link_count} link(s) will move and {preview.skipped_duplicate_link_count}
					duplicate link(s) are already present on the survivor.
				</p>
			</div>

			<section class="space-y-2">
				<h4 class="text-subsection-title font-bold text-[var(--text-primary)]">Keep</h4>
				<div class="bg-[var(--bg-surface)] rounded-card border border-[var(--border-subtle)] p-4">
					<div class="flex flex-wrap items-center gap-2">
						<h5 class="font-semibold">{preview.survivor.name}</h5>
						<StatusBadge tone="info" label="Survivor" />
					</div>
					<p class="mt-1 text-sm text-[var(--text-muted)]">{preview.survivor.host_count} host(s)</p>
				</div>
			</section>

			<section class="space-y-2">
				<h4 class="text-subsection-title font-bold text-[var(--text-primary)]">Delete</h4>
				<div class="space-y-2">
					{#each preview.losers as loser (loser.id)}
						<div class="bg-[var(--bg-surface)] rounded-card border border-[var(--border-subtle)] p-4">
							<div class="flex flex-wrap items-center gap-2">
								<h5 class="font-semibold">{loser.name}</h5>
								<StatusBadge tone="danger" label="Merged away" />
							</div>
							<p class="mt-1 text-sm text-[var(--text-muted)]">{loser.host_count} host(s)</p>
						</div>
					{/each}
				</div>
			</section>

			<section class="space-y-2">
				<h4 class="text-subsection-title font-bold text-[var(--text-primary)]">Moved links</h4>
				<div class="bg-[var(--bg-surface)] rounded-card border border-[var(--border-subtle)] p-4">
					{#if preview.moved_links.length > 0}
						<ul class="space-y-2 text-sm">
							{#each preview.moved_links as link (link.id)}
								<li>
									<span class="font-medium">{link.friendly_name}</span>
									<span class="text-[var(--text-muted)]">
										({link.hostname}){link.qualifier ? ` - ${link.qualifier}` : ''}
									</span>
								</li>
							{/each}
						</ul>
					{:else}
						<p class="text-sm text-[var(--text-muted)]">No host links will move.</p>
					{/if}
				</div>
			</section>

			<section class="space-y-2">
				<h4 class="text-subsection-title font-bold text-[var(--text-primary)]">Already present</h4>
				<div class="bg-[var(--bg-surface)] rounded-card border border-[var(--border-subtle)] p-4">
					{#if preview.skipped_duplicate_links.length > 0}
						<ul class="space-y-2 text-sm">
							{#each preview.skipped_duplicate_links as link (link.id)}
								<li>
									<span class="font-medium">{link.friendly_name}</span>
									<span class="text-[var(--text-muted)]">
										({link.hostname}){link.qualifier ? ` - ${link.qualifier}` : ''}
									</span>
								</li>
							{/each}
						</ul>
					{:else}
						<p class="text-sm text-[var(--text-muted)]">No duplicate host links are already present.</p>
					{/if}
				</div>
			</section>
		</div>
	{/if}

	{#snippet footer()}
		<Button variant="ghost" onclick={onclose}>Cancel</Button>
		{#if step === 2}
			<Button
				variant="secondary"
				onclick={() => {
					showMergeConfirm = false;
					step = 1;
				}}
				disabled={loading}
			>
				Back
			</Button>
		{/if}
		{#if step === 1}
			<Button variant="primary" {loading} onclick={goToPreview}>Next</Button>
		{:else}
			<Button variant="primary" {loading} onclick={requestMerge}>Merge</Button>
		{/if}
	{/snippet}
</Modal>

{#if showMergeConfirm}
	<ConfirmDialog
		title="Confirm Merge"
		messagePrefix="Merge these software items into "
		entityName={preview?.survivor.name ??
			selectedCandidates.find((candidate) => candidate.id === (previewSurvivorId ?? survivorId))?.name ??
			'the selected survivor'}
		confirmLabel="Merge Items"
		warnings={['This action merges away the non-survivor software items.']}
		onconfirm={() => void merge()}
		oncancel={() => {
			showMergeConfirm = false;
		}}
	/>
{/if}
