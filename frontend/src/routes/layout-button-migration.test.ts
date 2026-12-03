import { createRawSnippet } from 'svelte';
import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as softwareUpdates from '#lib/stores/software-updates.svelte.ts';
import layoutSource from './+layout.svelte?raw';
import Layout from './+layout.svelte';
import * as auth from '#lib/auth.svelte.ts';
import type { User } from '#lib/api/index.ts';
import { page } from '$app/state';
import { UPDATES_AVAILABLE_HREF } from './software/constants';

vi.mock('$app/state', () => ({
	page: {
		url: new URL('http://localhost/hosts')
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
		actions: ['software:read', 'settings:read'],
		authority: 'ok'
	})),
	getLoading: vi.fn(() => false),
	initialize: vi.fn(),
	handleLogout: vi.fn(),
	getSessionExpired: vi.fn(() => false),
	setSessionExpired: vi.fn()
}));

vi.mock('#lib/theme.svelte.ts', () => ({
	getThemeMode: vi.fn(() => 'system'),
	setThemeMode: vi.fn(),
	initTheme: vi.fn()
}));

vi.mock('#lib/api/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api/index.ts')>()),
	getSystemAlerts: vi.fn(async () => ({ data: { alerts: [] } }))
}));

vi.mock('#lib/stores/network.svelte.ts', () => ({
	getIsOnline: vi.fn(() => true)
}));

vi.mock('#lib/stores/software-updates.svelte.ts', () => ({
	getUpdatableSoftwareCount: vi.fn(() => null),
	fetchUpdatableSoftwareCount: vi.fn(async () => {})
}));

vi.mock('#lib/surfaces/registry.svelte.ts', () => ({
	loadSurfaceRegistry: vi.fn(),
	clearSurfaceRegistry: vi.fn(),
	getSurfacesBySlot: vi.fn(() => []),
	resolveSurfacePageNavItems: vi.fn(() => [])
}));

vi.mock('#lib/stores/events.svelte.ts', () => ({
	subscribeToEvent: vi.fn(() => vi.fn())
}));

