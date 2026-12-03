import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import type { SoftwareItemDetailResponse, SoftwareItemHostSummary } from '#lib/api/index.ts';
import { Actions } from '#lib/api/index.ts';
import { ApiError } from '#lib/api/index.ts';

const interactiveMocks = vi.hoisted(() => ({
	disconnect: vi.fn(),
	sendInput: vi.fn(),
	sendSignal: vi.fn()
}));

vi.mock('#lib/api/index.ts', async (importOriginal) => {
	const actual = await importOriginal<typeof import('#lib/api/index.ts')>();
	return {
		...actual,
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
		ApiError: actual.ApiError
	};
});

vi.mock('#lib/auth.svelte.ts', () => ({
	getUser: vi.fn(() => null)
}));

vi.mock('#lib/notifications.svelte.ts', () => ({
	showSuccess: vi.fn(),
	showError: vi.fn()
}));

const eventMocks = vi.hoisted(() => {
	const callbacks: Record<string, (data: Record<string, unknown>) => void> = {};
	return {
		subscribeToEvent: vi.fn((eventType: string, callback: (data: Record<string, unknown>) => void) => {
			callbacks[eventType] = callback;
			return () => {
				delete callbacks[eventType];
			};
		}),
		fireEvent: (eventType: string, data: Record<string, unknown>) => {
			if (callbacks[eventType]) {
				callbacks[eventType](data);
			}
		},
		callbacks
	};
});

vi.mock('#lib/stores/events.svelte.ts', () => ({
	subscribeToEvent: eventMocks.subscribeToEvent
}));

vi.mock('#lib/surfaces/registry.svelte.ts', () => ({
	getSurfaceReadModel: vi.fn(() => undefined),
	getSurfacesBySlot: vi.fn(() => []),
	loadSurfaceReadModels: vi.fn(() => Promise.resolve()),
	refreshSurfaceReadModel: vi.fn(() => Promise.resolve()),
	getSurfaceRegistryLoaded: vi.fn(() => true),
	getSurfaceReadRequested: vi.fn(() => false),
	getSurfaceReadLoading: vi.fn(() => false)
}));

vi.mock('#lib/interactive.ts', () => ({
	connectInteractiveSession: vi.fn(() => interactiveMocks)
}));

import SoftwareDetailPage from './+page.svelte';
import * as api from '#lib/api/index.ts';
import * as auth from '#lib/auth.svelte.ts';
import * as notifications from '#lib/notifications.svelte.ts';
import * as interactive from '#lib/interactive.ts';
import { page } from '$app/state';
import { AdminEventType } from '#lib/sse.ts';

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

const viewOnlyUser = {
	...adminUser,
	actions: [Actions.SOFTWARE_READ]
};

