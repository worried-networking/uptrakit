import adapter from '@sveltejs/adapter-static';
import tailwindcss from '@tailwindcss/vite';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';
import { themeTokensPlugin } from './vite-plugins/theme-tokens.ts';

export default defineConfig(({ command, isPreview }) => {
	// CSP is applied to production output only. `vite preview` serves the
	// production build, so it keeps production semantics (CSP on).
	const dev = command === 'serve' && !isPreview;

	return {
		plugins: [
			themeTokensPlugin(),
			tailwindcss(),
			sveltekit({
				adapter: adapter({ fallback: 'index.html' }),
				csp: dev
					? undefined
					: {
							// Hash mode: SvelteKit computes sha256 hashes for every inline script it
							// generates (hydration data, module init, etc.) as well as any inline
							// scripts written directly in app.html (e.g. the theme-init snippet).
							// This replaces the hand-crafted hash in the app.html <meta> tag and
							// keeps the policy correct across builds without 'unsafe-inline'.
							mode: 'hash',
							directives: {
								'default-src': ['self'],
								'script-src': ['self'],
								// Tailwind/Skeleton inject critical styles inline; 'unsafe-inline'
								// for styles is acceptable — style injection cannot exfiltrate data
								// or execute code the way inline scripts can.
								'style-src': ['self', 'unsafe-inline'],
								// Allow any HTTPS image source so admin-configured OIDC provider
								// logos can be displayed. URLs are validated as HTTPS-only via
								// isValidLogoUrl() before use. See docs/security/auth-and-authorization.md.
								// 'data:' is required for @tailwindcss/forms checkbox/radio SVG
								// indicators (checkmark, indeterminate dash, radio dot).
								'img-src': ['self', 'https:', 'data:'],
								'connect-src': ['self'],
								'font-src': ['self'],
								'object-src': ['none'],
								'base-uri': ['self'],
								'form-action': ['self']
							}
						}
			})
		],
		build: {
			modulePreload: {
				// The polyfill injects scripts via blob: URLs, which would require
				// 'blob:' in script-src and weaken the CSP. All browsers that can run
				// this app support <link rel="modulepreload"> natively.
				polyfill: false
			}
		},
		server: {
			proxy: {
				'/api': {
					target: 'https://localhost:8443',
					secure: false
				},
				'/oauth': {
					target: 'https://localhost:8443',
					secure: false
				}
			}
		}
	};
});
