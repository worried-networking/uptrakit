import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import type { SoftwareItemDetailResponse, SoftwareItemHostSummary } from '#lib/api/index.ts';
import { Actions } from '#lib/api/index.ts';
import type { SurfaceReadResponse, SurfaceResponse } from '#lib/surfaces/contract.ts';

vi.mock('#lib/api/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api/index.ts')>()),
	getSoftwareItem: vi.fn(),
	listSoftwareItems: vi.fn(),
	checkVersions: vi.fn(),
	checkVersionsHost: vi.fn(),
	triggerUpdate: vi.fn(),
	updateSoftwareItem: vi.fn(),
	deleteSoftwareItem: vi.fn(),
	unassignHost: vi.fn(),
	getUpdateHistory: vi.fn(),
	previewSoftwareItemMerge: vi.fn(),
	executeSoftwareItemMerge: vi.fn(),
	invokeSurfaceInteraction: vi.fn(() => Promise.resolve({ data: {} })),
	readSurfaceInteraction: vi.fn(() => Promise.resolve({ data: {} }))
}));

vi.mock('#lib/auth.svelte.ts', () => ({
	getUser: vi.fn(() => null)
}));

vi.mock('#lib/notifications.svelte.ts', () => ({
	showSuccess: vi.fn(),
	showError: vi.fn()
}));

vi.mock('#lib/stores/events.svelte.ts', () => ({
	subscribeToEvent: vi.fn(() => () => {})
}));

vi.mock('#lib/surfaces/registry.svelte.ts', () => ({
	getSurfaceReadModel: vi.fn(() => undefined),
	getSurfaceProviders: vi.fn(() => []),
	getSurfacesBySlot: vi.fn(() => []),
	loadSurfaceReadModels: vi.fn(() => Promise.resolve()),
	refreshSurfaceReadModel: vi.fn(() => Promise.resolve()),
	getSurfaceRegistryLoaded: vi.fn(() => true),
	getSurfaceReadRequested: vi.fn(() => false),
	getSurfaceReadLoading: vi.fn(() => false)
}));

vi.mock('#lib/interactive.ts', () => ({
	connectInteractiveSession: vi.fn(() => ({
		disconnect: vi.fn(),
		sendInput: vi.fn(),
		sendSignal: vi.fn()
	}))
}));

vi.mock('#lib/components/TerminalOutput.svelte', async () => {
	const mod = await import('#lib/test-mocks/terminal-output-mock.svelte');
	return { default: mod.default };
});

import SoftwareDetailPage from './+page.svelte';
import * as api from '#lib/api/index.ts';
import * as auth from '#lib/auth.svelte.ts';
import * as surfaceRegistry from '#lib/surfaces/registry.svelte.ts';
import { page } from '$app/state';

const adminUser = {
	id: '00000000-0000-0000-0000-000000000001',
	email: 'admin@example.com',
	first_name: 'Admin',
	last_name: 'User',
	has_pending_email_change: false,
	actions: [
		Actions.SOFTWARE_READ,
		Actions.SOFTWARE_CREATE,
		Actions.SOFTWARE_UPDATE,
		Actions.SOFTWARE_DELETE,
		Actions.CHECKS_TRIGGER,
		Actions.UPDATES_TRIGGER
	],
	authority: 'ok' as const
};

function makeHost(): SoftwareItemHostSummary {
	return {
		id: 'row-1',
		host_id: 'host-1',
		hostname: 'host-one',
		friendly_name: 'Host One',
		qualifier: null,
		installed_version: '1.0.0',
		installed_version_detected_at: '2024-01-01T00:00:00Z',
		installed_display_version: null,
		latest_version: '1.1.0',
		latest_release_metadata: null,
		update_available: true,
		active_update_history_id: null,
		last_updated_at: null,
		linked_at: '2024-01-01T00:00:00Z',
		plugins: [],
		update_category: 'unknown'
	};
}

function makeSoftwareItem(hosts: SoftwareItemHostSummary[]): SoftwareItemDetailResponse {
	return {
		id: 'software-1',
		name: 'Demo App',
		plugins: ['generic.shell'],
		featured: false,
		last_checked_at: null,
		host_count: hosts.length,
		latest_version: '1.1.0',
		update_available: true,
		created_at: '2024-01-01T00:00:00Z',
		updated_at: '2024-01-01T00:00:00Z',
		icon_url: null,
		hosts
	};
}

function makeSurface(surfaceId: string, slot: string, label: string, requiredAction?: string): SurfaceResponse {
	return {
		surface_id: surfaceId,
		label,
		priority: 100,
		slot,
		scope: 'tenant',
		targeting: 'universal',
		required_action: requiredAction,
		provider_kind: 'plugin',
		required_capabilities: [],
		root_node: {
			kind: 'key_value',
			data_source_id: `${surfaceId}.source`
		},
		provider_count: 1
	};
}