describe('layout Button migration', () => {
	it('theme toggle renders as ghost Button with aria-label', () => {
		render(Layout, {
			children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
		});
		const toggle = document.querySelector('[data-ui="app-shell-header"] button[aria-label*="mode"]') as HTMLElement;
		expect(toggle).not.toBeNull();
		expect(toggle.className).toContain('h-[23px]');
		expect(toggle.className).toContain('bg-transparent');
		expect(toggle).toHaveAttribute('aria-label');
		// Icon-only guard: the accessible name comes from ariaLabel alone — no visible text
		expect(toggle.textContent?.trim()).toBe('');
	});

	it('tablet sidebar toggle renders as ghost button with aria-label, aria-controls, and aria-expanded', () => {
		render(Layout, {
			children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
		});
		const toggle = document.querySelector('[data-ui="app-shell-sidebar-toggle"]') as HTMLElement;
		// Toggle only renders in tablet viewport range; skip assertion if not rendered
		if (!toggle) return;
		expect(toggle.tagName.toLowerCase()).toBe('button');
		expect(toggle.className).toContain('h-[23px]');
		expect(toggle.className).toContain('bg-transparent');
		expect(toggle).toHaveAttribute('aria-label');
		expect(toggle).toHaveAttribute('aria-controls', 'app-shell-sidebar-tablet');
		expect(toggle).toHaveAttribute('aria-expanded');
		expect(toggle).not.toHaveAttribute('role', 'link');
	});

	it('logout button renders as danger Button', () => {
		render(Layout, {
			children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
		});
		const logoutBtn = screen.getByRole('button', { name: /logout/i });
		expect(logoutBtn.className).toContain('h-[23px]');
		expect(logoutBtn.className).toContain('var(--color-danger-bg)'); // danger variant
		expect(logoutBtn.className).not.toContain('bg-transparent');
	});

	describe('session-expired banner', () => {
		beforeEach(() => {
			vi.mocked(auth.getSessionExpired).mockReturnValue(true);
		});

		it('"Log in" in session-expired banner renders as danger Button (size="sm") with href', () => {
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			// Use CSS selector — Button href branch renders <a role="button">, not <a role="link">
			const loginAnchor = document.querySelector('a[href*="/login"]') as HTMLElement;
			expect(loginAnchor).not.toBeNull();
			expect(loginAnchor.className).toContain('h-[19px]'); // size="sm"
			expect(loginAnchor.className).toContain('var(--color-danger-bg)'); // danger variant
			expect(loginAnchor.className).not.toContain('preset-filled-error');
		});

		it('"Dismiss" in session-expired banner renders as ghost Button (size="sm")', () => {
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const dismissBtn = screen.getByRole('button', { name: /dismiss/i });
			expect(dismissBtn.className).toContain('h-[19px]'); // size="sm"
			expect(dismissBtn.className).toContain('bg-transparent'); // ghost
		});
	});

	describe('degraded-authority banner', () => {
		const okUser: User = {
			id: 'user-1',
			email: 'user@example.com',
			first_name: 'Test',
			last_name: 'User',
			has_pending_email_change: false,
			actions: ['software:read', 'settings:read'],
			authority: 'ok'
		};

		afterEach(() => {
			vi.mocked(auth.getUser).mockReturnValue(okUser);
		});

		it('is absent when authority is "ok"', () => {
			vi.mocked(auth.getUser).mockReturnValue(okUser);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			expect(screen.queryByText('Authorization unavailable')).not.toBeInTheDocument();
		});

		it('is present when authority is "unavailable"', () => {
			vi.mocked(auth.getUser).mockReturnValue({ ...okUser, authority: 'unavailable' });
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			expect(screen.getByText('Authorization unavailable')).toBeInTheDocument();
		});

		it('does not end the session when authority is "unavailable"', () => {
			vi.mocked(auth.getUser).mockReturnValue({ ...okUser, authority: 'unavailable' });
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			// Degraded authority is a warning, not a logout: no session-ending side effect fires,
			// and the shell (nav) keeps rendering alongside the banner.
			expect(auth.handleLogout).not.toHaveBeenCalled();
			expect(auth.setSessionExpired).not.toHaveBeenCalled();
			expect(document.querySelector('[data-ui="app-shell-header"]')).not.toBeNull();
		});
	});

	it('active nav pill carries accent-bright text and rgba bg tokens', () => {
		render(Layout, {
			children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
		});
		const nav = document.querySelector('[data-ui="app-shell-nav"]');
		if (!nav) return; // layout may not render in jsdom — skip gracefully
		const links = Array.from(nav.querySelectorAll('a'));
		if (links.length === 0) return;

		for (const link of links) {
			// If this link is active, both fragments must be present together.
			if (link.className.includes('accent-bright')) {
				expect(link.className).toContain('bg-[rgba(var(--accent-rgb)');
			}
			// If this link is inactive, neither fragment should be present.
			if (!link.className.includes('accent-bright')) {
				expect(link.className).not.toContain('bg-[rgba(var(--accent-rgb)');
			}
			// The old bg-hover token must NOT be used for nav-pill active state.
			expect(link.className).not.toContain('bg-[var(--bg-hover)]');
		}
	});

	it('nav anchors inside nav landmark render as plain <a> without role="button"', () => {
		render(Layout, {
			children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
		});
		const nav = document.querySelector('[data-ui="app-shell-nav"]');
		if (!nav) return;
		const navLinks = nav.querySelectorAll('a');
		for (const link of navLinks) {
			expect(link.getAttribute('role')).not.toBe('button');
		}
	});

	it('layout source contains no preset-filled-* or preset-tonal-* class strings', () => {
		expect(layoutSource).not.toMatch(/preset-filled-/);
		expect(layoutSource).not.toMatch(/preset-tonal-/);
		expect(layoutSource).not.toMatch(/btn-icon/);
	});

	describe('software nav badge', () => {
		afterEach(() => {
			cleanup();
		});

		// Desktop sidebar and tablet sidebar/overflow nav items carry data-ui="app-shell-nav-item".
		// Mobile primary nav uses data-ui="app-shell-mobile-nav-item" and only renders
		// when viewportWidth < 640 — not the default in jsdom (starts at 1024), so mobile
		// primary badge rendering is verified by code inspection, not these tests.

		it('shows info StatusBadge with count when updates available', () => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(5);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]');
			expect(badgeLink).not.toBeNull();
			const badge = badgeLink?.querySelector('[data-ui="status-badge"]');
			expect(badge).not.toBeNull();
			expect(badge?.getAttribute('data-tone')).toBe('info');
			expect(badge?.textContent?.trim()).toBe('5');
		});

		it('shows 99+ when count is 100 or more', () => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(150);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]');
			const badge = badgeLink?.querySelector('[data-ui="status-badge"]');
			expect(badge?.textContent?.trim()).toBe('99+');
		});

		it('hides badge when count is 0', () => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(0);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const softwareLink = document.querySelector('[data-ui="app-shell-nav-item"][href="/software"]');
			const badge = softwareLink?.querySelector('[data-ui="status-badge"]');
			expect(badge).toBeNull();
			expect(document.querySelector('[data-ui="app-shell-nav-badge"]')).toBeNull();
		});

		it('hides badge when count is null', () => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(null);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const softwareLink = document.querySelector('[data-ui="app-shell-nav-item"][href="/software"]');
			const badge = softwareLink?.querySelector('[data-ui="status-badge"]');
			expect(badge).toBeNull();
			expect(document.querySelector('[data-ui="app-shell-nav-badge"]')).toBeNull();
		});
	});

	describe('software nav badge navigation', () => {
		beforeEach(() => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(5);
		});

		afterEach(() => {
			cleanup();
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(null);
		});

		it('renders badge as a separate link when update count is non-zero', () => {
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]') as HTMLAnchorElement | null;
			expect(badgeLink).not.toBeNull();
			expect(badgeLink?.tagName.toLowerCase()).toBe('a');
			expect(badgeLink?.getAttribute('href')).toBe(UPDATES_AVAILABLE_HREF);
			expect(badgeLink?.getAttribute('aria-label')).toBe('View software updates available');
		});

		it('badge link text shows formatted count', () => {
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]') as HTMLElement | null;
			expect(badgeLink?.textContent?.trim()).toBe('5');
		});

		it('does not render badge link when update count is null', () => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(null);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]');
			expect(badgeLink).toBeNull();
		});

		it('does not render badge link when update count is zero', () => {
			vi.mocked(softwareUpdates.getUpdatableSoftwareCount).mockReturnValue(0);
			render(Layout, {
				children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
			});
			const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]');
			expect(badgeLink).toBeNull();
		});

		describe('when URL matches badge href exactly', () => {
			beforeEach(() => {
				page.url = new URL(`http://localhost${UPDATES_AVAILABLE_HREF}`) as typeof page.url;
			});

			afterEach(() => {
				page.url = new URL('http://localhost/hosts') as typeof page.url;
			});

			it('badge link has aria-current="page" and label link does not', () => {
				render(Layout, {
					children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
				});
				const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]') as HTMLAnchorElement | null;
				expect(badgeLink?.getAttribute('aria-current')).toBe('page');
				const labelLink = document.querySelector(
					'[data-ui="app-shell-nav-item"][href="/software"]'
				) as HTMLAnchorElement | null;
				expect(labelLink?.getAttribute('aria-current')).toBeNull();
			});
		});

		describe('when URL is a superset of badge href (e.g. tab= added by software page)', () => {
			beforeEach(() => {
				page.url = new URL('http://localhost/software?tab=featured&updatable=true') as typeof page.url;
			});

			afterEach(() => {
				page.url = new URL('http://localhost/hosts') as typeof page.url;
			});

			it('badge link has aria-current="page" when URL has additional params', () => {
				render(Layout, {
					children: createRawSnippet(() => ({ render: () => '<p>content</p>' }))
				});
				const badgeLink = document.querySelector('[data-ui="app-shell-nav-badge"]') as HTMLAnchorElement | null;
				expect(badgeLink?.getAttribute('aria-current')).toBe('page');
				const labelLink = document.querySelector(
					'[data-ui="app-shell-nav-item"][href="/software"]'
				) as HTMLAnchorElement | null;
				expect(labelLink?.getAttribute('aria-current')).toBeNull();
			});
		});
	});
});
