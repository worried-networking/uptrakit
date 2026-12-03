<script lang="ts">
	import { untrack } from 'svelte';
	import { page, type ReadonlyURL } from '$app/state';
	import { goto } from '$app/navigation';
	import { SvelteURLSearchParams } from 'svelte/reactivity';
	import { getUser } from '#lib/auth.svelte.ts';
	import SurfaceReadPanel from '#lib/components/surfaces/SurfaceReadPanel.svelte';
	import {
		getSurfaceById,
		getSurfaceReadFailed,
		getSurfaceReadLoading,
		getSurfaceReadModel,
		getSurfaceReadRequested,
		getSurfaceRegistryLoaded,
		loadSurfaceReadModels
	} from '#lib/surfaces/registry.svelte.ts';
	import { isSurfaceTabPending } from '#lib/surfaces/read-model.ts';
	import { hasActionValue, isAuthorityUnavailable } from '#lib/api/index.ts';
	import { Callout, PageShell } from '#lib/components/ui/index.ts';

	let surfaceId = $derived(page.params.id as string);
	let surface = $derived(getSurfaceById(surfaceId));
	let surfaceRead = $derived(surface ? getSurfaceReadModel(surface.surface_id) : undefined);
	let isReadRequested = $derived(surface ? getSurfaceReadRequested(surface.surface_id) : false);
	let isReadLoading = $derived(surface ? getSurfaceReadLoading(surface.surface_id) : false);
	let canViewSurface = $derived(surface ? hasActionValue(getUser(), surface.required_action) : false);
	let authorityUnavailable = $derived(isAuthorityUnavailable(getUser()));
	let isPendingSurfaceRead = $derived(
		surface
			? isSurfaceTabPending({
					activeTab: surface.surface_id,
					slotSurfaces: [surface],
					readBySurface: surfaceRead ? { [surface.surface_id]: surfaceRead } : {},
					isReadRequested,
					isReadLoading
				})
			: false
	);
	let pageTitle = $derived(surface?.label ?? 'Surface');

	const pageBySource = $derived(readPageParams(page.url));

	function readPageParams(url: URL | ReadonlyURL): Record<string, number> {
		const result: Record<string, number> = {};
		for (const [key, value] of url.searchParams) {
			if (key.startsWith('page_')) {
				const dataSourceId = key.slice(5);
				const num = parseInt(value, 10);
				if (dataSourceId && num >= 1) {
					result[dataSourceId] = num;
				}
			}
		}
		return result;
	}

	function handlePageChange(dataSourceId: string, pageNum: number): void {
		const params = new SvelteURLSearchParams(page.url.search);
		const key = `page_${dataSourceId}`;
		if (pageNum <= 1) {
			params.delete(key);
		} else {
			params.set(key, String(pageNum));
		}
		const search = params.toString();
		void goto(search ? `?${search}` : page.url.pathname, {
			replace: true,
			reset: false
		});
	}

	$effect(() => {
		if (!surface || !canViewSurface) {
			return;
		}
		if (isReadRequested || isReadLoading || (surface && getSurfaceReadFailed(surface.surface_id))) {
			return;
		}
		untrack(() => void loadSurfaceReadModels([surface.surface_id]));
	});
</script>

<svelte:head>
	<title>{pageTitle} | Uptrakit</title>
</svelte:head>

<PageShell title={pageTitle}>
	{#if !getSurfaceRegistryLoaded()}
		<p class="py-8 text-center text-[var(--text-muted)]">Loading...</p>
	{:else if surface}
		<div data-parity-region="surface.page">
			{#if !canViewSurface && authorityUnavailable}
				<Callout
					tone="warning"
					title="Authorization unavailable"
					message="Your permissions could not be resolved right now, so this surface is hidden. Reload the page to retry."
				/>
			{:else if !canViewSurface}
				<Callout tone="danger" title="Access denied" message="You do not have permission to access this surface." />
			{:else if isPendingSurfaceRead}
				<p class="py-8 text-center text-[var(--text-muted)]">Loading...</p>
			{:else}
				<SurfaceReadPanel {surface} read={surfaceRead} {pageBySource} onPageChange={handlePageChange} />
			{/if}
		</div>
	{:else if !surface}
		<Callout tone="warning" title="Surface not found" message="The requested surface is not available." />
	{/if}
</PageShell>
