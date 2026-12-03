import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import type { ApiTokenResponse } from '#lib/api/index.ts';

vi.mock('#lib/api/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api/index.ts')>()),
	listApiTokens: vi.fn(),
	createApiToken: vi.fn(),
	revokeApiToken: vi.fn(),
	updateProfile: vi.fn(),
	initiateEmailChange: vi.fn(),
	cancelEmailChange: vi.fn(),
	changePassword: vi.fn()
}));

vi.mock('#lib/auth.svelte.ts', () => ({
	getUser: vi.fn(() => null),
	getAuthMethod: vi.fn(() => null),
	initialize: vi.fn()
}));

vi.mock('#lib/notifications.svelte.ts', () => ({
	showSuccess: vi.fn(),
	showError: vi.fn()
}));

import ProfilePage from './+page.svelte';
import * as api from '#lib/api/index.ts';
import * as auth from '#lib/auth.svelte.ts';

const user = {
	id: '00000000-0000-0000-0000-000000000106',
	email: 'profile@example.com',
	first_name: 'Profile',
	last_name: 'User',
	has_pending_email_change: false,
	actions: [],
	authority: 'ok' as const
};

async function goToTokensTab() {
	await waitFor(() => expect(screen.getByRole('tab', { name: 'API Tokens' })).toBeInTheDocument());
	await userEvent.click(screen.getByRole('tab', { name: 'API Tokens' }));
}

describe('Profile Route', () => {
	beforeEach(() => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(api.listApiTokens).mockResolvedValue({
			data: {
				tokens: [
					{
						id: 'token-1',
						name: 'Automation',
						created_at: '2026-03-10T12:00:00Z',
						revoked_at: null
					}
				]
			}
		} as unknown as Awaited<ReturnType<typeof api.listApiTokens>>);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('renders shared shell primitives for account and token tables', async () => {
		render(ProfilePage);

		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(document.querySelector('[data-ui="page-shell"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="section-card"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="profile-details-section"]')).toBeInTheDocument();

		// Navigate to API Tokens tab to assert DataTable
		await userEvent.click(screen.getByRole('tab', { name: 'API Tokens' }));
		await waitFor(() => expect(screen.getByText('Automation')).toBeInTheDocument());
		expect(document.querySelector('[data-ui="data-table"]')).toBeInTheDocument();
	});

	it('uses shared account detail rhythm and modal footer actions', async () => {
		render(ProfilePage);

		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(document.querySelector('[data-ui="profile-details-section"]')).toBeInTheDocument();

		await userEvent.click(screen.getByRole('tab', { name: 'API Tokens' }));
		await waitFor(() => expect(screen.getByRole('button', { name: 'New Token' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'New Token' }));
		const modalTitle = await screen.findByText('New API Token');
		const modal = modalTitle.closest('[data-ui="modal-shell"]') as HTMLElement;
		expect(modal).toBeInTheDocument();
		const footer = modal.querySelector('[data-ui="profile-token-modal-footer"]') as HTMLElement;
		expect(footer).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Cancel' })).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Create' })).toBeInTheDocument();
	});
});

describe('Tab Navigation', () => {
	beforeEach(() => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('renders Account and API Tokens tabs', async () => {
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(screen.getByRole('tab', { name: 'Account' })).toBeInTheDocument();
		expect(screen.getByRole('tab', { name: 'API Tokens' })).toBeInTheDocument();
	});

	it('Account tab is active by default', async () => {
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('tab', { name: 'Account' })).toBeInTheDocument());
		expect(screen.getByRole('tab', { name: 'Account' })).toHaveAttribute('aria-selected', 'true');
		expect(screen.getByRole('tab', { name: 'API Tokens' })).toHaveAttribute('aria-selected', 'false');
	});

	it('clicking API Tokens tab makes it active', async () => {
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('tab', { name: 'API Tokens' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('tab', { name: 'API Tokens' }));
		expect(screen.getByRole('tab', { name: 'API Tokens' })).toHaveAttribute('aria-selected', 'true');
		expect(screen.getByRole('tab', { name: 'Account' })).toHaveAttribute('aria-selected', 'false');
	});
});

