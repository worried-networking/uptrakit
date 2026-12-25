<script lang="ts">
	import { onMount } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import {
		listPluginConfigs,
		createPluginConfig,
		updatePluginConfig,
		deletePluginConfig,
		discoverPluginConfig,
		listTenantDiscoveryAllowlist,
		addTenantDiscoveryAllowlistEntry,
		removeTenantDiscoveryAllowlistEntry,
		listPluginTypes,
		batchPluginConfigs,
		listPluginTypeSettings,
		upsertPluginTypeSettings,
		deletePluginTypeSettings,
		testPluginConfig,
		listInstancePlugins,
		setInstancePluginEnabled,
		upsertInstancePluginConfig
	} from '#lib/api/index.ts';
	import { formatDate } from '#lib/utils.ts';
	import { showSuccess, showError } from '#lib/notifications.svelte.ts';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import BatchActionBar from '#lib/components/BatchActionBar.svelte';
	import BatchResultDialog from '#lib/components/BatchResultDialog.svelte';
	import { getUser } from '#lib/auth.svelte.ts';
	import { Actions, PluginCapability, hasAction, hasAnyAction } from '#lib/api/index.ts';
	import {
		Callout,
		DataTable,
		ModalShell,
		SectionCard,
		StatusBadge,
		TableFooterBar,
		type DataTableColumn
	} from '#lib/components/ui/index.ts';
	import { FormFieldRow, Input, Textarea, Checkbox, Select } from '#lib/components/forms/index.ts';
	import Button from '#lib/components/Button.svelte';
	import type { FormField, SelectOption } from '#lib/api/index.ts';
	import type {
		PluginConfigResponse,
		TenantDiscoveryAllowlistEntry,
		PluginTypeInfo,
		PluginTypeSettingsResponse,
		BatchActionResponse,
		TestPluginConfigResponse,
		InstancePluginSummary
	} from '#lib/api/index.ts';

	const canViewConfigs = $derived(hasAction(getUser(), Actions.SOFTWARE_READ));
	const canManageConfigs = $derived(hasAction(getUser(), Actions.COMMANDS_MANAGE));
	const canTriggerDiscovery = $derived(hasAction(getUser(), Actions.CHECKS_TRIGGER));
	const canManageAllowlist = $derived(hasAction(getUser(), Actions.SOFTWARE_UPDATE));
	const canViewTypeSettings = $derived(hasAnyAction(getUser(), Actions.SETTINGS_READ, Actions.SYSTEM_SETTINGS_MANAGE));
	const canManageGlobalSettings = $derived(hasAction(getUser(), Actions.SYSTEM_SETTINGS_MANAGE));
	const canTest = $derived(hasAction(getUser(), Actions.PLUGIN_CONFIGS_TRIGGER));

	// Plugin types
	let pluginTypes: PluginTypeInfo[] = $state([]);
	const configurablePluginTypes = $derived(pluginTypes.filter((t) => t.supports_plugin_configs));
	const discoveryPluginTypes = $derived(
		pluginTypes.filter((t) => t.capabilities.includes(PluginCapability.DISCOVER_LOCAL_SOFTWARE))
	);

	// Plugin configs state
	let configs: PluginConfigResponse[] = $state([]);
	let configsLoading: boolean = $state(true);
	let configsError: string | null = $state(null);
	let configsCurrentPage: number = $state(1);
	let configsTotalPages: number = $state(1);
	let configsTotal: number = $state(0);
	let showConfigModal: boolean = $state(false);
	let editingConfig: PluginConfigResponse | null = $state(null);
	let configForm = $state({ name: '', plugin_type: '', config: '{}', enabled: true });
	let configDeleteConfirm: { id: string; name: string } | null = $state(null);
	let discoveringId: string | null = $state(null);
	let showJsonEditor: boolean = $state(false);
	let configNameError: string = $state('');
	let configPluginTypeError: string = $state('');
	let configJsonError: string = $state('');
	let configFieldErrors: Record<string, string> = $state({});

	// Config test state
	let configTesting: boolean = $state(false);
	let configTestResult: TestPluginConfigResponse | null = $state(null);

	// Discovery allowlist state
	let allowlist: TenantDiscoveryAllowlistEntry[] = $state([]);
	let allowlistLoading: boolean = $state(true);
	let allowlistError: string | null = $state(null);
	let showAllowlistModal: boolean = $state(false);
	let allowlistForm = $state({ plugin_type: '' });
	let allowlistPluginTypeError: string = $state('');
	let allowlistDeleteConfirm: { id: string; plugin_type: string } | null = $state(null);

	// Plugin type settings state
	let typeSettings: PluginTypeSettingsResponse[] = $state([]);
	let typeSettingsLoading: boolean = $state(true);
	let typeSettingsError: string | null = $state(null);
	let editingTypeSettingsType: string | null = $state(null);
	let showTypeSettingsModal: boolean = $state(false);
	let typeSettingsFormValues: Record<string, string> = $state({});
	let typeSettingsFieldErrors: Record<string, string> = $state({});
	let typeSettingsResetConfirm: string | null = $state(null);

	const typeSettingsPluginTypes = $derived(pluginTypes.filter((t) => (t.type_settings_form_fields ?? []).length > 0));

	// Instance plugins state
	let instancePlugins: InstancePluginSummary[] = $state([]);
	let instancePluginsLoading: boolean = $state(true);
	let instancePluginsError: string | null = $state(null);
	let instancePluginToggleConfirm: {
		plugin_type: string;
		display_name: string;
		next_enabled: boolean;
	} | null = $state(null);
	let editingInstancePluginType: string | null = $state(null);
	let showInstancePluginConfigModal: boolean = $state(false);
	let instancePluginFormValues: Record<string, string> = $state({});
	let instancePluginFieldErrors: Record<string, string> = $state({});
	let instancePluginModalFields: FormField[] = $state([]);

	// Batch state — plugin configs
	let configSelectedIds = new SvelteSet<string>();
	let configBatchConfirmAction: string | null = $state(null);
	let configBatchResult: BatchActionResponse | null = $state(null);
	let configBatchSubmitting: boolean = $state(false);

	const configBatchActions: { id: string; label: string; destructive?: boolean }[] = [
		{ id: 'delete', label: 'Delete', destructive: true }
	];

	onMount(() => {
		if (canViewConfigs || canViewTypeSettings) {
			void loadPluginTypes();
		}
		if (canViewConfigs) {
			loadConfigs();
			loadAllowlist();
		}
		if (canViewTypeSettings) {
			loadTypeSettings();
		}
		if (canManageGlobalSettings) {
			void loadInstancePlugins();
		}
	});

	async function loadInstancePlugins() {
		instancePluginsLoading = true;
		instancePluginsError = null;
		try {
			const { data } = await listInstancePlugins();
			instancePlugins = data;
		} catch (e) {
			instancePluginsError = e instanceof Error ? e.message : 'Failed to load instance plugins';
			showError(instancePluginsError);
		} finally {
			instancePluginsLoading = false;
		}
	}

	async function loadPluginTypes() {
		try {
			const { data: types } = await listPluginTypes();
			pluginTypes = types;
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to load plugin types');
		}
	}

	async function loadConfigs() {
		configsLoading = true;
		configsError = null;
		try {
			const { data: res } = await listPluginConfigs({ query: { page: configsCurrentPage } });
			configs = res.items;
			configsCurrentPage = res.page;
			configsTotalPages = res.total_pages;
			configsTotal = res.total;
			syncConfigSelectionToVisibleRows(res.items);
		} catch (e) {
			configsError = e instanceof Error ? e.message : 'Failed to load plugin configs';
			showError(configsError);
		} finally {
			configsLoading = false;
		}
	}

	async function loadAllowlist() {
		allowlistLoading = true;
		allowlistError = null;
		try {
			const { data: allowlistData } = await listTenantDiscoveryAllowlist();
			allowlist = allowlistData;
		} catch (e) {
			allowlistError = e instanceof Error ? e.message : 'Failed to load discovery allowlist';
			showError(allowlistError);
		} finally {
			allowlistLoading = false;
		}
	}

	async function loadTypeSettings() {
		typeSettingsLoading = true;
		typeSettingsError = null;
		try {
			const { data: ts } = await listPluginTypeSettings();
			typeSettings = ts;
		} catch (e) {
			typeSettingsError = e instanceof Error ? e.message : 'Failed to load plugin type settings';
			showError(typeSettingsError);
		} finally {
			typeSettingsLoading = false;
		}
	}

	function sampleConfigJson(pluginType: string): string {
		const t = pluginTypes.find((pt) => pt.plugin_type === pluginType);
		return t ? JSON.stringify(t.sample_config, null, 2) : '{}';
	}

	function getFormFields(pluginType: string): FormField[] {
		const t = pluginTypes.find((pt) => pt.plugin_type === pluginType);
		return (t?.config_form_fields ?? []) as FormField[];
	}

	const currentFormFields = $derived(getFormFields(configForm.plugin_type));
	const hasFormFields = $derived(currentFormFields.length > 0);

	function flattenConfig(config: Record<string, unknown>, fields: FormField[]): Record<string, string> {
		const result: Record<string, string> = {};
		for (const field of fields) {
			const parts = field.key.split('.');
			let val: unknown = config;
			for (const part of parts) {
				if (val == null || typeof val !== 'object') {
					val = undefined;
					break;
				}
				const jsonKey = part.startsWith('_') ? part.slice(1) : part;
				val = (val as Record<string, unknown>)[jsonKey];
			}
			if (val === undefined || val === null) {
				result[field.key] = field.default_value ?? '';
			} else if (field.field_type === 'toggle') {
				result[field.key] = val ? 'true' : '';
			} else if (Array.isArray(val)) {
				result[field.key] = val.join('\n');
			} else {
				result[field.key] = String(val);
			}
		}
		return result;
	}

	function unflattenConfig(formValues: Record<string, string>, fields: FormField[]): Record<string, unknown> {
		const result: Record<string, unknown> = {};
		for (const field of fields) {
			// A sensitive field currently hidden by visible_when (e.g. the Basic-auth
			// password after switching to Bearer) must not be resubmitted — its stale
			// value sits inert in the form store. Visible sensitive fields ARE kept:
			// the "***" sentinel echo is the designed unchanged-secret mechanism.
			if (field.sensitive && !isFieldVisible(field, formValues)) continue;
			const raw = formValues[field.key] ?? '';
			if (raw === '' && !field.required && field.field_type !== 'toggle') continue;
			let value: unknown;
			if (field.field_type === 'toggle') {
				value = raw === 'true';
			} else if (field.list) {
				value = raw
					.split('\n')
					.map((s) => s.trim())
					.filter((s) => s.length > 0);
				if ((value as string[]).length === 0) continue;
			} else {
				value = raw;
			}
			const parts = field.key.split('.');
			if (parts.length === 1) {
				result[parts[0]] = value;
			} else {
				let target = result;
				for (let i = 0; i < parts.length - 1; i++) {
					const key = parts[i].startsWith('_') ? parts[i].slice(1) : parts[i];
					if (target[key] == null || typeof target[key] !== 'object') target[key] = {};
					target = target[key] as Record<string, unknown>;
				}
				const lastKey = parts[parts.length - 1];
				const jsonKey = lastKey.startsWith('_') ? lastKey.slice(1) : lastKey;
				target[jsonKey] = value;
			}
		}
		for (const key of Object.keys(result)) {
			const val = result[key];
			if (typeof val === 'object' && val !== null && !Array.isArray(val)) {
				const obj = val as Record<string, unknown>;
				const nonEmpty = Object.values(obj).some((v) => v !== '' && v !== undefined);
				if (!nonEmpty) delete result[key];
			}
		}
		return result;
	}

	let formValues: Record<string, string> = $state({});

	function isFieldVisible(field: FormField, values: Record<string, string> = formValues): boolean {
		if (!field.visible_when) return true;
		const controlValue = values[field.visible_when.field] ?? '';
		return field.visible_when.values.includes(controlValue);
	}

	function resolvedOptions(field: FormField): SelectOption[] {
		return field.options ?? [];
	}

	function clearConfigFieldError(fieldKey: string) {
		if (!(fieldKey in configFieldErrors)) return;
		const next = { ...configFieldErrors };
		delete next[fieldKey];
		configFieldErrors = next;
	}

	function clearTypeSettingsFieldError(fieldKey: string) {
		if (!(fieldKey in typeSettingsFieldErrors)) return;
		const next = { ...typeSettingsFieldErrors };
		delete next[fieldKey];
		typeSettingsFieldErrors = next;
	}

	function clearInstancePluginFieldError(fieldKey: string) {
		if (!(fieldKey in instancePluginFieldErrors)) return;
		const next = { ...instancePluginFieldErrors };
		delete next[fieldKey];
		instancePluginFieldErrors = next;
	}

	function clearConfigValidation() {
		configNameError = '';
		configPluginTypeError = '';
		configJsonError = '';
		configFieldErrors = {};
	}

	function requiredFieldErrors(fields: FormField[], values: Record<string, string>): Record<string, string> {
		const errors: Record<string, string> = {};
		for (const field of fields) {
			if (!field.required || !isFieldVisible(field, values)) continue;
			if (field.field_type === 'toggle') continue;
			const raw = values[field.key] ?? '';
			const hasValue = field.list
				? raw
						.split('\n')
						.map((s) => s.trim())
						.some((s) => s.length > 0)
				: raw.trim().length > 0;
			if (!hasValue) {
				errors[field.key] = `${field.label} is required.`;
			}
		}
		return errors;
	}

	function openCreateConfig() {
		editingConfig = null;
		const firstType = configurablePluginTypes[0]?.plugin_type ?? '';
		const fields = getFormFields(firstType);
		configForm = { name: '', plugin_type: firstType, config: sampleConfigJson(firstType), enabled: true };
		formValues = flattenConfig({}, fields);
		showJsonEditor = false;
		configTestResult = null;
		clearConfigValidation();
		showConfigModal = true;
	}

	function openEditConfig(config: PluginConfigResponse) {
		editingConfig = config;
		const fields = getFormFields(config.plugin_type);
		configForm = {
			name: config.name,
			plugin_type: config.plugin_type,
			config: JSON.stringify(config.config, null, 2),
			enabled: config.enabled
		};
		formValues = flattenConfig(config.config as Record<string, unknown>, fields);
		showJsonEditor = false;
		configTestResult = null;
		clearConfigValidation();
		showConfigModal = true;
	}

	function closeConfigModal() {
		showConfigModal = false;
		editingConfig = null;
		clearConfigValidation();
	}

	function handleConfigPageChange(page: number) {
		if (page === configsCurrentPage) return;
		configSelectedIds.clear();
		configBatchConfirmAction = null;
		configsCurrentPage = page;
		void loadConfigs();
	}

	async function saveConfig() {
		clearConfigValidation();
		let hasBlockingErrors = false;
		if (!configForm.name.trim()) {
			configNameError = 'Name is required.';
			hasBlockingErrors = true;
		}
		if (!editingConfig && !configForm.plugin_type.trim()) {
			configPluginTypeError = 'Plugin type is required.';
			hasBlockingErrors = true;
		}

		let parsedConfig: Record<string, unknown> = {};
		if (hasFormFields && !showJsonEditor) {
			const fieldErrors = requiredFieldErrors(currentFormFields, formValues);
			if (Object.keys(fieldErrors).length > 0) {
				configFieldErrors = fieldErrors;
				hasBlockingErrors = true;
			}
		} else {
			try {
				parsedConfig = JSON.parse(configForm.config || '{}');
			} catch {
				configJsonError = 'Config must be valid JSON';
				hasBlockingErrors = true;
			}
			if (hasFormFields && !hasBlockingErrors) {
				const flattened = flattenConfig(parsedConfig, currentFormFields);
				const fieldErrors = requiredFieldErrors(currentFormFields, flattened);
				if (Object.keys(fieldErrors).length > 0) {
					configFieldErrors = fieldErrors;
					if (showJsonEditor) {
						const [firstError] = Object.values(fieldErrors);
						configJsonError = firstError ?? 'Required fields are missing.';
					}
					hasBlockingErrors = true;
				}
			}
		}

		if (hasBlockingErrors) {
			return;
		}

		if (hasFormFields && !showJsonEditor) {
			parsedConfig = unflattenConfig(formValues, currentFormFields);
		}
		try {
			if (editingConfig) {
				const { data: updated } = await updatePluginConfig({
					path: { id: editingConfig.id },
					body: {
						name: configForm.name || undefined,
						config: parsedConfig,
						enabled: configForm.enabled
					}
				});
				configs = configs.map((c) => (c.id === editingConfig!.id ? updated : c));
				showSuccess('Plugin config updated.');
			} else {
				const { data: created } = await createPluginConfig({
					body: {
						name: configForm.name,
						plugin_type: configForm.plugin_type,
						config: parsedConfig,
						enabled: configForm.enabled
					}
				});
				configs = [...configs, created];
				showSuccess('Plugin config created.');
			}
			closeConfigModal();
			await loadConfigs();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to save plugin config');
		}
	}

	async function executeDeleteConfig() {
		if (!configDeleteConfirm) return;
		const { id } = configDeleteConfirm;
		configDeleteConfirm = null;
		try {
			await deletePluginConfig({ path: { id } });
			showSuccess('Plugin config deleted.');
			await loadConfigs();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to delete plugin config');
		}
	}

	async function triggerDiscover(config: PluginConfigResponse) {
		discoveringId = config.id;
		try {
			const { data: res } = await discoverPluginConfig({ path: { id: config.id } });
			showSuccess(`Discovery triggered — ${res.plugins_queued} plugin(s) queued`);
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to trigger discovery');
		} finally {
			discoveringId = null;
		}
	}

	async function testCurrentConfig() {
		let parsedConfig: Record<string, unknown>;
		if (hasFormFields && !showJsonEditor) {
			parsedConfig = unflattenConfig(formValues, currentFormFields);
		} else {
			try {
				parsedConfig = JSON.parse(configForm.config || '{}');
			} catch {
				showError('Config must be valid JSON');
				return;
			}
		}
		configTesting = true;
		configTestResult = null;
		try {
			const { data: testResult } = await testPluginConfig({
				body: {
					plugin_type: configForm.plugin_type,
					config: parsedConfig,
					plugin_config_id: editingConfig?.id
				}
			});
			configTestResult = testResult;
			if (testResult.success) {
				showSuccess('Config test passed.');
			} else {
				showError(testResult.error ?? 'Config test failed.');
			}
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to test config');
		} finally {
			configTesting = false;
		}
	}

	function toggleConfigSelectAll() {
		if (configSelectedIds.size === configs.length) {
			configSelectedIds.clear();
		} else {
			configSelectedIds.clear();
			for (const c of configs) configSelectedIds.add(c.id);
		}
	}

	function toggleConfigSelect(id: string) {
		if (configSelectedIds.has(id)) {
			configSelectedIds.delete(id);
		} else {
			configSelectedIds.add(id);
		}
	}

	function syncConfigSelectionToVisibleRows(visibleConfigs: PluginConfigResponse[]) {
		if (configSelectedIds.size === 0) return;
		const visibleIds = new Set(visibleConfigs.map((config) => config.id));
		for (const selectedId of [...configSelectedIds]) {
			if (!visibleIds.has(selectedId)) {
				configSelectedIds.delete(selectedId);
			}
		}
		if (configSelectedIds.size === 0 && configBatchConfirmAction) {
			configBatchConfirmAction = null;
		}
	}

	async function executeConfigBatchAction() {
		if (!configBatchConfirmAction || configBatchSubmitting) return;
		configBatchConfirmAction = null;
		configBatchSubmitting = true;
		try {
			const response = (await batchPluginConfigs({ body: { action: 'delete', ids: [...configSelectedIds] } })).data!;
			if (response.failed.length > 0) {
				configBatchResult = response;
			} else {
				showSuccess(`${response.succeeded.length} plugin config(s) deleted.`);
			}
			configSelectedIds.clear();
			await loadConfigs();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to delete plugin configs');
		} finally {
			configBatchSubmitting = false;
		}
	}

	function getTypeSettingsFields(pluginType: string): FormField[] {
		const t = pluginTypes.find((pt) => pt.plugin_type === pluginType);
		return (t?.type_settings_form_fields ?? []) as FormField[];
	}

	function getTypeSettingsConfig(pluginType: string): Record<string, unknown> | null {
		return (typeSettings.find((s) => s.plugin_type === pluginType)?.config ?? null) as Record<string, unknown> | null;
	}

	function openEditTypeSettings(pluginType: string) {
		editingTypeSettingsType = pluginType;
		const fields = getTypeSettingsFields(pluginType);
		const existing = getTypeSettingsConfig(pluginType);
		const t = pluginTypes.find((pt) => pt.plugin_type === pluginType);
		const sample = (t?.type_settings_sample ?? {}) as Record<string, unknown>;
		typeSettingsFormValues = flattenConfig(existing ?? sample, fields);
		typeSettingsFieldErrors = {};
		showTypeSettingsModal = true;
	}

	function closeTypeSettingsModal() {
		showTypeSettingsModal = false;
		editingTypeSettingsType = null;
		typeSettingsFieldErrors = {};
	}

	async function saveTypeSettings() {
		if (!editingTypeSettingsType) return;
		const fields = getTypeSettingsFields(editingTypeSettingsType);
		typeSettingsFieldErrors = requiredFieldErrors(fields, typeSettingsFormValues);
		if (Object.keys(typeSettingsFieldErrors).length > 0) {
			return;
		}
		const config = unflattenConfig(typeSettingsFormValues, fields);
		try {
			const { data: updated } = await upsertPluginTypeSettings({
				path: { plugin_type: editingTypeSettingsType },
				body: { config }
			});
			const idx = typeSettings.findIndex((s) => s.plugin_type === editingTypeSettingsType);
			if (idx >= 0) {
				typeSettings = typeSettings.map((s) => (s.plugin_type === editingTypeSettingsType ? updated : s));
			} else {
				typeSettings = [...typeSettings, updated];
			}
			showSuccess('Type settings saved.');
			closeTypeSettingsModal();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to save type settings');
		}
	}

	async function executeResetTypeSettings() {
		if (!typeSettingsResetConfirm) return;
		const pluginType = typeSettingsResetConfirm;
		typeSettingsResetConfirm = null;
		try {
			await deletePluginTypeSettings({ path: { plugin_type: pluginType } });
			typeSettings = typeSettings.filter((s) => s.plugin_type !== pluginType);
			showSuccess('Type settings reset to defaults.');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to reset type settings');
		}
	}

	async function executeInstancePluginToggle() {
		if (!instancePluginToggleConfirm) return;
		const { plugin_type, display_name, next_enabled } = instancePluginToggleConfirm;
		instancePluginToggleConfirm = null;
		try {
			const { data: updated } = await setInstancePluginEnabled({
				path: { plugin_type },
				body: { enabled: next_enabled }
			});
			instancePlugins = instancePlugins.map((p) => (p.plugin_type === plugin_type ? updated : p));
			showSuccess(`${display_name} ${next_enabled ? 'enabled' : 'disabled'}. Restart the controller to apply.`);
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to toggle instance plugin');
		}
	}

	function openEditInstancePluginConfig(pluginType: string) {
		editingInstancePluginType = pluginType;
		const summary = instancePlugins.find((p) => p.plugin_type === pluginType);
		if (!summary) return;
		instancePluginModalFields = (summary.instance_config_form_fields ?? []) as FormField[];
		instancePluginFormValues = flattenConfig(
			summary.current_config as Record<string, unknown>,
			instancePluginModalFields
		);
		instancePluginFieldErrors = {};
		showInstancePluginConfigModal = true;
	}

	function closeInstancePluginConfigModal() {
		showInstancePluginConfigModal = false;
		editingInstancePluginType = null;
		instancePluginFieldErrors = {};
	}

	async function saveInstancePluginConfig() {
		if (!editingInstancePluginType) return;
		const summary = instancePlugins.find((p) => p.plugin_type === editingInstancePluginType);
		if (!summary) return;
		const fields = instancePluginModalFields;
		instancePluginFieldErrors = requiredFieldErrors(fields, instancePluginFormValues);
		if (Object.keys(instancePluginFieldErrors).length > 0) return;
		const config = unflattenConfig(instancePluginFormValues, fields);
		try {
			const { data: updated } = await upsertInstancePluginConfig({
				path: { plugin_type: editingInstancePluginType },
				body: { config }
			});
			instancePlugins = instancePlugins.map((p) => (p.plugin_type === editingInstancePluginType ? updated : p));
			showSuccess('Instance plugin configuration saved.');
			closeInstancePluginConfigModal();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to save instance plugin config');
		}
	}

	function openAddAllowlistEntry() {
		allowlistForm = { plugin_type: discoveryPluginTypes[0]?.plugin_type ?? '' };
		allowlistPluginTypeError = '';
		showAllowlistModal = true;
	}

	function closeAllowlistModal() {
		showAllowlistModal = false;
		allowlistPluginTypeError = '';
	}

	async function saveAllowlistEntry() {
		if (!allowlistForm.plugin_type.trim()) {
			allowlistPluginTypeError = 'Plugin type is required.';
			return;
		}
		allowlistPluginTypeError = '';
		try {
			const { data: created } = await addTenantDiscoveryAllowlistEntry({
				body: { plugin_type: allowlistForm.plugin_type }
			});
			if (!allowlist.some((e) => e.id === created.id)) {
				allowlist = [...allowlist, created];
			}
			showSuccess('Allowlist entry added.');
			closeAllowlistModal();
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to add allowlist entry');
		}
	}

	async function executeDeleteAllowlistEntry() {
		if (!allowlistDeleteConfirm) return;
		const { id } = allowlistDeleteConfirm;
		allowlistDeleteConfirm = null;
		try {
			await removeTenantDiscoveryAllowlistEntry({ path: { id } });
			allowlist = allowlist.filter((e) => e.id !== id);
			showSuccess('Allowlist entry removed.');
		} catch (e) {
			showError(e instanceof Error ? e.message : 'Failed to remove allowlist entry');
		}
	}

	const configTableColumns: DataTableColumn[] = [
		{ key: 'select', label: 'Select' },
		{ key: 'name', label: 'Name' },
		{ key: 'type', label: 'Type' },
		{ key: 'status', label: 'Status' },
		{ key: 'created', label: 'Created' },
		{ key: 'actions', label: 'Actions' }
	];

	const allowlistColumns: DataTableColumn[] = [
		{ key: 'plugin_type', label: 'Plugin Type' },
		{ key: 'created_at', label: 'Created' },
		{ key: 'actions', label: 'Actions' }
	];

	const typeSettingsColumns: DataTableColumn[] = [
		{ key: 'plugin_type', label: 'Plugin Type' },
		{ key: 'settings', label: 'Current Settings' },
		{ key: 'actions', label: 'Actions' }
	];

	const loadingSkeletonRows = [0, 1, 2, 3, 4];
