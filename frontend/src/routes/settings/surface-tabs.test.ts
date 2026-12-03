import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import { buildSettingsTabsParityFixture } from '#lib/test-fixtures/ui-parity.ts';
import { Actions } from '#lib/api/index.ts';

vi.mock('$app/state', () => ({
	page: {
		url: new URL('http://localhost/settings?tab=notifications.email')
	}
}));

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

vi.mock('#lib/auth.svelte.ts', () => ({
	getUser: vi.fn(() => ({
		id: 'user-1',
		email: 'user@example.com',
		first_name: 'Test',
		last_name: 'User',
		has_pending_email_change: false,
		actions: [Actions.NOTIFICATIONS_READ, Actions.SYSTEM_SERVICES_UPDATE],
		authority: 'ok'
	}))
}));

vi.mock('#lib/api/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api/index.ts')>()),
	getCombinedSettings: vi.fn(async () => ({
		data: {
			agent_certificates: {
				lifetime_hours: 8760,
				renewal_window_hours_override: null,
				effective_renewal_window_hours: 73
			},
			enrollment_tokens: {},
			multi_tenancy_enabled: false
		}
	})),
	listProviders: vi.fn(async () => ({ data: [] })),
	getAccessSettings: vi.fn(async () => ({
		data: {
			mode: 'open',
			require_token_for_oidc: false,
			password_auth_enabled: true,
			two_factor_required: false
		}
	})),
	updateAccessSettings: vi.fn()
}));

vi.mock('#lib/surfaces/registry.svelte.ts', () => ({
	getSurfaceReadLoading: vi.fn(() => false),
	getSurfaceReadModel: vi.fn(() => undefined),
	getSurfaceReadRequested: vi.fn(() => false),
	getSurfaceRegistryLoaded: vi.fn(() => true),
	getSurfacesBySlot: vi.fn((slot: string) =>
		slot === 'settings.tabs' ? buildSettingsTabsParityFixture().surfaceTabs : []
	),
	loadSurfaceReadModels: vi.fn(async () => {})
}));

import { goto } from '$app/navigation';
import { page } from '$app/state';
import { getUser } from '#lib/auth.svelte.ts';
import { getSurfaceRegistryLoaded, getSurfacesBySlot } from '#lib/surfaces/registry.svelte.ts';
import SettingsPage from './+page.svelte';

describe('/settings shared-surface tabs', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		page.url = new URL('http://localhost/settings?tab=notifications.email') as typeof page.url;
		vi.mocked(getUser).mockReturnValue({
			id: 'user-1',
			email: 'user@example.com',
			first_name: 'Test',
			last_name: 'User',
			has_pending_email_change: false,
			actions: [Actions.NOTIFICATIONS_READ, Actions.SYSTEM_SERVICES_UPDATE],
			authority: 'ok'
		});
		vi.mocked(getSurfaceRegistryLoaded).mockReturnValue(true);
		vi.mocked(getSurfacesBySlot).mockImplementation((slot: string) =>
			slot === 'settings.tabs' ? buildSettingsTabsParityFixture().surfaceTabs : []
		);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('shows surface-backed tabs while read models are still pending', () => {
		render(SettingsPage);

		expect(screen.getByRole('tab', { name: 'MQTT Clients' })).toBeInTheDocument();
		expect(screen.getByRole('tab', { name: 'Email Channels' })).toBeInTheDocument();
		expect(document.querySelector('[data-ui="page-shell"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="tab-strip"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="section-card"]')).toBeInTheDocument();
	});

	it('renders settings forms with shared form rows when the general tab is active', async () => {
		page.url = new URL('http://localhost/settings?tab=general') as typeof page.url;
		vi.mocked(getUser).mockReturnValue({
			id: 'user-1',
			email: 'user@example.com',
			first_name: 'Test',
			last_name: 'User',
			has_pending_email_change: false,
			actions: [
				Actions.SETTINGS_AUTH_MANAGE,
				Actions.SETTINGS_ENROLLMENT_TOKENS_MANAGE,
				Actions.SETTINGS_CERTIFICATES_MANAGE,
				Actions.SYSTEM_SETTINGS_MANAGE
			],
			authority: 'ok'
		});

		render(SettingsPage);

		await screen.findByText('Registration & Authentication');
		expect(screen.getByRole('tab', { name: 'Global Settings' })).toBeInTheDocument();
		expect(document.querySelector('[data-ui="form-field-row"]')).toBeInTheDocument();
	});

	it('does not reset a surface tab from the URL before the registry finishes loading', () => {
		vi.mocked(getSurfaceRegistryLoaded).mockReturnValue(false);
		vi.mocked(getSurfacesBySlot).mockReturnValue([]);

		render(SettingsPage);

		expect(vi.mocked(goto)).not.toHaveBeenCalledWith('/settings', expect.anything());
	});
});
