// Vitest stub for SvelteKit's `$app/paths` (aliased in vitest.config.ts); the real
// module only exists inside a SvelteKit build. Export only what source code imports.
//
// `match` reports every path as an app route, mirroring the no-op `goto` stub so
// component tests keep the client-side navigation branch. Tests that exercise the
// non-route branch mock this module and return `null` for the paths they care about.
export async function match(url: URL | string): Promise<{ id: string; params: Record<string, string> } | null> {
	return { id: new URL(url, 'http://localhost/').pathname, params: {} };
}