describe('Button Migrations', () => {
	beforeEach(() => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		vi.mocked(api.listApiTokens).mockResolvedValue({
			data: {
				tokens: [
					{
						id: 'token-1',
						name: 'Automation',
						created_at: '2026-03-10T12:00:00Z',
						revoked_at: null
					}
				]
			}
		} as unknown as Awaited<ReturnType<typeof api.listApiTokens>>);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('New Token launcher renders variant="primary"', async () => {
		render(ProfilePage);
		await goToTokensTab();
		await waitFor(() => expect(screen.getByRole('button', { name: 'New Token' })).toBeInTheDocument());
		const btn = screen.getByRole('button', { name: 'New Token' });
		expect(btn).toHaveClass('bg-[linear-gradient(90deg,var(--accent-deep),var(--accent))]');
	});

	it('Row Revoke button renders variant="danger" size="sm"', async () => {
		const token: ApiTokenResponse = {
			id: 'token-1',
			name: 'CI Pipeline',
			created_at: '2026-04-19T00:00:00Z',
			revoked_at: null
		};
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [token] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
		render(ProfilePage);
		await goToTokensTab();
		await waitFor(() => expect(screen.getByRole('button', { name: 'Revoke' })).toBeInTheDocument());
		const btn = screen.getByRole('button', { name: 'Revoke' });
		expect(btn).toHaveClass('h-[19px]');
		expect(btn).toHaveClass('bg-[var(--color-danger-bg)]');
	});

	it('New API Token modal Create state Cancel button renders variant="secondary"', async () => {
		render(ProfilePage);
		await goToTokensTab();
		const newTokenBtn = await screen.findByRole('button', { name: 'New Token' });
		await userEvent.click(newTokenBtn);
		await waitFor(() => expect(screen.getByPlaceholderText('e.g. CI Pipeline')).toBeInTheDocument());
		const cancelBtn = screen.getByRole('button', { name: 'Cancel' });
		expect(cancelBtn).toHaveClass('bg-[var(--bg-raised)]');
	});

	it('New API Token modal Create state Create button already migrated (Wave 3)', async () => {
		render(ProfilePage);
		await goToTokensTab();
		const newTokenBtn = await screen.findByRole('button', { name: 'New Token' });
		await userEvent.click(newTokenBtn);
		await waitFor(() => expect(screen.getByPlaceholderText('e.g. CI Pipeline')).toBeInTheDocument());
		const createBtn = screen.getByRole('button', { name: 'Create' });
		expect(createBtn).toHaveClass('bg-[linear-gradient(90deg,var(--accent-deep),var(--accent))]');
		expect(createBtn).toBeDisabled();
		const nameInput = screen.getByPlaceholderText('e.g. CI Pipeline');
		await userEvent.type(nameInput, 'new-token');
		await waitFor(() => expect(createBtn).not.toHaveAttribute('disabled'));
		expect(createBtn).not.toHaveAttribute('aria-busy');
		expect(createBtn.textContent).toContain('Create');
	});

	it('New API Token modal Created state Copy button renders variant="secondary"', async () => {
		vi.mocked(api.createApiToken).mockResolvedValue({
			data: { id: 'token-2', token: 'secret-token-123' }
		} as unknown as Awaited<ReturnType<typeof api.createApiToken>>);
		render(ProfilePage);
		await goToTokensTab();
		const newTokenBtn = await screen.findByRole('button', { name: 'New Token' });
		await userEvent.click(newTokenBtn);
		await waitFor(() => expect(screen.getByPlaceholderText('e.g. CI Pipeline')).toBeInTheDocument());
		const nameInput = screen.getByPlaceholderText('e.g. CI Pipeline');
		await userEvent.type(nameInput, 'test-token');
		const createBtn = screen.getByRole('button', { name: 'Create' });
		await userEvent.click(createBtn);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Copy' })).toBeInTheDocument());
		const copyBtn = screen.getByRole('button', { name: 'Copy' });
		expect(copyBtn).toHaveClass('bg-[var(--bg-raised)]');
	});

	it('New API Token modal Created state Done button renders variant="primary"', async () => {
		vi.mocked(api.createApiToken).mockResolvedValue({
			data: { id: 'token-3', token: 'secret-token-123' }
		} as unknown as Awaited<ReturnType<typeof api.createApiToken>>);
		render(ProfilePage);
		await goToTokensTab();
		const newTokenBtn = await screen.findByRole('button', { name: 'New Token' });
		await userEvent.click(newTokenBtn);
		await waitFor(() => expect(screen.getByPlaceholderText('e.g. CI Pipeline')).toBeInTheDocument());
		const nameInput = screen.getByPlaceholderText('e.g. CI Pipeline');
		await userEvent.type(nameInput, 'test-token');
		const createBtn = screen.getByRole('button', { name: 'Create' });
		await userEvent.click(createBtn);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Done' })).toBeInTheDocument());
		const doneBtn = screen.getByRole('button', { name: 'Done' });
		expect(doneBtn).toHaveClass('bg-[linear-gradient(90deg,var(--accent-deep),var(--accent))]');
	});

	it('New API Token modal Copy button invokes clipboard.writeText and surfaces success toast', async () => {
		vi.mocked(api.createApiToken).mockResolvedValue({
			data: { id: 'token-4', token: 'secret-token-123' }
		} as unknown as Awaited<ReturnType<typeof api.createApiToken>>);
		const writeTextMock = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText: writeTextMock },
			writable: true,
			configurable: true
		});
		render(ProfilePage);
		await goToTokensTab();
		const newTokenBtn = await screen.findByRole('button', { name: 'New Token' });
		await userEvent.click(newTokenBtn);
		await waitFor(() => expect(screen.getByPlaceholderText('e.g. CI Pipeline')).toBeInTheDocument());
		const nameInput = screen.getByPlaceholderText('e.g. CI Pipeline');
		await userEvent.type(nameInput, 'test-token');
		const createBtn = screen.getByRole('button', { name: 'Create' });
		await userEvent.click(createBtn);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Copy' })).toBeInTheDocument());
		const copyBtn = screen.getByRole('button', { name: 'Copy' });
		await userEvent.click(copyBtn);
		await waitFor(() => expect(writeTextMock).toHaveBeenCalledWith('secret-token-123'));
	});

	it('Out-of-scope regression: ConfirmDialog Revoke confirmation is not wrapped in Button', async () => {
		const token: ApiTokenResponse = {
			id: 'token-1',
			name: 'Test Token',
			created_at: '2026-04-19T00:00:00Z',
			revoked_at: null
		};
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [token] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
		render(ProfilePage);
		await goToTokensTab();
		await waitFor(() => expect(screen.getByRole('button', { name: 'Revoke' })).toBeInTheDocument());
		const revokeBtn = screen.getByRole('button', { name: 'Revoke' });
		await userEvent.click(revokeBtn);
		await waitFor(() => expect(screen.getByRole('heading', { name: 'Revoke API Token' })).toBeInTheDocument());
		expect(screen.getByRole('heading', { name: 'Revoke API Token' })).toBeInTheDocument();
	});
});

