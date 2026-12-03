<script lang="ts">
	import { getUser } from '#lib/auth.svelte.ts';
	import {
		getGithubProviderSettings,
		getSystemAlerts,
		renewServerCertificate,
		getNetworkSettings,
		updateNetworkSettings,
		getNatsSettings,
		updateNatsSettings,
		updateGithubProviderSettings,
		getZeroconfSettings,
		updateZeroconfSettings,
		rotateCa
	} from '#lib/api/index.ts';
	import { Actions, hasAnyAction, hasActionValue, ApiError } from '#lib/api/index.ts';
	import type { SystemAlert } from '#lib/api/index.ts';
	import { getOAuthSettings, updateOAuthSettings } from '#lib/api/oauth.ts';
	import type { OAuthSettingsResponse } from '#lib/api/oauth.ts';
	import { showSuccess, showError, clearError } from '#lib/notifications.svelte.ts';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import SystemServicesSettings from './SystemServicesSettings.svelte';
	import SurfaceReadPanel from '#lib/components/surfaces/SurfaceReadPanel.svelte';
	import { Callout, SectionCard, StatusBadge } from '#lib/components/ui/index.ts';
	import { FormFieldRow, FormFieldReadOnly, Input, Textarea, Checkbox, Select } from '#lib/components/forms/index.ts';
	import Button from '#lib/components/Button.svelte';
	import { createFormDraft } from '#lib/forms/draft.svelte.ts';
	import { getSurfaceReadModel, getSurfacesBySlot, loadSurfaceReadModels } from '#lib/surfaces/registry.svelte.ts';
	import { filterSurfacesByAction, shouldUseSurfaceRoute } from '#lib/surfaces/read-model.ts';

	// --- Network Settings ---
	let trustedProxiesText: string = $state('');
	let realIpHeader: string = $state('X-Forwarded-For');
	let sansText: string = $state('');
	let regenerateCert: boolean = $state(false);
	let httpsAddr: string = $state('[::]:8443');

	// --- TLS Certificate ---
	let tlsAlerts: SystemAlert[] = $state([]);
	let renewingCert: boolean = $state(false);

	// --- CA Certificate ---
	let showRotateCaConfirm: boolean = $state(false);
	let rotatingCa: boolean = $state(false);

	// --- NATS Settings ---
	let natsAvailable: boolean = $state(false);
	let natsCurrentUrl: string | null = $state(null);
	let natsUrlInput: string = $state('');
	let natsSaving: boolean = $state(false);
	let natsClearing: boolean = $state(false);

	// --- Global GitHub Provider Settings ---
	let githubProviderAvailable: boolean = $state(false);
	let githubProviderApiBaseUrl: string = $state('');
	let githubProviderAuthToken: string = $state('');
	let githubProviderHasAuthToken: boolean = $state(false);
	let githubProviderSaving: boolean = $state(false);

	// --- Zeroconf Settings ---
	let zeroconfAvailable: boolean = $state(false);
	let zeroconfEnabled: boolean = $state(false);
	let zeroconfCaFingerprint: string | null = $state(null);
	let zeroconfUrlOverride: string = $state('');
	let zeroconfPkiAddrOverride: string = $state('');
	let zeroconfSaving: boolean = $state(false);

	// --- Canonical Host ---
	let oauthSettings: OAuthSettingsResponse | null = $state(null);
	let canonicalHostSaving: boolean = $state(false);
	let showCanonicalHostConfirm: boolean = $state(false);

	type DraftCanonicalHost = { canonical_host: string | null };

	const canonicalHostDraft = createFormDraft<DraftCanonicalHost>({ canonical_host: null });

	const canonicalHostWarnings = $derived.by<string[]>(() => {
		const warnings = [
			'The login redirect URL changes for every OIDC provider — update the registered redirect URI at your IdP.',
			'All in-progress logins are cancelled.'
		];
		if (oauthSettings?.mcp_enabled && !canonicalHostDraft.draft.canonical_host) {
			warnings.push(
				'MCP OAuth is enabled and requires a canonical host — the controller will fail to start on its next restart until a host is set again or MCP is disabled.'
			);
		}
		return warnings;
	});

	// --- Loading ---
	let loading: boolean = $state(true);

	const belowSurfaces = $derived(
		filterSurfacesByAction(getSurfacesBySlot('settings.below.global'), (requiredAction) =>
			hasActionValue(getUser(), requiredAction)
		)
	);
	const belowSurfaceReads = $derived.by(() => {
		const result: Record<string, NonNullable<ReturnType<typeof getSurfaceReadModel>>> = {};
		for (const surface of belowSurfaces) {
			const read = getSurfaceReadModel(surface.surface_id);
			if (read) {
				result[surface.surface_id] = read;
			}
		}
		return result;
	});
	const useSurfaceBelowPanels = $derived(shouldUseSurfaceRoute(belowSurfaces, belowSurfaceReads));

	const canManageSystemServices = $derived(
		hasAnyAction(
			getUser(),
			Actions.SYSTEM_SERVICES_APPROVE,
			Actions.SYSTEM_SERVICES_REJECT,
			Actions.SYSTEM_SERVICES_DELETE,
			Actions.SYSTEM_SERVICES_UPDATE
		)
	);

	$effect(() => {
		loadGlobalSettings();
	});

	$effect(() => {
		if (belowSurfaces.length === 0) {
			return;
		}
		void loadSurfaceReadModels(belowSurfaces.map((surface) => surface.surface_id));
	});

	// Shows the friendly stale-ETag message when `e` is a 409 `if_match.stale` failure
	// (this tab's own missed ETag capture, or another editor's concurrent save) and
	// returns whether it did. Callers must call this LAST in the catch block — after
	// any other error handling — so the stale-ETag message is the one left showing in
	// the single-active-message notification store.
	function showErrorWithStaleEtagOverride(e: unknown, fallback: string): void {
		if (e instanceof ApiError && e.errorCode === 'if_match.stale') {
			showError('Settings changed since you loaded this page — please reload and try again');
			return;
		}
		showError(e instanceof Error ? e.message : fallback);
	}

	async function loadGlobalSettings() {
		loading = true;
		const results = await Promise.allSettled([
			getNetworkSettings(),
			getSystemAlerts(),
			getNatsSettings(),
			getZeroconfSettings(),
			getGithubProviderSettings(),
			getOAuthSettings()
		]);

		if (results[0].status === 'fulfilled') {
			const net = results[0].value.data;
			trustedProxiesText = net.trusted_proxies.join('\n');
			realIpHeader = net.real_ip_header;
			sansText = net.sans.join('\n');
			httpsAddr = net.https_addr;
		}
		if (results[1].status === 'fulfilled') {
			tlsAlerts = results[1].value.data.alerts.filter(
				(a) => a.id === 'server_cert_old_ca' || a.id === 'server_cert_expiring'
			);
		}
		if (results[2].status === 'fulfilled') {
			natsAvailable = true;
			natsCurrentUrl = results[2].value.data.url ?? null;
		} else {
			// 404 means the NATS feature is not compiled in — hide the section gracefully
			natsAvailable = false;
		}
		if (results[3].status === 'fulfilled') {
			zeroconfAvailable = true;
			const zc = results[3].value.data;
			zeroconfEnabled = zc.enabled;
			zeroconfCaFingerprint = zc.ca_fingerprint ?? null;
			zeroconfUrlOverride = zc.url ?? '';
			zeroconfPkiAddrOverride = zc.pki_addr ?? '';
		} else {
			// 404 means the zeroconf feature is not compiled in — hide the section gracefully
			zeroconfAvailable = false;
		}
		if (results[4].status === 'fulfilled') {
			githubProviderAvailable = true;
			const github = results[4].value.data;
			githubProviderApiBaseUrl = github.api_base_url ?? '';
			githubProviderAuthToken = github.auth_token ?? '';
			githubProviderHasAuthToken = github.has_auth_token;
		} else {
			githubProviderAvailable = false;
		}
		if (results[5].status === 'fulfilled') {
			oauthSettings = results[5].value;
			canonicalHostDraft.load({ canonical_host: oauthSettings.canonical_host ?? null });
		}

		loading = false;
	}

	// --- NATS Settings ---
	async function saveNatsUrl() {
		clearError();
		natsSaving = true;
		try {
			const { data: res } = await updateNatsSettings({ body: { url: natsUrlInput.trim() || null } });
			natsCurrentUrl = res.url ?? null;
			natsUrlInput = '';
			showSuccess('NATS URL updated. Changes take effect after the controller is restarted.');
		} catch (e) {
			showErrorWithStaleEtagOverride(e, 'Failed to save NATS URL');
		} finally {
			natsSaving = false;
		}
	}

	async function clearNatsUrl() {
		clearError();
		natsClearing = true;
		try {
			const { data: res } = await updateNatsSettings({ body: { url: null } });
			natsCurrentUrl = res.url ?? null;
			natsUrlInput = '';
			showSuccess('NATS URL cleared. Changes take effect after the controller is restarted.');
		} catch (e) {
			showErrorWithStaleEtagOverride(e, 'Failed to clear NATS URL');
		} finally {
			natsClearing = false;
		}
	}

	// --- Global GitHub Provider Settings ---
	async function saveGitHubProviderSettings() {
		clearError();
		githubProviderSaving = true;
		try {
			const { data: res } = await updateGithubProviderSettings({
				body: {
					auth_token: githubProviderAuthToken.trim(),
					api_base_url: githubProviderApiBaseUrl.trim()
				}
			});
			githubProviderApiBaseUrl = res.api_base_url ?? '';
			githubProviderAuthToken = res.auth_token ?? '';
			githubProviderHasAuthToken = res.has_auth_token;
			showSuccess('Global GitHub provider settings saved.');
		} catch (e) {
			showErrorWithStaleEtagOverride(e, 'Failed to save GitHub provider settings');
		} finally {
			githubProviderSaving = false;
		}
	}

	// --- Zeroconf Settings ---
	async function saveZeroconfSettings() {
		clearError();
		zeroconfSaving = true;
		try {
			const { data: res } = await updateZeroconfSettings({
				body: {
					enabled: zeroconfEnabled,
					url: zeroconfUrlOverride.trim() || undefined,
					pki_addr: zeroconfPkiAddrOverride.trim() || undefined
				}
			});
			zeroconfEnabled = res.enabled;
			zeroconfCaFingerprint = res.ca_fingerprint ?? null;
			zeroconfUrlOverride = res.url ?? '';
			zeroconfPkiAddrOverride = res.pki_addr ?? '';
			showSuccess(
				'Zero-configuration discovery settings saved. Changes take effect after the controller is restarted.'
			);
		} catch (e) {
			showErrorWithStaleEtagOverride(e, 'Failed to save zeroconf settings');
		} finally {
			zeroconfSaving = false;
		}
	}

	// --- Network Settings ---
	async function saveNetworkSettings() {
		clearError();
		try {
			const proxies = trustedProxiesText
				.split('\n')
				.map((s) => s.trim())
				.filter((s) => s.length > 0);
			const sans = sansText
				.split('\n')
				.map((s) => s.trim())
				.filter((s) => s.length > 0);
			const { data: res } = await updateNetworkSettings({
				body: {
					trusted_proxies: proxies,
					real_ip_header: realIpHeader,
					sans: sans,
					https_addr: httpsAddr,
					regenerate_cert: regenerateCert || undefined
				}
			});
			trustedProxiesText = res.trusted_proxies.join('\n');
			realIpHeader = res.real_ip_header;
			sansText = res.sans.join('\n');
			httpsAddr = res.https_addr;
			regenerateCert = false;
			if (res.cert_regenerated) {
				showSuccess('Network settings saved. Server certificate regenerated.');
			} else {
				showSuccess('Network settings saved.');
			}
		} catch (e) {
			showErrorWithStaleEtagOverride(e, 'Failed to save network settings');
		}
	}

	// --- Canonical Host ---
	function requestSaveCanonicalHost() {
		clearError();
		// The Save button is only enabled when the draft is dirty, so newValue !== oldValue
		// always holds here — always confirm, including the unset→set transition, where the
		// OIDC redirect-URL and in-progress-login warnings matter most.
		showCanonicalHostConfirm = true;
	}

	async function saveCanonicalHost() {
		showCanonicalHostConfirm = false;
		canonicalHostSaving = true;
		try {
			const value = canonicalHostDraft.draft.canonical_host;
			const res = await updateOAuthSettings({ canonical_host: value ?? '' });
			oauthSettings = res;
			canonicalHostDraft.commit({ canonical_host: res.canonical_host ?? null });
			showSuccess('Canonical host saved.');
		} catch (e) {
			showErrorWithStaleEtagOverride(e, 'Failed to save canonical host');
		} finally {
			canonicalHostSaving = false;
		}
	}

	// --- CA Certificate ---
	async function handleRotateCa() {
		showRotateCaConfirm = false;
		rotatingCa = true;
		try {
			await rotateCa();
			showSuccess('CA certificate rotated. All agents must re-enroll.');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to rotate CA certificate');
		} finally {
			rotatingCa = false;
		}
	}

	// --- Server Certificate ---
	async function handleRenewServerCert() {
		clearError();
		renewingCert = true;
		try {
			await renewServerCertificate();
			tlsAlerts = tlsAlerts.filter((a) => a.id !== 'server_cert_old_ca' && a.id !== 'server_cert_expiring');
			showSuccess('Server certificate renewed successfully.');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to renew server certificate');
		} finally {
			renewingCert = false;
		}
	}
