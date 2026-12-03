import { goto } from '$app/navigation';
import { match } from '$app/paths';

/**
 * Navigate to a same-origin path after a successful authentication step.
 *
 * Post-auth destinations come from the `?redirect=` query parameter (validated by
 * `safeRedirect()`) or from the final URL of an OAuth authorize round-trip, so they
 * are not guaranteed to be SvelteKit routes: `/oauth/authorize?…` and other
 * backend-served paths live outside the SPA. Since SvelteKit 3, `goto()` rejects
 * (`navigation_route_missing`) for URLs that do not resolve to an app route instead
 * of falling back to a full page load, so this helper asks the router first:
 *
 * - app route → client-side `goto()`
 * - anything else on this origin → full browser navigation via `window.location.assign()`
 *
 * SvelteKit 2's `goto()` refused cross-origin URLs, which used to backstop the
 * callers' validation; `location.assign()` does not. The target is therefore
 * resolved against the current origin here and anything that leaves it (e.g. a
 * path the URL parser reads as protocol-relative) goes to `/` instead. Both
 * branches navigate to the absolute URL that was checked, never to the raw input.
 */
export async function navigateAfterAuth(path: string): Promise<void> {
	const origin = window.location.origin;
	let url: URL;
	try {
		url = new URL(path, origin);
	} catch {
		url = new URL('/', origin);
	}
	if (url.origin !== origin) {
		url = new URL('/', origin);
	}
	if (await match(url)) {
		await goto(url);
	} else {
		window.location.assign(url.href);
	}
}
