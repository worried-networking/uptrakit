import { svelte } from '@sveltejs/vite-plugin-svelte';
import { fileURLToPath, URL } from 'url';
import { defineConfig } from 'vitest/config';

export default defineConfig({
	plugins: [
		// SvelteKit 3 has no svelte.config.js; the component compiler needs no extra
		// options here (Svelte 5 strips `lang="ts"` natively), so opt out of the lookup.
		svelte({ configFile: false })
	],
	resolve: {
		// Force browser entry points so Svelte's client runtime is used in jsdom
		// (prevents "mount() is not available on the server" errors).
		conditions: ['browser'],
		alias: {
			// Stub SvelteKit virtual modules that don't exist in jsdom
			'$app/state': fileURLToPath(new URL('./src/lib/test-mocks/app-state.svelte.ts', import.meta.url)),
			'$app/navigation': fileURLToPath(new URL('./src/lib/test-mocks/app-navigation.ts', import.meta.url)),
			'$app/paths': fileURLToPath(new URL('./src/lib/test-mocks/app-paths.ts', import.meta.url))
		}
	},
	test: {
		environment: 'jsdom',
		environmentOptions: {
			jsdom: {
				// Set a real origin so that hey-api's `new Request(url, init)` can
				// resolve relative base URLs (undici requires an absolute URL).
				url: 'http://localhost/'
			}
		},
		// Expose vitest globals (describe, it, expect, vi, etc.) so that
		// @testing-library/jest-dom can call expect.extend() on import.
		globals: true,
		setupFiles: ['./src/test-setup.ts'],
		// Exclude Playwright E2E tests — they are run separately via `npm run test:e2e`.
		exclude: ['tests/e2e/**', 'node_modules/**'],
		coverage: {
			provider: 'v8',
			include: ['src/lib/**', 'src/theme/**', 'vite-plugins/**'],
			exclude: [
				'src/lib/**/*.test.ts',
				'src/lib/**/*.test.svelte',
				'src/theme/**/*.test.ts',
				'vite-plugins/**/*.test.ts'
			],
			thresholds: {
				lines: 70,
				branches: 65,
				functions: 70
			}
		}
	}
});