</script>

{#if loading}
	<SectionCard title="Global Settings" description="Loading controller-wide configuration panels.">
		<p class="text-sm text-[var(--text-secondary)]">Loading global settings...</p>
	</SectionCard>
{:else}
	<!-- Section 1: Global GitHub Provider -->
	{#if githubProviderAvailable}
		<SectionCard
			title="GitHub Provider"
			description="Shared GitHub settings for controller-managed global plugins such as Dashboard Icons."
		>
			<div class="mb-4 grid gap-3 md:grid-cols-2" data-ui="github-provider-summary">
				<article class="rounded-card border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2">
					<p class="text-nav-section uppercase tracking-eyebrow text-[var(--text-secondary)]">Request mode</p>
					<p class="mt-1 text-sm font-semibold text-[var(--text-primary)]">
						{githubProviderHasAuthToken ? 'Authenticated' : 'Anonymous fallback'}
					</p>
				</article>
				<article class="rounded-card border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2">
					<p class="text-nav-section uppercase tracking-eyebrow text-[var(--text-secondary)]">API endpoint</p>
					<p class="mt-1 break-all font-mono text-sm text-[var(--text-secondary)]">
						{githubProviderApiBaseUrl || 'https://api.github.com'}
					</p>
				</article>
			</div>

			<div class="mb-4 space-y-3">
				<Callout
					tone="info"
					title="Global plugins only"
					message="These credentials are used only by controller-managed global plugins. Tenant-scoped release plugins keep using their own plugin configuration."
				/>
				<Callout
					tone="warning"
					title="Anonymous fallback stays available"
					message="Leaving the token blank keeps GitHub access unauthenticated. Setting a token improves the shared rate-limit budget for global plugin traffic."
				/>
			</div>

			<div class="space-y-4">
				<FormFieldRow
					label="API Base URL"
					hint="Optional. Leave blank to use the public GitHub API. Use a full HTTPS API base URL for GitHub Enterprise."
					inputId="global-github-provider-api-base-url"
				>
					<Input
						id="global-github-provider-api-base-url"
						type="text"
						class="font-mono"
						placeholder="https://ghe.example.com/api/v3"
						bind:value={githubProviderApiBaseUrl}
					/>
				</FormFieldRow>

				<FormFieldRow
					label="Auth Token"
					hint="Optional. Keep the masked value to preserve the current token, replace it to rotate, or clear the field to remove it."
					inputId="global-github-provider-auth-token"
				>
					<Input
						id="global-github-provider-auth-token"
						type="password"
						class="font-mono"
						placeholder="Leave blank for anonymous requests"
						bind:value={githubProviderAuthToken}
					/>
				</FormFieldRow>

				<div class="flex flex-wrap gap-2 justify-end">
					<Button variant="primary" loading={githubProviderSaving} onclick={saveGitHubProviderSettings}>Save</Button>
				</div>
			</div>
		</SectionCard>
	{/if}

	<!-- Section 2: NATS Configuration -->
	{#if natsAvailable}
		<SectionCard title="NATS Configuration">
			<div class="space-y-4">
				<p class="text-sm text-[var(--text-secondary)]">
					Configure the NATS server URL used for inter-service messaging. The URL may include embedded credentials (e.g.
					<code>nats://user:password@host:4222</code>).
				</p>

				<Callout
					tone="info"
					title="Requires restart"
					message="Changes to the NATS URL take effect after the controller is restarted."
				/>

				<FormFieldReadOnly label="Current URL" mono value={natsCurrentUrl ?? '— not configured —'} />

				<FormFieldRow label="New NATS URL" inputId="global-nats-url">
					<Input
						id="global-nats-url"
						type="text"
						class="font-mono"
						placeholder="nats://host:4222"
						bind:value={natsUrlInput}
					/>
				</FormFieldRow>

				<div class="flex gap-2 justify-end">
					<Button variant="primary" loading={natsSaving} disabled={!natsUrlInput.trim()} onclick={saveNatsUrl}>
						Save
					</Button>
					{#if natsCurrentUrl}
						<Button variant="danger" loading={natsClearing} onclick={clearNatsUrl}>Clear</Button>
					{/if}
				</div>
			</div>
		</SectionCard>
	{/if}

	<!-- Section 3: Zero-Configuration Discovery -->
	{#if zeroconfAvailable}
		<SectionCard title="Zero-Configuration Discovery">
			<div class="space-y-4">
				<p class="text-sm text-[var(--text-secondary)]">
					When enabled, the controller advertises itself on the local network via mDNS (Bonjour/Avahi), allowing agents
					to discover and enroll without manual URL configuration. Use the override fields below for reverse proxy or
					split-network deployments where the advertised addresses differ from the controller's local addresses.
				</p>

				<Callout
					tone="info"
					title="Requires restart"
					message="Changes to these settings take effect after the controller is restarted."
				/>

				<FormFieldRow label="mDNS Advertising" inputId="global-zeroconf-enabled" hint="Enable mDNS advertising">
					<div class="flex items-center gap-2">
						<Checkbox id="global-zeroconf-enabled" bind:checked={zeroconfEnabled} />
						<StatusBadge tone="warning" label="Requires restart" />
					</div>
				</FormFieldRow>

				{#if zeroconfCaFingerprint}
					<FormFieldReadOnly label="CA Fingerprint" mono value={zeroconfCaFingerprint} />
				{/if}

				<FormFieldRow label="URL Override" inputId="global-zeroconf-url-override">
					<Input
						id="global-zeroconf-url-override"
						type="text"
						class="font-mono"
						placeholder="https://proxy.example.com:443"
						bind:value={zeroconfUrlOverride}
					/>
				</FormFieldRow>

				<FormFieldRow label="PKI Address Override" inputId="global-zeroconf-pki-addr-override">
					<Input
						id="global-zeroconf-pki-addr-override"
						type="text"
						class="font-mono"
						placeholder="http://pki.local:8080"
						bind:value={zeroconfPkiAddrOverride}
					/>
				</FormFieldRow>

				<div class="flex justify-end">
					<Button variant="primary" loading={zeroconfSaving} onclick={saveZeroconfSettings}>Save</Button>
				</div>
			</div>
		</SectionCard>
	{/if}

	<!-- Section 4: Network Settings -->
	<SectionCard title="Network Settings">
		<p class="mb-4 text-sm text-[var(--text-secondary)]">
			Configure reverse proxy trust, client IP detection, and listen addresses. Changes to listen addresses require a
			restart to take effect.
		</p>

		<FormFieldRow label="Trusted Proxies" hint="One IP/CIDR per line." inputId="global-trusted-proxies">
			<Textarea
				id="global-trusted-proxies"
				rows={3}
				placeholder="e.g. 10.0.0.0/8&#10;192.168.1.1"
				bind:value={trustedProxiesText}
			/>
		</FormFieldRow>

		<FormFieldRow label="Real IP Header" inputId="global-real-ip-header">
			<Select
				id="global-real-ip-header"
				bind:value={realIpHeader}
				options={[
					{ value: 'X-Forwarded-For', label: 'X-Forwarded-For' },
					{ value: 'Forwarded', label: 'Forwarded (RFC 7239)' },
					{ value: 'X-Real-Ip', label: 'X-Real-Ip' },
					{ value: 'CF-Connecting-IP', label: 'CF-Connecting-IP' },
					{ value: 'True-Client-IP', label: 'True-Client-IP' }
				]}
			/>
		</FormFieldRow>

		<FormFieldRow
			label="Certificate SANs"
			hint="One IP or DNS name per line. Auto-detected on first startup; changes replace the full list."
			inputId="global-certificate-sans"
		>
			<Textarea
				id="global-certificate-sans"
				rows={3}
				placeholder="e.g. controller.local&#10;192.168.1.100"
				bind:value={sansText}
			/>
		</FormFieldRow>

		<FormFieldRow
			label="Regenerate Certificate"
			inputId="global-regenerate-cert"
			hint="Regenerate server certificate after update"
		>
			<Checkbox id="global-regenerate-cert" bind:checked={regenerateCert} />
		</FormFieldRow>

		<FormFieldRow label="HTTPS Listen Address" inputId="global-https-addr">
			<div class="space-y-2">
				<div><StatusBadge tone="warning" label="Requires restart" /></div>
				<Input id="global-https-addr" type="text" bind:value={httpsAddr} />
			</div>
		</FormFieldRow>

		<div class="flex justify-end">
			<Button variant="primary" onclick={saveNetworkSettings}>Save</Button>
		</div>
	</SectionCard>

	<!-- Section 4b: Canonical Host -->
	<SectionCard title="Canonical Host" description="Canonical external URL of this Uptrakit instance.">
		<FormFieldRow
			label="Canonical host"
			hint="Bare host, optionally with port (e.g. uptrakit.example.com). Used for MCP OAuth and as the pinned OIDC login redirect origin."
			inputId="canonical-host"
		>
			<Input
				id="canonical-host"
				type="text"
				value={canonicalHostDraft.draft.canonical_host ?? ''}
				placeholder="uptrakit.example.com"
				disabled={canonicalHostSaving}
				oninput={(e) => {
					const v = (e.currentTarget as HTMLInputElement).value.trim();
					canonicalHostDraft.update('canonical_host', v === '' ? null : v);
				}}
			/>
		</FormFieldRow>

		<div class="flex gap-2 justify-end">
			<Button
				variant="primary"
				disabled={!canonicalHostDraft.isDirty || canonicalHostSaving}
				loading={canonicalHostSaving}
				onclick={requestSaveCanonicalHost}
			>
				Save
			</Button>
			{#if canonicalHostDraft.isDirty}
				<Button variant="ghost" disabled={canonicalHostSaving} onclick={() => canonicalHostDraft.discard()}>
					Discard
				</Button>
			{/if}
		</div>
	</SectionCard>

	{#if showCanonicalHostConfirm}
		<ConfirmDialog
			title="Change canonical host"
			messagePrefix="Change the canonical host to"
			entityName={canonicalHostDraft.draft.canonical_host || '(empty)'}
			confirmLabel="Change"
			warnings={canonicalHostWarnings}
			onconfirm={() => void saveCanonicalHost()}
			oncancel={() => (showCanonicalHostConfirm = false)}
		/>
	{/if}

	<!-- Section 5: Controller TLS Certificate -->
	<SectionCard title="Controller TLS Certificate">
		<p class="mb-4 text-sm text-[var(--text-secondary)]">
			The controller's HTTPS certificate is automatically renewed before expiration. You can manually renew it here to
			re-issue under the current active CA.
		</p>

		{#if tlsAlerts.length > 0}
			{#each tlsAlerts as alert (alert.id)}
				<Callout tone={alert.severity === 'warning' ? 'warning' : 'info'} message={alert.message} />
			{/each}
		{/if}

		<div class="flex justify-end">
			<Button variant="primary" loading={renewingCert} onclick={handleRenewServerCert}>Renew Server Certificate</Button>
		</div>
	</SectionCard>

	<!-- Section 6: System Services -->
	{#if canManageSystemServices}
		<SystemServicesSettings onSuccess={showSuccess} onError={showError} />
	{/if}

	<!-- Section 7: CA Certificate -->
	<SectionCard title="CA Certificate">
		<p class="mb-4 text-sm text-[var(--text-secondary)]">
			Rotate the root CA certificate used to sign all agent and server certificates. This will invalidate all currently
			issued certificates and require all agents to re-enroll.
		</p>
		<div class="flex justify-end">
			<Button variant="danger" loading={rotatingCa} onclick={() => (showRotateCaConfirm = true)}>Rotate CA</Button>
		</div>
	</SectionCard>

	{#if showRotateCaConfirm}
		<ConfirmDialog
			title="Rotate CA Certificate"
			messagePrefix="This will invalidate all existing agent certificates and require re-enrollment of"
			entityName="all agents. Are you sure?"
			confirmLabel="Rotate CA"
			confirmDisabled={rotatingCa}
			onconfirm={handleRotateCa}
			oncancel={() => (showRotateCaConfirm = false)}
		/>
	{/if}

	<!-- Extension panels positioned below global settings -->
	{#if useSurfaceBelowPanels}
		{#each belowSurfaces as surface (surface.surface_id)}
			<SectionCard title={surface.label}>
				<SurfaceReadPanel {surface} read={belowSurfaceReads[surface.surface_id]} />
			</SectionCard>
		{/each}
	{/if}
{/if}