function makeRenderableRead(surface: SurfaceResponse, interactionId: string): SurfaceReadResponse {
	const dataSourceId =
		surface.root_node.kind === 'key_value' || surface.root_node.kind === 'table'
			? surface.root_node.data_source_id
			: `${surface.surface_id}.source`;

	return {
		descriptor: {
			...surface
		},
		interactions: [
			{
				interaction_id: interactionId,
				kind: 'data_load',
				label: 'Load Surface Data',
				transport: { mode: 'provider_proxied' },
				http_method: 'get'
			}
		],
		data_sources: [
			{
				data_source_id: dataSourceId,
				kind: { kind: 'provider_query', operation_id: interactionId },
				result_schema: 'object',
				refresh_policy: { type: 'manual' }
			}
		]
	};
}

describe('Software Detail shared-surface slots', () => {
	beforeEach(() => {
		page.params.id = 'software-1';
		vi.mocked(auth.getUser).mockReturnValue(adminUser);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('loads software-item tab surfaces and passes software_item_id to panel reads', async () => {
		const item = makeSoftwareItem([makeHost()]);
		const softwareItemTabSurface = makeSurface(
			'software.item.tab.surface',
			'software_item.tabs',
			'Software Item Diagnostics',
			Actions.SOFTWARE_READ
		);
		const hostContextSurface = makeSurface(
			'software.item.host.context.surface',
			'software_item.host_context_menu',
			'Host Context Action',
			Actions.SOFTWARE_UPDATE
		);
		const reads = new Map<string, SurfaceReadResponse>([
			[softwareItemTabSurface.surface_id, makeRenderableRead(softwareItemTabSurface, 'load_software_item_tab')],
			[hostContextSurface.surface_id, makeRenderableRead(hostContextSurface, 'load_host_context')]
		]);

		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);
		vi.mocked(surfaceRegistry.getSurfacesBySlot).mockImplementation((slot: string) => {
			if (slot === 'software_item.tabs') return [softwareItemTabSurface];
			if (slot === 'software_item.host_context_menu') return [hostContextSurface];
			return [];
		});
		vi.mocked(surfaceRegistry.getSurfaceReadModel).mockImplementation((surfaceId: string) => reads.get(surfaceId));

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		// Tab button is visible before clicking
		const tabBtn = screen.getByRole('tab', { name: 'Software Item Diagnostics' });
		expect(tabBtn).toBeInTheDocument();
		expect(vi.mocked(surfaceRegistry.loadSurfaceReadModels)).toHaveBeenCalledWith(['software.item.tab.surface']);

		// Click the tab — panel mounts, preload fires
		await fireEvent.click(tabBtn);
		await waitFor(() =>
			expect(vi.mocked(api.readSurfaceInteraction)).toHaveBeenCalledWith({
				path: { surface_id: 'software.item.tab.surface', interaction_id: 'load_software_item_tab' },
				query: {
					target_provider_id: undefined,
					timeout_seconds: undefined,
					software_item_id: 'software-1'
				}
			})
		);
	});

	it('defaults to Overview tab and shows hosts table', async () => {
		const item = makeSoftwareItem([makeHost()]);
		const softwareItemTabSurface = makeSurface(
			'software.item.tab.surface',
			'software_item.tabs',
			'Software Item Diagnostics',
			Actions.SOFTWARE_READ
		);
		const reads = new Map<string, SurfaceReadResponse>([
			[softwareItemTabSurface.surface_id, makeRenderableRead(softwareItemTabSurface, 'load_software_item_tab')]
		]);

		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);
		vi.mocked(surfaceRegistry.getSurfacesBySlot).mockImplementation((slot: string) => {
			if (slot === 'software_item.tabs') return [softwareItemTabSurface];
			return [];
		});
		vi.mocked(surfaceRegistry.getSurfaceReadModel).mockImplementation((surfaceId: string) => reads.get(surfaceId));

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		// Overview tab is active by default — hosts table visible, surface panel not mounted
		expect(screen.getByRole('tab', { name: 'Overview' })).toBeInTheDocument();
		expect(screen.getByRole('tab', { name: 'Software Item Diagnostics' })).toBeInTheDocument();
		// DataTable renders a columnheader for Hostname in the Overview tab
		expect(screen.getByRole('columnheader', { name: 'Hostname' })).toBeInTheDocument();
		// Surface interaction has not been called (panel not mounted)
		expect(vi.mocked(api.readSurfaceInteraction)).not.toHaveBeenCalled();
	});

	it('renders flat layout when no surfaces are registered', async () => {
		const item = makeSoftwareItem([makeHost()]);
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);
		vi.mocked(surfaceRegistry.getSurfacesBySlot).mockReturnValue([]);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		// No tablist — flat layout
		expect(screen.queryByRole('tablist')).not.toBeInTheDocument();
		// Hosts table still present
		expect(screen.getByRole('columnheader', { name: 'Hostname' })).toBeInTheDocument();
	});

	it('keeps host-context menu surface behavior active', async () => {
		const item = makeSoftwareItem([makeHost()]);
		const softwareItemTabSurface = makeSurface(
			'software.item.tab.surface',
			'software_item.tabs',
			'Software Item Diagnostics',
			Actions.SOFTWARE_READ
		);
		const hostContextSurface = makeSurface(
			'software.item.host.context.surface',
			'software_item.host_context_menu',
			'Run Host Action',
			Actions.SOFTWARE_UPDATE
		);
		const reads = new Map<string, SurfaceReadResponse>([
			[softwareItemTabSurface.surface_id, makeRenderableRead(softwareItemTabSurface, 'load_software_item_tab')],
			[hostContextSurface.surface_id, makeRenderableRead(hostContextSurface, 'load_host_context')]
		]);

		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		vi.mocked(surfaceRegistry.getSurfacesBySlot).mockImplementation((slot: string) => {
			if (slot === 'software_item.tabs') {
				return [softwareItemTabSurface];
			}
			if (slot === 'software_item.host_context_menu') {
				return [hostContextSurface];
			}
			return [];
		});
		vi.mocked(surfaceRegistry.getSurfaceReadModel).mockImplementation((surfaceId: string) => reads.get(surfaceId));

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		await fireEvent.click(screen.getByRole('button', { name: 'Actions for host-one' }));
		await waitFor(() => expect(screen.getByRole('menuitem', { name: 'Run Host Action' })).toBeInTheDocument());

		expect(screen.getByRole('menuitem', { name: 'Configure Plugins' })).toHaveAttribute('data-ui', 'context-menu-item');
		expect(screen.getByRole('menuitem', { name: 'Run Host Action' })).toHaveAttribute('data-ui', 'context-menu-item');

		vi.mocked(api.readSurfaceInteraction).mockClear();
		await fireEvent.click(screen.getByRole('menuitem', { name: 'Run Host Action' }));

		await waitFor(() => expect(screen.getByRole('heading', { name: /Run Host Action/ })).toBeInTheDocument());
		await waitFor(() =>
			expect(vi.mocked(api.readSurfaceInteraction)).toHaveBeenCalledWith({
				path: { surface_id: 'software.item.host.context.surface', interaction_id: 'load_host_context' },
				query: {
					target_provider_id: undefined,
					timeout_seconds: undefined,
					software_item_id: 'software-1',
					host_id: 'host-1'
				}
			})
		);
	});
});