function makeHost({
	id,
	hostId,
	hostname,
	latestVersion = '1.1.0'
}: {
	id: string;
	hostId: string;
	hostname: string;
	latestVersion?: string;
}): SoftwareItemHostSummary {
	return {
		id,
		host_id: hostId,
		hostname,
		friendly_name: hostname,
		qualifier: null,
		installed_version: '1.0.0',
		installed_version_detected_at: '2024-01-01T00:00:00Z',
		installed_display_version: null,
		latest_version: latestVersion,
		latest_release_metadata: null,
		update_available: true,
		active_update_history_id: null,
		active_update_status: null,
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

describe('Software Detail Update Triggers', () => {
	beforeAll(() => {
		class ResizeObserverMock {
			observe = vi.fn();
			disconnect = vi.fn();
		}
		vi.stubGlobal('ResizeObserver', ResizeObserverMock);
		vi.stubGlobal(
			'matchMedia',
			vi.fn(() => ({
				matches: false,
				media: '',
				onchange: null,
				addEventListener: vi.fn(),
				removeEventListener: vi.fn(),
				addListener: vi.fn(),
				removeListener: vi.fn(),
				dispatchEvent: vi.fn(() => false)
			}))
		);
	});

	beforeEach(() => {
		page.params.id = 'software-1';
		vi.mocked(auth.getUser).mockReturnValue(adminUser);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	afterAll(() => {
		vi.unstubAllGlobals();
	});

	it('shows error and avoids live modal when single-host trigger returns failed', async () => {
		const host = makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' });
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);
		vi.mocked(api.triggerUpdate).mockResolvedValue({
			data: { update_history_id: 'uh-failed', status: 'failed' }
		} as unknown as Awaited<ReturnType<typeof api.triggerUpdate>>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		const updateBadge = screen.getByRole('button', { name: 'Update' });
		expect(updateBadge).toHaveAttribute('data-ui', 'action-badge');
		expect(updateBadge).toHaveAttribute('data-variant', 'navigation');
		await fireEvent.click(updateBadge);
		await waitFor(() => expect(screen.getByText('Confirm Update')).toBeInTheDocument());
		await fireEvent.click(screen.getByRole('button', { name: 'Trigger Update' }));

		await waitFor(() => {
			expect(api.triggerUpdate).toHaveBeenCalledWith({
				path: { id: 'software-1', host_id: 'host-1' },
				body: { to_version: '1.1.0' }
			});
		});
		expect(notifications.showError).toHaveBeenCalled();
		expect(notifications.showSuccess).not.toHaveBeenCalled();
		expect(interactive.connectInteractiveSession).not.toHaveBeenCalled();
		expect(screen.queryByText('Confirm Update')).not.toBeInTheDocument();
		expect(screen.queryByText('Update Output')).not.toBeInTheDocument();
	});

	it('does not count failed trigger responses as successful in update-all flow', async () => {
		const hostOne = makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' });
		const hostTwo = makeHost({ id: 'row-2', hostId: 'host-2', hostname: 'host-two' });
		vi.mocked(api.getSoftwareItem).mockResolvedValue({
			data: makeSoftwareItem([hostOne, hostTwo])
		} as unknown as Awaited<ReturnType<typeof api.getSoftwareItem>>);
		vi.mocked(api.triggerUpdate).mockImplementation((async (req: Parameters<typeof api.triggerUpdate>[0]) => {
			if (req?.path.host_id === 'host-2') {
				return { data: { update_history_id: 'uh-host-2', status: 'failed' } };
			}
			return { data: { update_history_id: 'uh-host-1', status: 'pending' } };
		}) as unknown as typeof api.triggerUpdate);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		await fireEvent.click(screen.getByRole('button', { name: 'Update All' }));
		await waitFor(() => expect(screen.getByRole('button', { name: 'Update 2 host(s)' })).toBeInTheDocument());
		await fireEvent.click(screen.getByRole('button', { name: 'Update 2 host(s)' }));

		await waitFor(() => expect(api.triggerUpdate).toHaveBeenCalledTimes(2));
		expect(notifications.showSuccess).toHaveBeenCalledWith('Update triggered for 1 host(s).');
		expect(notifications.showError).toHaveBeenCalledWith('Failed to trigger update for 1 host(s).');
	});

	it('hides update triggers for users without trigger_updates permission', async () => {
		const host = makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' });
		vi.mocked(auth.getUser).mockReturnValue(viewOnlyUser);
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		expect(screen.queryByRole('button', { name: 'Update All' })).not.toBeInTheDocument();
		expect(screen.queryByRole('button', { name: 'Update' })).not.toBeInTheDocument();
	});

	it('Confirm Update modal Trigger Update renders primary loading during submit', async () => {
		const host = makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' });
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);
		vi.mocked(api.triggerUpdate).mockReturnValue(
			new Promise(() => {}) as unknown as ReturnType<typeof api.triggerUpdate>
		);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		await waitFor(() => expect(screen.getByText('Confirm Update')).toBeInTheDocument());

		const triggerBtn = screen.getByRole('button', { name: 'Trigger Update' });
		expect(triggerBtn).not.toHaveAttribute('aria-busy');
		await fireEvent.click(triggerBtn);
		await waitFor(() => expect(triggerBtn).toHaveAttribute('aria-busy', 'true'));
	});

	it('Delete header button renders danger variant', async () => {
		const host = makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' });
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Demo App' })).toBeInTheDocument());

		const deleteBtn = screen.getByRole('button', { name: 'Delete' });
		expect(deleteBtn.className).toContain('var(--color-danger-bg)');
	});
});

describe('active status badge rendering on detail page', () => {
	beforeAll(() => {
		class ResizeObserverMock {
			observe = vi.fn();
			disconnect = vi.fn();
		}
		vi.stubGlobal('ResizeObserver', ResizeObserverMock);
		vi.stubGlobal(
			'matchMedia',
			vi.fn(() => ({
				matches: false,
				media: '',
				onchange: null,
				addEventListener: vi.fn(),
				removeEventListener: vi.fn(),
				addListener: vi.fn(),
				removeListener: vi.fn(),
				dispatchEvent: vi.fn(() => false)
			}))
		);
	});

	beforeEach(() => {
		page.params.id = 'software-1';
		vi.mocked(auth.getUser).mockReturnValue(adminUser);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	afterAll(() => {
		vi.unstubAllGlobals();
	});

	it('shows "Queued" StatusBadge (not "Update") when host active_update_status is queued', async () => {
		const host: SoftwareItemHostSummary = {
			...makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' }),
			update_available: true,
			active_update_history_id: 'hist-abc',
			active_update_status: 'queued'
		};
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(api.getSoftwareItem).toHaveBeenCalled());

		await waitFor(() => expect(screen.queryByText('Queued')).toBeInTheDocument());
		expect(screen.queryByText('Update')).not.toBeInTheDocument();
	});

	it('shows "In Progress" ActionBadge when active_update_status is in_progress', async () => {
		const host: SoftwareItemHostSummary = {
			...makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' }),
			active_update_history_id: 'hist-abc',
			active_update_status: 'in_progress'
		};
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(api.getSoftwareItem).toHaveBeenCalled());

		await waitFor(() => expect(screen.queryByText('In Progress')).toBeInTheDocument());
		expect(screen.getByRole('button', { name: /in progress/i })).toBeInTheDocument();
	});

	it('shows 409-specific toast in single-host executeUpdate', async () => {
		const host = makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' });
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);
		vi.mocked(api.triggerUpdate).mockRejectedValue(
			new ApiError('Update already active', 409, 'trigger_update.update_already_active')
		);

		render(SoftwareDetailPage);
		await waitFor(() => expect(api.getSoftwareItem).toHaveBeenCalled());

		const updateBadge = await screen.findByRole('button', { name: 'Update' });
		await fireEvent.click(updateBadge);

		const confirmBtn = await screen.findByRole('button', { name: 'Trigger Update' });
		await fireEvent.click(confirmBtn);

		await waitFor(() =>
			expect(vi.mocked(notifications.showError)).toHaveBeenCalledWith('An update is already active for this host')
		);
	});
});

describe('SSE in-place updates on detail page', () => {
	beforeAll(() => {
		class ResizeObserverMock {
			observe = vi.fn();
			disconnect = vi.fn();
		}
		vi.stubGlobal('ResizeObserver', ResizeObserverMock);
		vi.stubGlobal(
			'matchMedia',
			vi.fn(() => ({
				matches: false,
				media: '',
				onchange: null,
				addEventListener: vi.fn(),
				removeEventListener: vi.fn(),
				addListener: vi.fn(),
				removeListener: vi.fn(),
				dispatchEvent: vi.fn(() => false)
			}))
		);
	});

	beforeEach(() => {
		page.params.id = 'software-1';
		vi.mocked(auth.getUser).mockReturnValue(adminUser);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	afterAll(() => {
		vi.unstubAllGlobals();
	});

	it('UpdateTriggered SSE sets active_update_history_id and shows Pending badge', async () => {
		const host: SoftwareItemHostSummary = {
			...makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' }),
			update_available: true,
			latest_version: '2.0.0',
			active_update_history_id: null,
			active_update_status: null
		};
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(api.getSoftwareItem).toHaveBeenCalled());

		// Initially shows Update button
		await screen.findByRole('button', { name: 'Update' });

		// Fire UpdateTriggered SSE event
		eventMocks.fireEvent(AdminEventType.UpdateTriggered, {
			software_item_id: 'software-1',
			host_id: 'host-1',
			update_history_id: 'hist-123',
			status: 'pending'
		});

		// Should now show Pending badge without a page reload
		await waitFor(() => expect(screen.queryByText('Pending')).toBeInTheDocument());
		expect(screen.queryByRole('button', { name: 'Update' })).not.toBeInTheDocument();
	});

	it('UpdateStarted SSE transitions status to in_progress (shows In Progress badge)', async () => {
		const host: SoftwareItemHostSummary = {
			...makeHost({ id: 'row-1', hostId: 'host-1', hostname: 'host-one' }),
			active_update_history_id: 'hist-123',
			active_update_status: 'pending'
		};
		vi.mocked(api.getSoftwareItem).mockResolvedValue({ data: makeSoftwareItem([host]) } as unknown as Awaited<
			ReturnType<typeof api.getSoftwareItem>
		>);

		render(SoftwareDetailPage);
		await waitFor(() => expect(api.getSoftwareItem).toHaveBeenCalled());

		await screen.findByText('Pending');

		// Fire UpdateStarted
		eventMocks.fireEvent(AdminEventType.UpdateStarted, {
			software_item_id: 'software-1',
			host_id: 'host-1',
			update_history_id: 'hist-123'
		});

		await waitFor(() => expect(screen.queryByText('In Progress')).toBeInTheDocument());
		expect(screen.queryByText('Pending')).not.toBeInTheDocument();
	});
});