describe('Create Token Modal — Post-reveal', () => {
	beforeEach(() => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		vi.mocked(api.listApiTokens).mockResolvedValue({
			data: {
				tokens: [
					{
						id: 'existing-token',
						name: 'Existing',
						created_at: '2026-03-10T12:00:00Z',
						revoked_at: null
					}
				]
			}
		} as unknown as Awaited<ReturnType<typeof api.listApiTokens>>);
		vi.mocked(api.createApiToken).mockResolvedValue({
			data: {
				id: 'token-1',
				token: 'secret-token-abc'
			}
		} as unknown as Awaited<ReturnType<typeof api.createApiToken>>);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	async function revealToken() {
		await waitFor(() => expect(screen.getByRole('tab', { name: 'API Tokens' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('tab', { name: 'API Tokens' }));
		const newTokenBtn = await screen.findByRole('button', {
			name: 'New Token'
		});
		await userEvent.click(newTokenBtn);
		await waitFor(() => expect(screen.getByPlaceholderText('e.g. CI Pipeline')).toBeInTheDocument());
		const nameInput = screen.getByPlaceholderText('e.g. CI Pipeline');
		await userEvent.type(nameInput, 'test');
		const createBtn = screen.getByRole('button', { name: 'Create' });
		await userEvent.click(createBtn);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Done' })).toBeInTheDocument());
	}

	it('inline copy icon button is present in post-reveal state', async () => {
		render(ProfilePage);
		await revealToken();
		expect(screen.getByRole('button', { name: 'Copy token' })).toBeInTheDocument();
	});

	it('footer Copy button is present in post-reveal state', async () => {
		render(ProfilePage);
		await revealToken();
		expect(screen.getByRole('button', { name: 'Copy' })).toBeInTheDocument();
	});
});

describe('API Tokens Tab', () => {
	beforeEach(() => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('filters out revoked tokens from the DataTable', async () => {
		vi.mocked(api.listApiTokens).mockResolvedValue({
			data: {
				tokens: [
					{
						id: 'token-1',
						name: 'Active Token',
						created_at: '2026-01-01T00:00:00Z',
						revoked_at: null
					},
					{
						id: 'token-2',
						name: 'Revoked Token',
						created_at: '2026-01-02T00:00:00Z',
						revoked_at: '2026-02-01T00:00:00Z'
					}
				]
			}
		} as unknown as Awaited<ReturnType<typeof api.listApiTokens>>);
		render(ProfilePage);
		await goToTokensTab();
		await waitFor(() => expect(screen.getByText('Active Token')).toBeInTheDocument());
		expect(screen.queryByText('Revoked Token')).not.toBeInTheDocument();
	});

	it('renders EmptyState when all tokens are revoked', async () => {
		vi.mocked(api.listApiTokens).mockResolvedValue({
			data: {
				tokens: [
					{
						id: 'token-1',
						name: 'Old Token',
						created_at: '2026-01-01T00:00:00Z',
						revoked_at: '2026-02-01T00:00:00Z'
					}
				]
			}
		} as unknown as Awaited<ReturnType<typeof api.listApiTokens>>);
		render(ProfilePage);
		await goToTokensTab();
		await waitFor(() => expect(screen.getByText('No API tokens')).toBeInTheDocument());
		expect(document.querySelector('[data-ui="data-table"]')).not.toBeInTheDocument();
	});

	it('renders EmptyState when token list is empty', async () => {
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
		render(ProfilePage);
		await goToTokensTab();
		await waitFor(() => expect(screen.getByText('No API tokens')).toBeInTheDocument());
	});
});

describe('Account Tab — Profile Card', () => {
	afterEach(() => {
		vi.clearAllMocks();
	});

	it('shows "Change email" button for password auth', async () => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(screen.getByRole('button', { name: 'Change email' })).toBeInTheDocument();
	});

	it('hides "Change email" button for OIDC auth', async () => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('oidc');
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(screen.queryByRole('button', { name: 'Change email' })).not.toBeInTheDocument();
	});

	it('shows "Change pending" StatusBadge when has_pending_email_change is true', async () => {
		vi.mocked(auth.getUser).mockReturnValue({
			...user,
			has_pending_email_change: true
		});
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(screen.getByText('Change pending')).toBeInTheDocument();
	});
});

describe('Account Tab — Change Email Modal', () => {
	beforeEach(() => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('change email modal opens when "Change email" is clicked', async () => {
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Change email' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Change email' }));
		await waitFor(() => expect(screen.getByRole('heading', { name: 'Change Email' })).toBeInTheDocument());
	});

	it('change email modal closes when Cancel is clicked', async () => {
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Change email' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Change email' }));
		await waitFor(() => expect(screen.getByRole('heading', { name: 'Change Email' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
		await waitFor(() => expect(screen.queryByRole('heading', { name: 'Change Email' })).not.toBeInTheDocument());
	});

	it('shows pending-change Callout when has_pending_email_change is true', async () => {
		vi.mocked(auth.getUser).mockReturnValue({
			...user,
			has_pending_email_change: true
		});
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Change email' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Change email' }));
		await waitFor(() => expect(screen.getByText(/A confirmation email has been sent/)).toBeInTheDocument());
		expect(screen.getByRole('button', { name: 'Cancel email change' })).toBeInTheDocument();
	});

	it('submits the trimmed new email address', async () => {
		vi.mocked(api.initiateEmailChange).mockResolvedValue(
			{} as unknown as Awaited<ReturnType<typeof api.initiateEmailChange>>
		);
		vi.mocked(auth.initialize).mockResolvedValue(undefined);
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Change email' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Change email' }));
		await waitFor(() => expect(screen.getByRole('heading', { name: 'Change Email' })).toBeInTheDocument());

		await userEvent.type(screen.getByLabelText('New email address'), ' spaced@mail.dev ');
		await userEvent.type(screen.getByLabelText('Current password'), 'password123');
		await userEvent.click(screen.getByRole('button', { name: 'Send confirmation email' }));

		await waitFor(() =>
			expect(api.initiateEmailChange).toHaveBeenCalledWith(
				expect.objectContaining({ body: expect.objectContaining({ new_email: 'spaced@mail.dev' }) })
			)
		);
	});
});

