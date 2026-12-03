import { describe, expect, it } from 'vitest';
import type { SurfaceReadResponse, SurfaceResponse } from '#lib/surfaces/contract.ts';
import { hasActionValue } from '#lib/api/local-types.ts';
import type { User } from '#lib/api/local-types.ts';
import {
	buildStaticSurfaceData,
	filterSurfacesByAction,
	isSurfaceReadRenderable,
	isSurfaceTabPending,
	shouldUseSurfaceRoute
} from './read-model';

function makeUser(actions: readonly string[]): User {
	return {
		id: 'user-1',
		email: 'user@example.com',
		first_name: 'Test',
		last_name: 'User',
		has_pending_email_change: false,
		actions,
		authority: 'ok'
	};
}

function makeSurface(surfaceId: string): SurfaceResponse {
	return {
		surface_id: surfaceId,
		label: surfaceId,
		priority: 100,
		slot: 'software.tabs',
		scope: 'tenant',
		targeting: 'universal',
		provider_kind: 'service',
		required_capabilities: [],
		root_node: { kind: 'text_block', text: surfaceId },
		provider_count: 1
	};
}

function makeRead(options?: { includeProviderQuery?: boolean }): SurfaceReadResponse {
	return {
		descriptor: {
			surface_id: 'surface.one',
			label: 'Surface One',
			priority: 100,
			slot: 'software.tabs',
			scope: 'tenant',
			targeting: 'universal',
			provider_kind: 'service',
			required_capabilities: [],
			root_node: { kind: 'text_block', text: 'ok' }
		},
		interactions: [],
		data_sources: [
			{
				data_source_id: 'data.static',
				kind: { kind: 'static', data: { version: '1.2.3' } },
				result_schema: 'object',
				refresh_policy: { type: 'manual' }
			},
			...(options?.includeProviderQuery
				? [
						{
							data_source_id: 'data.remote',
							kind: { kind: 'provider_query' as const, operation_id: 'load_data' },
							result_schema: 'array' as const,
							refresh_policy: { type: 'manual' as const }
						}
					]
				: [])
		]
	};
}

function makeProviderQueryRead(options: {
	nodeKind: 'key_value' | 'table';
	includeDataLoadInteraction?: boolean;
}): SurfaceReadResponse {
	return {
		descriptor: {
			surface_id: 'surface.provider',
			label: 'Provider Surface',
			priority: 100,
			slot: 'host_detail.tabs',
			scope: 'tenant',
			targeting: 'universal',
			provider_kind: 'plugin',
			required_capabilities: [],
			root_node: {
				kind: options.nodeKind,
				data_source_id: 'data.remote'
			}
		},
		interactions: options.includeDataLoadInteraction
			? [
					{
						interaction_id: 'info',
						kind: 'data_load',
						label: 'Get Info',
						transport: { mode: 'controller_local' },
						http_method: 'get'
					}
				]
			: [],
		data_sources: [
			{
				data_source_id: 'data.remote',
				kind: { kind: 'provider_query', operation_id: 'info' },
				result_schema: 'object',
				refresh_policy: { type: 'manual' }
			}
		]
	};
}

describe('surface read model helpers', () => {
	it('extracts static data sources into renderer data map', () => {
		const data = buildStaticSurfaceData(makeRead().data_sources);
		expect(data).toEqual({
			'data.static': { version: '1.2.3' }
		});
	});

	it('marks read payload as non-renderable when unsupported data source kinds are present', () => {
		expect(isSurfaceReadRenderable(makeRead())).toBe(true);
		expect(isSurfaceReadRenderable(makeRead({ includeProviderQuery: true }))).toBe(false);
	});

	it('treats key-value provider-query payloads as renderable when backed by data-load interaction', () => {
		expect(
			isSurfaceReadRenderable(
				makeProviderQueryRead({
					nodeKind: 'key_value',
					includeDataLoadInteraction: true
				})
			)
		).toBe(true);
	});

	it('treats table provider-query payloads as renderable when backed by data-load interaction', () => {
		expect(
			isSurfaceReadRenderable(
				makeProviderQueryRead({
					nodeKind: 'table',
					includeDataLoadInteraction: true
				})
			)
		).toBe(true);
	});

	it('fails closed to legacy route rendering unless all slot surfaces are renderable', () => {
		const surfaces = [makeSurface('surface.one')];
		const readBySurface = {
			'surface.one': makeRead()
		};

		expect(shouldUseSurfaceRoute([], readBySurface)).toBe(false);
		expect(shouldUseSurfaceRoute(surfaces, {})).toBe(false);
		expect(shouldUseSurfaceRoute(surfaces, readBySurface)).toBe(true);
	});

	it('filters slot surfaces by required action before rendering', () => {
		const surfaces: SurfaceResponse[] = [
			{
				...makeSurface('surface.public'),
				required_action: undefined
			},
			{
				...makeSurface('surface.admin'),
				required_action: 'settings:manage'
			}
		];

		const visible = filterSurfacesByAction(surfaces, (requiredAction) => requiredAction !== 'settings:manage');

		expect(visible.map((surface) => surface.surface_id)).toEqual(['surface.public']);
	});

	it('keeps a gated surface when the user holds the required action (hasActionValue comparison)', () => {
		const surfaces: SurfaceResponse[] = [
			{
				...makeSurface('surface.admin'),
				required_action: 'settings:manage'
			}
		];
		const user = makeUser(['settings:manage']);

		const visible = filterSurfacesByAction(surfaces, (requiredAction) => hasActionValue(user, requiredAction));

		expect(visible.map((surface) => surface.surface_id)).toEqual(['surface.admin']);
	});

	it('drops a gated surface when the user does not hold the required action (hasActionValue comparison)', () => {
		const surfaces: SurfaceResponse[] = [
			{
				...makeSurface('surface.admin'),
				required_action: 'settings:manage'
			}
		];
		const user = makeUser([]);

		const visible = filterSurfacesByAction(surfaces, (requiredAction) => hasActionValue(user, requiredAction));

		expect(visible).toEqual([]);
	});

	it('only keeps pending surface tabs while waiting for read data', () => {
		const surfaces = [makeSurface('surface.one')];
		const readBySurface = {
			'surface.one': makeRead({ includeProviderQuery: true })
		};

		expect(
			isSurfaceTabPending({
				activeTab: 'surface.one',
				slotSurfaces: surfaces,
				readBySurface: {},
				isReadRequested: false,
				isReadLoading: false
			})
		).toBe(true);

		expect(
			isSurfaceTabPending({
				activeTab: 'surface.one',
				slotSurfaces: surfaces,
				readBySurface,
				isReadRequested: true,
				isReadLoading: false
			})
		).toBe(false);

		expect(
			isSurfaceTabPending({
				activeTab: 'surface.one',
				slotSurfaces: surfaces,
				readBySurface: {},
				isReadRequested: true,
				isReadLoading: false
			})
		).toBe(false);
	});
});