</script>

{#if canManageGlobalSettings}
	<!-- Instance Plugins -->
	<SectionCard
		title="Instance Plugins"
		description="Plugins managed at the instance level. Disabled plugins are invisible to tenant Operators. Changes take effect after the controller restarts."
	>
		{#if instancePluginsLoading}
			<p class="text-sm text-[var(--text-muted)]">Loading instance plugins...</p>
		{:else if instancePluginsError}
			<Callout tone="danger" title="Failed to load">{instancePluginsError}</Callout>
		{:else if instancePlugins.length === 0}
			<p class="text-sm text-[var(--text-muted)]">No instance-scoped plugins available.</p>
		{:else}
			<DataTable
				columns={[
					{ key: 'plugin', label: 'Plugin' },
					{ key: 'state', label: 'State' },
					{ key: 'actions', label: 'Actions' }
				]}
				rows={instancePlugins as unknown as Record<string, unknown>[]}
				loading={false}
				error={null}
				emptyTitle="No instance plugins"
				emptyDescription="No instance-scoped plugins available."
				rowKey={(row) => (row as unknown as InstancePluginSummary).plugin_type}
			>
				{#snippet header()}
					<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Plugin
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							State
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Actions
						</th>
					</tr>
				{/snippet}
				{#snippet row(rowValue, _index)}
					{const plugin = $derived(rowValue as unknown as InstancePluginSummary)}
					{const restartPending = $derived(plugin.enabled !== plugin.running_enabled)}
					<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
						<td class="table-cell-pad">
							<div class="flex flex-col">
								<span>{plugin.display_name}</span>
								<span class="text-xs text-[var(--text-muted)]">{plugin.plugin_type}</span>
							</div>
						</td>
						<td class="table-cell-pad">
							<div class="flex items-center gap-2">
								{#if plugin.enabled}
									<StatusBadge tone="success" label="Enabled" />
								{:else}
									<StatusBadge tone="neutral" label="Disabled" />
								{/if}
								{#if restartPending}
									<StatusBadge tone="warning" label="Pending restart" />
								{/if}
							</div>
						</td>
						<td class="table-cell-pad">
							<div class="flex flex-wrap gap-1">
								<Button
									variant="secondary"
									size="sm"
									onclick={() =>
										(instancePluginToggleConfirm = {
											plugin_type: plugin.plugin_type,
											display_name: plugin.display_name,
											next_enabled: !plugin.enabled
										})}
								>
									{plugin.enabled ? 'Disable' : 'Enable'}
								</Button>
								{#if plugin.has_instance_config}
									<Button
										variant="secondary"
										size="sm"
										onclick={() => openEditInstancePluginConfig(plugin.plugin_type)}
									>
										Edit Settings
									</Button>
								{/if}
							</div>
						</td>
					</tr>
				{/snippet}
			</DataTable>
		{/if}
	</SectionCard>
{/if}

{#if instancePluginToggleConfirm}
	<ConfirmDialog
		title="{instancePluginToggleConfirm.next_enabled ? 'Enable' : 'Disable'} {instancePluginToggleConfirm.display_name}"
		messagePrefix="Are you sure you want to {instancePluginToggleConfirm.next_enabled ? 'enable' : 'disable'}"
		entityName={instancePluginToggleConfirm.display_name}
		confirmLabel={instancePluginToggleConfirm.next_enabled ? 'Enable' : 'Disable'}
		confirmVariant={instancePluginToggleConfirm.next_enabled ? 'primary' : 'danger'}
		warnings={['Restart the controller to apply this change.']}
		onconfirm={executeInstancePluginToggle}
		oncancel={() => (instancePluginToggleConfirm = null)}
	/>
{/if}

{#if showInstancePluginConfigModal && editingInstancePluginType}
	{const summary = $derived(instancePlugins.find((p) => p.plugin_type === editingInstancePluginType))}
	{#if summary}
		<ModalShell
			title="Edit Instance Configuration — {summary.display_name}"
			onclose={closeInstancePluginConfigModal}
			maxWidth="max-w-2xl max-h-[90vh] overflow-y-auto"
		>
			<div class="space-y-4">
				{#each instancePluginModalFields as field (field.key)}
					{#if isFieldVisible(field, instancePluginFormValues)}
						<FormFieldRow
							label={field.label}
							inputId={'ip-' + field.key}
							required={field.required}
							hint={field.field_type === 'toggle' ? undefined : field.help_text}
							error={instancePluginFieldErrors[field.key] || undefined}
						>
							{#if field.field_type === 'textarea'}
								<Textarea
									id="ip-{field.key}"
									bind:value={instancePluginFormValues[field.key]}
									placeholder={field.placeholder}
									required={field.required}
									oninput={() => clearInstancePluginFieldError(field.key)}
									variant="mono"
									rows={3}
								/>
							{:else if field.field_type === 'select'}
								<Select
									id="ip-{field.key}"
									bind:value={instancePluginFormValues[field.key]}
									options={resolvedOptions(field)}
									placeholder="— select —"
									required={field.required}
									error={instancePluginFieldErrors[field.key] || undefined}
									onchange={() => clearInstancePluginFieldError(field.key)}
								/>
							{:else if field.field_type === 'toggle'}
								<label class="flex items-center gap-2">
									<Checkbox
										id="ip-{field.key}"
										checked={instancePluginFormValues[field.key] === 'true'}
										onchange={(e) => {
											instancePluginFormValues[field.key] = String((e.target as HTMLInputElement).checked);
											clearInstancePluginFieldError(field.key);
										}}
									/>
									<span class="text-sm">{field.help_text ?? ''}</span>
								</label>
							{:else}
								<Input
									id="ip-{field.key}"
									type={field.field_type === 'password' ? 'password' : 'text'}
									bind:value={instancePluginFormValues[field.key]}
									placeholder={field.placeholder}
									required={field.required}
									error={instancePluginFieldErrors[field.key] || undefined}
									oninput={() => clearInstancePluginFieldError(field.key)}
								/>
							{/if}
						</FormFieldRow>
					{/if}
				{/each}
			</div>
			{#snippet footer()}
				<Button variant="secondary" onclick={closeInstancePluginConfigModal}>Cancel</Button>
				<Button variant="primary" onclick={saveInstancePluginConfig}>Save</Button>
			{/snippet}
		</ModalShell>
	{/if}
{/if}

{#if canViewConfigs}
	<!-- Plugin Configurations -->
	<SectionCard title="Configurations">
		<div class="mb-4 flex items-center justify-end">
			{#if canManageConfigs}
				<Button variant="primary" onclick={openCreateConfig}>Add Config</Button>
			{/if}
		</div>

		{#if configsLoading}
			<div
				class="overflow-hidden rounded-panel border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-sm"
				data-ui="known-shape-table-loading"
				aria-busy="true"
			>
				<div class="overflow-x-auto">
					<table class="min-w-full border-collapse text-table-body">
						<caption class="sr-only">Loading plugin configurations</caption>
						<thead>
							<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
								{#if canManageConfigs}
									<th
										class="w-10 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
									>
										Select
									</th>
								{/if}
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Name
								</th>
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Type
								</th>
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Status
								</th>
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Created
								</th>
								{#if canManageConfigs || canTriggerDiscovery}
									<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
										Actions
									</th>
								{/if}
							</tr>
						</thead>
						<tbody>
							{#each loadingSkeletonRows as rowIndex (rowIndex)}
								<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
									{#if canManageConfigs}
										<td class="table-cell-pad">
											<div
												data-ui="loading-skeleton-cell"
												class="h-3 w-4 animate-pulse rounded-card bg-[var(--bg-raised)]"
											></div>
										</td>
									{/if}
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-28 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-24 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-20 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-28 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									{#if canManageConfigs || canTriggerDiscovery}
										<td class="table-cell-pad">
											<div
												data-ui="loading-skeleton-cell"
												class="h-3 w-20 animate-pulse rounded-card bg-[var(--bg-raised)]"
											></div>
										</td>
									{/if}
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</div>
		{:else}
			<DataTable
				columns={configTableColumns}
				rows={configs as unknown as Record<string, unknown>[]}
				loading={false}
				error={configsError}
				emptyTitle="No plugin configs"
				emptyDescription="Add a plugin configuration to enable version tracking."
				rowKey={(row) => (row as unknown as PluginConfigResponse).id}
			>
				{#snippet header()}
					<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
						{#if canManageConfigs}
							<th class="w-10 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
								<Checkbox
									id="config-select-all"
									checked={configs.length > 0 && configSelectedIds.size === configs.length}
									indeterminate={configSelectedIds.size > 0 && configSelectedIds.size < configs.length}
									onchange={toggleConfigSelectAll}
									aria-label="Select all"
								/>
							</th>
						{/if}
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Name
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Type
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Status
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Created
						</th>
						{#if canManageConfigs || canTriggerDiscovery}
							<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
								Actions
							</th>
						{/if}
					</tr>
				{/snippet}
				{#snippet row(rowValue, _index)}
					{const config = $derived(rowValue as unknown as PluginConfigResponse)}
					<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
						{#if canManageConfigs}
							<td class="table-cell-pad">
								<Checkbox
									id="config-select-{config.id}"
									checked={configSelectedIds.has(config.id)}
									onchange={() => toggleConfigSelect(config.id)}
									aria-label="Select {config.name}"
								/>
							</td>
						{/if}
						<td class="table-cell-pad">{config.name}</td>
						<td class="table-cell-pad"><StatusBadge tone="neutral" label={config.plugin_type} /></td>
						<td class="table-cell-pad">
							{#if config.enabled}
								<StatusBadge tone="success" label="Enabled" />
							{:else}
								<StatusBadge tone="neutral" label="Disabled" />
							{/if}
						</td>
						<td class="table-cell-pad">{formatDate(config.created_at)}</td>
						{#if canManageConfigs || canTriggerDiscovery}
							<td class="table-cell-pad">
								<div class="flex flex-wrap gap-1">
									{#if canManageConfigs}
										<Button variant="secondary" size="sm" onclick={() => openEditConfig(config)}>Edit</Button>
									{/if}
									{#if canTriggerDiscovery && config.capabilities.includes(PluginCapability.DISCOVER_LOCAL_SOFTWARE)}
										<Button
											variant="secondary"
											size="sm"
											loading={discoveringId === config.id}
											onclick={() => triggerDiscover(config)}
										>
											Discover
										</Button>
									{/if}
									{#if canManageConfigs}
										<Button
											variant="danger"
											size="sm"
											onclick={() => (configDeleteConfirm = { id: config.id, name: config.name })}
										>
											Delete
										</Button>
									{/if}
								</div>
							</td>
						{/if}
					</tr>
				{/snippet}
				{#snippet footer()}
					{#if configsTotalPages > 1}
						<TableFooterBar
							total={configsTotal}
							currentPage={configsCurrentPage}
							totalPages={configsTotalPages}
							onPageChange={handleConfigPageChange}
						/>
					{/if}
				{/snippet}
			</DataTable>
		{/if}
	</SectionCard>
{/if}

{#if canManageConfigs && configSelectedIds.size > 0}
	<BatchActionBar
		selectedCount={configSelectedIds.size}
		actions={configBatchActions}
		onaction={() => (configBatchConfirmAction = 'delete')}
		oncancel={() => configSelectedIds.clear()}
	/>
{/if}

{#if configBatchConfirmAction}
	<ConfirmDialog
		title="Batch Delete Plugin Configs"
		messagePrefix="Are you sure you want to delete"
		entityName="{configSelectedIds.size} plugin config(s)"
		confirmLabel={configBatchSubmitting ? 'Deleting...' : 'Delete'}
		confirmDisabled={configBatchSubmitting}
		onconfirm={executeConfigBatchAction}
		oncancel={() => (configBatchConfirmAction = null)}
	/>
{/if}

{#if configBatchResult}
	<BatchResultDialog
		title="Batch Action Results"
		response={configBatchResult}
		onclose={() => (configBatchResult = null)}
	/>
{/if}

{#if canViewConfigs}
	<!-- Discovery Allowlist -->
	<SectionCard
		title="Discovery Allowlist"
		description="When the allowlist is empty, all discovery plugins are active. Once you add at least one entry, only listed plugin types run tenant-wide."
	>
		<div class="mb-4 flex items-center justify-end">
			{#if canManageAllowlist}
				<Button variant="primary" onclick={openAddAllowlistEntry}>Add Plugin Type</Button>
			{/if}
		</div>
		{#if allowlistLoading}
			<div
				class="overflow-hidden rounded-panel border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-sm"
				data-ui="known-shape-table-loading"
				aria-busy="true"
			>
				<div class="overflow-x-auto">
					<table class="min-w-full border-collapse text-table-body">
						<caption class="sr-only">Loading discovery allowlist</caption>
						<thead>
							<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Plugin Type
								</th>
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Created
								</th>
								{#if canManageAllowlist}
									<th
										class="w-24 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
									>
										Actions
									</th>
								{/if}
							</tr>
						</thead>
						<tbody>
							{#each loadingSkeletonRows as rowIndex (rowIndex)}
								<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-28 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-28 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									{#if canManageAllowlist}
										<td class="table-cell-pad">
											<div
												data-ui="loading-skeleton-cell"
												class="h-3 w-16 animate-pulse rounded-card bg-[var(--bg-raised)]"
											></div>
										</td>
									{/if}
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</div>
		{:else}
			<DataTable
				columns={allowlistColumns}
				rows={allowlist as unknown as Record<string, unknown>[]}
				loading={false}
				error={allowlistError}
				emptyTitle="No restrictions — all discovery plugins are active."
				emptyDescription="Add a plugin type to restrict discovery to only the listed types."
				rowKey={(row) => (row as unknown as TenantDiscoveryAllowlistEntry).id}
			>
				{#snippet header()}
					<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Plugin Type
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Created
						</th>
						{#if canManageAllowlist}
							<th class="w-24 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
								Actions
							</th>
						{/if}
					</tr>
				{/snippet}
				{#snippet row(rowValue, _index)}
					{const entry = $derived(rowValue as unknown as TenantDiscoveryAllowlistEntry)}
					<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
						<td class="table-cell-pad"><StatusBadge tone="neutral" label={entry.plugin_type} /></td>
						<td class="table-cell-pad">{formatDate(entry.created_at)}</td>
						{#if canManageAllowlist}
							<td class="table-cell-pad">
								<Button
									variant="danger"
									size="sm"
									onclick={() => (allowlistDeleteConfirm = { id: entry.id, plugin_type: entry.plugin_type })}
								>
									Remove
								</Button>
							</td>
						{/if}
					</tr>
				{/snippet}
			</DataTable>
		{/if}
	</SectionCard>
{/if}

<!-- Type Defaults -->
{#if canViewTypeSettings}
	<SectionCard
		title="Type Defaults"
		description="Tenant-wide default settings for plugin types. Defaults apply unless overridden by a plugin config or host assignment."
	>
		{#if typeSettingsLoading}
			<div
				class="overflow-hidden rounded-panel border border-[var(--border-subtle)] bg-[var(--bg-surface)] shadow-sm"
				data-ui="known-shape-table-loading"
				aria-busy="true"
			>
				<div class="overflow-x-auto">
					<table class="min-w-full border-collapse text-table-body">
						<caption class="sr-only">Loading plugin type defaults</caption>
						<thead>
							<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Plugin Type
								</th>
								<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
									Current Settings
								</th>
								{#if canManageGlobalSettings}
									<th
										class="w-36 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header"
									>
										Actions
									</th>
								{/if}
							</tr>
						</thead>
						<tbody>
							{#each loadingSkeletonRows as rowIndex (rowIndex)}
								<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-24 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									<td class="table-cell-pad">
										<div
											data-ui="loading-skeleton-cell"
											class="h-3 w-40 animate-pulse rounded-card bg-[var(--bg-raised)]"
										></div>
									</td>
									{#if canManageGlobalSettings}
										<td class="table-cell-pad">
											<div
												data-ui="loading-skeleton-cell"
												class="h-3 w-20 animate-pulse rounded-card bg-[var(--bg-raised)]"
											></div>
										</td>
									{/if}
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</div>
		{:else}
			<DataTable
				columns={typeSettingsColumns}
				rows={typeSettingsPluginTypes as unknown as Record<string, unknown>[]}
				loading={false}
				error={typeSettingsError}
				emptyTitle="No type defaults available."
				emptyDescription="No plugin types expose tenant-wide defaults."
				rowKey={(row) => (row as unknown as PluginTypeInfo).plugin_type}
			>
				{#snippet header()}
					<tr class="border-b border-[var(--border-subtle)] bg-[var(--bg-raised)] text-[var(--text-secondary)]">
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Plugin Type
						</th>
						<th class="table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
							Current Settings
						</th>
						{#if canManageGlobalSettings}
							<th class="w-36 table-cell-pad text-left text-table-header font-semibold uppercase tracking-table-header">
								Actions
							</th>
						{/if}
					</tr>
				{/snippet}
				{#snippet row(rowValue, _index)}
					{const t = $derived(rowValue as unknown as PluginTypeInfo)}
					{const existing = $derived(getTypeSettingsConfig(t.plugin_type))}
					<tr class="border-b border-[var(--border-subtle)] last:border-b-0">
						<td class="table-cell-pad"><StatusBadge tone="neutral" label={t.plugin_type} /></td>
						<td class="table-cell-pad">
							{#if existing}
								<code class="text-xs">{JSON.stringify(existing)}</code>
							{:else}
								<span class="text-sm text-[var(--text-muted)]">Default</span>
							{/if}
						</td>
						{#if canManageGlobalSettings}
							<td class="table-cell-pad">
								<div class="flex flex-wrap gap-1">
									<Button variant="secondary" size="sm" onclick={() => openEditTypeSettings(t.plugin_type)}>
										Edit
									</Button>
									{#if existing}
										<Button variant="danger" size="sm" onclick={() => (typeSettingsResetConfirm = t.plugin_type)}>
											Reset
										</Button>
									{/if}
								</div>
							</td>
						{/if}
					</tr>
				{/snippet}
			</DataTable>
		{/if}
	</SectionCard>
{/if}

<!-- Plugin config modal -->
{#if showConfigModal}
	<ModalShell
		title={editingConfig ? 'Edit Plugin Config' : 'Add Plugin Config'}
		onclose={closeConfigModal}
		maxWidth="max-w-2xl max-h-[90vh] overflow-y-auto"
	>
		<div class="space-y-4">
			<FormFieldRow label="Name" inputId="plugin-config-name" required error={configNameError || undefined}>
				<Input
					id="plugin-config-name"
					type="text"
					bind:value={configForm.name}
					error={configNameError || undefined}
					oninput={() => {
						configNameError = '';
					}}
				/>
			</FormFieldRow>

			{#if !editingConfig}
				<FormFieldRow
					label="Plugin Type"
					inputId="plugin-config-plugin-type"
					required
					error={configPluginTypeError || undefined}
				>
					<Select
						id="plugin-config-plugin-type"
						bind:value={configForm.plugin_type}
						options={configurablePluginTypes.map((t) => ({ value: t.plugin_type, label: t.display_name }))}
						error={configPluginTypeError || undefined}
						onchange={() => {
							configPluginTypeError = '';
							configForm.config = sampleConfigJson(configForm.plugin_type);
							formValues = flattenConfig({}, getFormFields(configForm.plugin_type));
							configFieldErrors = {};
							showJsonEditor = false;
						}}
					/>
				</FormFieldRow>
			{/if}

			{#if hasFormFields && !showJsonEditor}
				<div class="mt-2 space-y-4">
					{#each currentFormFields as field (field.key)}
						{#if isFieldVisible(field)}
							<FormFieldRow
								label={field.label}
								inputId={'cfg-' + field.key}
								required={field.required}
								hint={field.field_type === 'toggle' ? undefined : field.help_text}
								error={configFieldErrors[field.key] || undefined}
							>
								{#if field.field_type === 'textarea'}
									<Textarea
										id="cfg-{field.key}"
										bind:value={formValues[field.key]}
										placeholder={field.placeholder}
										required={field.required}
										oninput={() => clearConfigFieldError(field.key)}
										variant="mono"
										rows={3}
									/>
								{:else if field.field_type === 'select'}
									<Select
										id="cfg-{field.key}"
										bind:value={formValues[field.key]}
										options={resolvedOptions(field)}
										placeholder="— select —"
										required={field.required}
										error={configFieldErrors[field.key] || undefined}
										onchange={() => clearConfigFieldError(field.key)}
									/>
								{:else if field.field_type === 'toggle'}
									<label class="flex items-center gap-2">
										<Checkbox
											id="cfg-{field.key}"
											checked={formValues[field.key] === 'true'}
											onchange={(e) => {
												formValues[field.key] = String((e.target as HTMLInputElement).checked);
												clearConfigFieldError(field.key);
											}}
										/>
										<span class="text-sm">{field.help_text ?? ''}</span>
									</label>
								{:else}
									<Input
										id="cfg-{field.key}"
										type={field.field_type === 'password' ? 'password' : 'text'}
										bind:value={formValues[field.key]}
										placeholder={field.placeholder}
										required={field.required}
										error={configFieldErrors[field.key] || undefined}
										oninput={() => clearConfigFieldError(field.key)}
									/>
								{/if}
							</FormFieldRow>
						{/if}
					{/each}
					<FormFieldRow label="Editor Mode" hint="Switch to raw JSON editing for advanced cases.">
						<Button
							variant="secondary"
							size="sm"
							onclick={() => {
								configForm.config = JSON.stringify(unflattenConfig(formValues, currentFormFields), null, 2);
								configJsonError = '';
								showJsonEditor = true;
							}}
						>
							Advanced: Edit as JSON
						</Button>
					</FormFieldRow>
				</div>
			{:else if hasFormFields && showJsonEditor}
				<FormFieldRow
					label="Config (JSON)"
					inputId="plugin-config-json-editor"
					error={configJsonError || undefined}
					hint="Provide a JSON object matching this plugin type."
				>
					<Textarea
						id="plugin-config-json-editor"
						variant="mono"
						rows={8}
						bind:value={configForm.config}
						oninput={() => {
							configJsonError = '';
						}}
					/>
				</FormFieldRow>
				<FormFieldRow label="Editor Mode" hint="Return to schema-driven field editing.">
					<Button
						variant="secondary"
						size="sm"
						onclick={() => {
							try {
								const parsed = JSON.parse(configForm.config || '{}');
								formValues = flattenConfig(parsed, currentFormFields);
								configFieldErrors = {};
								configJsonError = '';
								showJsonEditor = false;
							} catch {
								configJsonError = 'Config must be valid JSON to switch back to form view';
							}
						}}
					>
						Back to Form
					</Button>
				</FormFieldRow>
			{:else}
				<FormFieldRow
					label="Config (JSON)"
					inputId="plugin-config-json"
					error={configJsonError || undefined}
					hint="Provide a JSON object for this plugin configuration."
				>
					<Textarea
						id="plugin-config-json"
						variant="mono"
						rows={6}
						bind:value={configForm.config}
						oninput={() => {
							configJsonError = '';
						}}
					/>
				</FormFieldRow>
			{/if}

			<FormFieldRow label="Enabled" inputId="plugin-config-enabled">
				<label class="flex items-center gap-3">
					<Checkbox id="plugin-config-enabled" bind:checked={configForm.enabled} />
					<span>Enable this configuration</span>
				</label>
			</FormFieldRow>

			{#if configTestResult}
				<Callout
					tone={configTestResult.success ? 'success' : 'danger'}
					title={configTestResult.success ? 'Test Passed' : 'Test Failed'}
				>
					<div class="flex items-center gap-2 mb-1">
						<span class="text-xs text-[var(--text-muted)]">
							{configTestResult.test_kind} &mdash; {configTestResult.duration_ms}ms
						</span>
					</div>
					{#if configTestResult.detected_version}
						<p class="text-sm">Detected version: <code>{configTestResult.detected_version}</code></p>
					{/if}
					{#if configTestResult.output}
						<pre
							class="mt-1 text-xs font-mono whitespace-pre-wrap max-h-32 overflow-y-auto">{configTestResult.output}</pre>
					{/if}
					{#if configTestResult.error}
						<p class="mt-1 text-sm text-[var(--color-danger)]">{configTestResult.error}</p>
					{/if}
				</Callout>
			{/if}
		</div>

		{#snippet footer()}
			<Button variant="secondary" onclick={closeConfigModal}>Cancel</Button>
			{#if canTest}
				<Button
					variant="secondary"
					loading={configTesting}
					disabled={!configForm.plugin_type}
					onclick={testCurrentConfig}
				>
					Test
				</Button>
			{/if}
			<Button variant="primary" onclick={saveConfig}>Save</Button>
		{/snippet}
	</ModalShell>
{/if}

{#if configDeleteConfirm}
	<ConfirmDialog
		title="Delete Plugin Config"
		messagePrefix="Are you sure you want to delete"
		entityName={configDeleteConfirm.name}
		confirmLabel="Delete"
		onconfirm={executeDeleteConfig}
		oncancel={() => (configDeleteConfirm = null)}
	/>
{/if}

{#if showAllowlistModal}
	<ModalShell title="Add Discovery Plugin Type" onclose={closeAllowlistModal}>
		<FormFieldRow
			label="Plugin Type"
			inputId="allowlist-plugin-type"
			required
			error={allowlistPluginTypeError || undefined}
		>
			<Select
				id="allowlist-plugin-type"
				bind:value={allowlistForm.plugin_type}
				options={discoveryPluginTypes.map((t) => ({ value: t.plugin_type, label: t.display_name }))}
				placeholder="— select —"
				error={allowlistPluginTypeError || undefined}
				onchange={() => {
					allowlistPluginTypeError = '';
				}}
			/>
		</FormFieldRow>
		{#snippet footer()}
			<Button variant="secondary" onclick={closeAllowlistModal}>Cancel</Button>
			<Button variant="primary" onclick={saveAllowlistEntry}>Add</Button>
		{/snippet}
	</ModalShell>
{/if}

{#if allowlistDeleteConfirm}
	<ConfirmDialog
		title="Remove Allowlist Entry"
		messagePrefix="Remove discovery plugin type"
		entityName={allowlistDeleteConfirm.plugin_type}
		confirmLabel="Remove"
		onconfirm={executeDeleteAllowlistEntry}
		oncancel={() => (allowlistDeleteConfirm = null)}
	/>
{/if}

<!-- Type settings modal -->
{#if showTypeSettingsModal && editingTypeSettingsType}
	{const tsFields = $derived(getTypeSettingsFields(editingTypeSettingsType))}
	{const tsType = $derived(pluginTypes.find((t) => t.plugin_type === editingTypeSettingsType))}
	<ModalShell
		title="Edit Type Defaults — {tsType?.display_name ?? editingTypeSettingsType}"
		onclose={closeTypeSettingsModal}
		maxWidth="max-w-2xl max-h-[90vh] overflow-y-auto"
	>
		<div class="space-y-4">
			{#each tsFields as field (field.key)}
				{#if isFieldVisible(field, typeSettingsFormValues)}
					<FormFieldRow
						label={field.label}
						inputId={'ts-' + field.key}
						required={field.required}
						hint={field.field_type === 'toggle' ? undefined : field.help_text}
						error={typeSettingsFieldErrors[field.key] || undefined}
					>
						{#if field.field_type === 'textarea'}
							<Textarea
								id="ts-{field.key}"
								bind:value={typeSettingsFormValues[field.key]}
								placeholder={field.placeholder}
								required={field.required}
								oninput={() => clearTypeSettingsFieldError(field.key)}
								variant="mono"
								rows={3}
							/>
						{:else if field.field_type === 'select'}
							<Select
								id="ts-{field.key}"
								bind:value={typeSettingsFormValues[field.key]}
								options={resolvedOptions(field)}
								placeholder="— select —"
								required={field.required}
								error={typeSettingsFieldErrors[field.key] || undefined}
								onchange={() => clearTypeSettingsFieldError(field.key)}
							/>
						{:else if field.field_type === 'toggle'}
							<label class="flex items-center gap-2">
								<Checkbox
									id="ts-{field.key}"
									checked={typeSettingsFormValues[field.key] === 'true'}
									onchange={(e) => {
										typeSettingsFormValues[field.key] = String((e.target as HTMLInputElement).checked);
										clearTypeSettingsFieldError(field.key);
									}}
								/>
								<span class="text-sm">{field.help_text ?? ''}</span>
							</label>
						{:else}
							<Input
								id="ts-{field.key}"
								type={field.field_type === 'password' ? 'password' : 'text'}
								bind:value={typeSettingsFormValues[field.key]}
								placeholder={field.placeholder}
								required={field.required}
								error={typeSettingsFieldErrors[field.key] || undefined}
								oninput={() => clearTypeSettingsFieldError(field.key)}
							/>
						{/if}
					</FormFieldRow>
				{/if}
			{/each}
		</div>
		{#snippet footer()}
			<Button variant="secondary" onclick={closeTypeSettingsModal}>Cancel</Button>
			<Button variant="primary" onclick={saveTypeSettings}>Save</Button>
		{/snippet}
	</ModalShell>
{/if}

{#if typeSettingsResetConfirm}
	{const tsType = $derived(pluginTypes.find((t) => t.plugin_type === typeSettingsResetConfirm))}
	<ConfirmDialog
		title="Reset Type Defaults"
		messagePrefix="Reset type settings for"
		entityName={tsType?.display_name ?? typeSettingsResetConfirm}
		confirmLabel="Reset"
		onconfirm={executeResetTypeSettings}
		oncancel={() => (typeSettingsResetConfirm = null)}
	/>
{/if}