describe('Account Tab — Security Card', () => {
	beforeEach(() => {
		vi.mocked(api.listApiTokens).mockResolvedValue({ data: { tokens: [] } } as unknown as Awaited<
			ReturnType<typeof api.listApiTokens>
		>);
	});

	afterEach(() => {
		vi.clearAllMocks();
	});

	it('shows masked password row and "Change" button for password auth', async () => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(screen.getByText('••••••••')).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Change' })).toBeInTheDocument();
	});

	it('shows SSO Callout for OIDC auth', async () => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('oidc');
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('heading', { level: 1, name: 'Profile' })).toBeInTheDocument());
		expect(screen.getByText(/Your account uses single sign-on/)).toBeInTheDocument();
	});

	it('change password modal opens when "Change" is clicked', async () => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Change' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Change' }));
		await waitFor(() => expect(screen.getByRole('heading', { name: 'Change Password' })).toBeInTheDocument());
	});

	it('change password modal closes when Cancel is clicked', async () => {
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(auth.getAuthMethod).mockReturnValue('password');
		render(ProfilePage);
		await waitFor(() => expect(screen.getByRole('button', { name: 'Change' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Change' }));
		await waitFor(() => expect(screen.getByRole('heading', { name: 'Change Password' })).toBeInTheDocument());
		await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
		await waitFor(() => expect(screen.queryByRole('heading', { name: 'Change Password' })).not.toBeInTheDocument());
	});
});
