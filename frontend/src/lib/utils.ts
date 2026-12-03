import type { ReadonlyURL } from '$app/state';

/**
 * Validates that a URL is a safe logo URL (HTTPS only).
 * Returns true for valid https:// URLs, false for everything else
 * (including http://, javascript:, data:, and malformed URLs).
 */
export function isValidLogoUrl(url: string | null | undefined): boolean {
	if (!url) return false;
	try {
		const parsed = new URL(url);
		return parsed.protocol === 'https:';
	} catch {
		return false;
	}
}

/**
 * Validates that a URL is safe to render as an external link.
 * Allows only http(s) URLs.
 */
export function isValidExternalUrl(url: string | null | undefined): boolean {
	if (!url) return false;
	try {
		const parsed = new URL(url);
		return parsed.protocol === 'https:' || parsed.protocol === 'http:';
	} catch {
		return false;
	}
}

/**
 * Formats a nullable ISO date string into a locale-appropriate string.
 * Returns an em-dash for null/undefined values.
 */
export function formatDate(date: string | null | undefined): string {
	if (!date) return '\u2014';
	return new Date(date).toLocaleString();
}

/**
 * Returns the page to navigate to after items have been removed, or null if no
 * redirect is needed. Call this after a post-delete reload using the freshly
 * updated currentPage and totalPages state variables.
 */
export function nextValidPage(currentPage: number, totalPages: number): number | null {
	if (totalPages > 0 && currentPage > totalPages) return totalPages;
	return null;
}

/** Backslash or any C0/C1 control character (incl. tab, CR, LF). */
const UNSAFE_REDIRECT_CHARS = /[\\\p{Cc}]/u;

/**
 * Validates a post-login redirect target and returns it as a same-origin
 * path (`pathname + search + hash`), or "/" when it is not safe to follow.
 *
 * A plain `startsWith('/')` check is not enough: the WHATWG URL parser treats
 * `\` as `/` and strips tab/CR/LF, so `/\evil.com` and `/<TAB>/evil.com`
 * both resolve to `https://evil.com/`. The target is therefore rejected if it
 * contains a backslash or a control character, and otherwise parsed against
 * the current origin and accepted only when it stays on that origin. The
 * returned path is re-serialised from the parsed URL, so what the caller
 * navigates to is exactly what was checked.
 */
export function safeRedirect(redirect: string | null): string {
	if (!redirect || !redirect.startsWith('/') || UNSAFE_REDIRECT_CHARS.test(redirect)) {
		return '/';
	}
	let url: URL;
	try {
		url = new URL(redirect, window.location.origin);
	} catch {
		return '/';
	}
	if (url.origin !== window.location.origin || url.pathname.startsWith('//')) {
		return '/';
	}
	return url.pathname + url.search + url.hash;
}

/**
 * Parse and validate an enum-typed URL search param.
 * Returns the fallback for missing or invalid values.
 */
export function parseUrlParam<T extends string>(
	url: URL | ReadonlyURL,
	key: string,
	allowed: readonly T[],
	fallback: T
): T {
	const val = url.searchParams.get(key);
	if (val !== null && (allowed as readonly string[]).includes(val)) {
		return val as T;
	}
	return fallback;
}

/**
 * Parse a page number from a URL search param.
 * Returns 1 for missing or invalid values (non-integer, zero, or negative).
 */
export function parseUrlPage(url: URL | ReadonlyURL): number {
	const val = url.searchParams.get('page');
	if (val === null || !/^\d+$/.test(val)) return 1;
	const num = parseInt(val, 10);
	return num >= 1 ? num : 1;
}

/**
 * Formats a version string for display.
 * SHA-256 digests (sha256:...) are shortened to "sha256:<first 12 hex chars>…".
 * Bare 40-hex git SHAs are shortened to "<first 12 hex chars>…".
 * Returns the fallback string for null/undefined values.
 */
export function formatVersion(version: string | null | undefined, fallback = '—'): string {
	if (!version) return fallback;
	if (version.startsWith('sha256:')) {
		return `sha256:${version.slice(7, 19)}\u2026`;
	}
	if (/^[0-9a-f]{40}$/i.test(version)) {
		return `${version.slice(0, 12)}\u2026`;
	}
	if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/.test(version)) {
		return new Date(version).toLocaleString(undefined, {
			year: 'numeric',
			month: 'short',
			day: 'numeric',
			hour: '2-digit',
			minute: '2-digit'
		});
	}
	return version;
}

/**
 * Returns the most informative version string for display.
 * Prefers `displayVersion` when set by the plugin (e.g. Docker publish date).
 * Falls back to `canonicalVersion` for plugins that use human-readable versions.
 */
export function resolveDisplayVersion(
	canonicalVersion: string | null | undefined,
	displayVersion: string | null | undefined
): string | null | undefined {
	return displayVersion ?? canonicalVersion;
}

/**
 * Copies text to the clipboard. Returns true on success, false on failure.
 */
export async function copyToClipboard(text: string): Promise<boolean> {
	try {
		await navigator.clipboard.writeText(text);
		return true;
	} catch {
		return false;
	}
}
