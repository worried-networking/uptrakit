import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({ match: vi.fn() }));

import { goto } from '$app/navigation';
import { match } from '$app/paths';
import { navigateAfterAuth } from './navigation';

describe('navigateAfterAuth', () => {
	const locationDescriptor = Object.getOwnPropertyDescriptor(window, 'location');
	const assign = vi.fn();

	beforeEach(() => {
		vi.clearAllMocks();
		// Stub router: a few real app routes match; everything else (e.g. the
		// backend-served /oauth/authorize endpoint) does not.
		vi.mocked(match).mockImplementation(async (url): ReturnType<typeof match> => {
			switch (new URL(url, 'http://localhost/').pathname) {
				case '/':
					return { id: '/', params: {} };
				case '/hosts':
					return { id: '/hosts', params: {} };
				case '/oauth/consent/req-1':
					return { id: '/oauth/consent/[request_id]', params: { request_id: 'req-1' } };
				default:
					return null;
			}
		});
		vi.mocked(goto).mockResolvedValue();
		Object.defineProperty(window, 'location', {
			value: { ...window.location, assign },
			writable: true,
			configurable: true
		});
	});

	afterEach(() => {
		if (locationDescriptor) {
			Object.defineProperty(window, 'location', locationDescriptor);
		}
	});

	/** The single URL handed to `goto()`, as an absolute href. */
	function gotoTarget(): string {
		expect(goto).toHaveBeenCalledTimes(1);
		return String(vi.mocked(goto).mock.calls[0][0]);
	}

	it('uses client-side goto for an app route', async () => {
		await navigateAfterAuth('/hosts?page=2');

		expect(gotoTarget()).toBe('http://localhost/hosts?page=2');
		expect(assign).not.toHaveBeenCalled();
	});

	it('uses client-side goto for the root route', async () => {
		await navigateAfterAuth('/');

		expect(gotoTarget()).toBe('http://localhost/');
		expect(assign).not.toHaveBeenCalled();
	});

	it('uses client-side goto for a dynamic app route', async () => {
		await navigateAfterAuth('/oauth/consent/req-1');

		expect(gotoTarget()).toBe('http://localhost/oauth/consent/req-1');
		expect(assign).not.toHaveBeenCalled();
	});

	it('falls back to a full page load for a same-origin path outside the app', async () => {
		await navigateAfterAuth('/oauth/authorize?x=1');

		expect(assign).toHaveBeenCalledWith('http://localhost/oauth/authorize?x=1');
		expect(goto).not.toHaveBeenCalled();
	});

	it('accepts an absolute same-origin URL', async () => {
		await navigateAfterAuth('http://localhost/oauth/authorize?x=1#f');

		expect(assign).toHaveBeenCalledWith('http://localhost/oauth/authorize?x=1#f');
	});

	it.each([
		['an absolute cross-origin URL', 'https://evil.com/cb?code=1'],
		['a protocol-relative path', '//evil.com/cb?code=1'],
		['a backslash path the URL parser reads as protocol-relative', '/\\evil.com'],
		['a path with a tab between the slashes', '/\t/evil.com']
	])('sends %s to / instead of leaving the origin', async (_label, input) => {
		await navigateAfterAuth(input);

		expect(gotoTarget()).toBe('http://localhost/');
		expect(assign).not.toHaveBeenCalled();
	});

	it('sends an unparseable target to /', async () => {
		await navigateAfterAuth('http://[');

		expect(gotoTarget()).toBe('http://localhost/');
		expect(assign).not.toHaveBeenCalled();
	});

	it('propagates a goto rejection for an app route', async () => {
		vi.mocked(goto).mockRejectedValueOnce(new Error('navigation aborted'));

		await expect(navigateAfterAuth('/hosts')).rejects.toThrow('navigation aborted');
		expect(assign).not.toHaveBeenCalled();
	});
});