describe('Software Detail host status badge', () => {
	beforeEach(() => {
		page.params.id = 'software-1';
		vi.mocked(auth.getUser).mockReturnValue(adminUser);
		vi.mocked(surfaceRegistry.getSurfacesBySlot).mockReturnValue([]);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('falls back to item-level latest with softened wording when host.latest_version is null', async () => {
		// router.286.su scenario: host.latest_version not yet populated by per-host
		// fetch_releases, item.latest_version is the cross-host max. Status must
		// match what the LATEST VERSION column displays — no contradiction.
		const host: SoftwareItemHostSummary = {
			...makeHost(),
			installed_version: '7.22.1',
			latest_version: null,
			update_available: false
		};
		const item = makeSoftwareItem([host]);
		item.latest_version = '7.22.2';
		item.update_available = false;

		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		const badge = await screen.findByText('Update may be available');
		expect(badge).toHaveAttribute('data-ui', 'status-badge');
		expect(badge).toHaveAttribute('data-tone', 'warning');
		expect(screen.queryByText('Unknown latest')).not.toBeInTheDocument();
	});

	it('shows Up-to-date when host.latest_version is null but installed matches item-level fallback', async () => {
		const host: SoftwareItemHostSummary = {
			...makeHost(),
			installed_version: '7.22.2',
			latest_version: null,
			update_available: false
		};
		const item = makeSoftwareItem([host]);
		item.latest_version = '7.22.2';
		item.update_available = false;

		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		const badge = await screen.findByText('Up-to-date');
		expect(badge).toHaveAttribute('data-ui', 'status-badge');
		expect(badge).toHaveAttribute('data-tone', 'success');
	});

	it('shows Unknown latest when neither host nor item has latest_version', async () => {
		const host: SoftwareItemHostSummary = {
			...makeHost(),
			installed_version: '1.0.0',
			latest_version: null,
			update_available: false
		};
		const item = makeSoftwareItem([host]);
		item.latest_version = null;
		item.update_available = false;

		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: item } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		const badge = await screen.findByText('Unknown latest');
		expect(badge).toHaveAttribute('data-ui', 'status-badge');
		expect(badge).toHaveAttribute('data-tone', 'neutral');
	});
});
