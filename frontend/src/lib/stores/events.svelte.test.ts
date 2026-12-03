import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
// Static import — gets the real enum values regardless of vi.doMock later.
// AdminEventType is a TypeScript string enum so values are plain strings at runtime.
import { AdminEventType } from '#lib/sse.ts';

type OnEventFn = (eventType: AdminEventType, data: Record<string, unknown>) => void;
let capturedOnEvent: OnEventFn | undefined;
const mockLoadSurfaceRegistry = vi.fn().mockResolvedValue(undefined);

describe('events.svelte — surfaces_changed handling', () => {
	beforeEach(() => {
		vi.resetModules();
		capturedOnEvent = undefined;
		mockLoadSurfaceRegistry.mockClear();

		vi.doMock('#lib/sse.ts', () => ({
			// Include AdminEventType in the mock so the mocked module exports it.
			AdminEventType,
			connectEventStream: vi.fn((callbacks: { onEvent?: OnEventFn }) => {
				capturedOnEvent = callbacks.onEvent;
				return () => {
					capturedOnEvent = undefined;
				};
			})
		}));

		vi.doMock('#lib/surfaces/registry.svelte.ts', () => ({
			loadSurfaceRegistry: mockLoadSurfaceRegistry
		}));

		vi.useFakeTimers();
	});

	afterEach(() => {
		vi.useRealTimers();
	});

	it('single surfaces_changed event calls loadSurfaceRegistry once after debounce', async () => {
		const { subscribeToEvent } = await import('#lib/stores/events.svelte.ts');

		let called = false;
		const unsub = subscribeToEvent(AdminEventType.SurfacesChanged, () => {
			void mockLoadSurfaceRegistry();
			called = true;
		});

		capturedOnEvent?.(AdminEventType.SurfacesChanged, {});
		expect(called).toBe(false); // not yet — debounce pending

		await vi.advanceTimersByTimeAsync(200);
		expect(called).toBe(true);
		expect(mockLoadSurfaceRegistry).toHaveBeenCalledTimes(1);

		unsub();
	});

	it('burst of three surfaces_changed events debounces to one loadSurfaceRegistry call', async () => {
		const { subscribeToEvent } = await import('#lib/stores/events.svelte.ts');

		let callCount = 0;
		const unsub = subscribeToEvent(AdminEventType.SurfacesChanged, () => {
			void mockLoadSurfaceRegistry();
			callCount++;
		});

		capturedOnEvent?.(AdminEventType.SurfacesChanged, {});
		capturedOnEvent?.(AdminEventType.SurfacesChanged, {});
		capturedOnEvent?.(AdminEventType.SurfacesChanged, {});

		await vi.advanceTimersByTimeAsync(200);
		expect(callCount).toBe(1);
		expect(mockLoadSurfaceRegistry).toHaveBeenCalledTimes(1);

		unsub();
	});

	it('surfaces_changed event with empty data object is not dropped (parseSseEvent passes {})', async () => {
		const { subscribeToEvent } = await import('#lib/stores/events.svelte.ts');

		let received = false;
		const unsub = subscribeToEvent(AdminEventType.SurfacesChanged, () => {
			received = true;
		});

		// Simulate what readAdminEventStream does: JSON.parse('{}') → {}
		capturedOnEvent?.(AdminEventType.SurfacesChanged, JSON.parse('{}') as Record<string, unknown>);
		await vi.advanceTimersByTimeAsync(200);

		expect(received).toBe(true);
		unsub();
	});

	it('two UpdateTriggered events with different software_item_id on same host are not debounced together', async () => {
		const { subscribeToEvent } = await import('#lib/stores/events.svelte.ts');

		const received: unknown[] = [];
		const unsub = subscribeToEvent(AdminEventType.UpdateTriggered, (data) => {
			received.push(data);
		});

		capturedOnEvent?.(AdminEventType.UpdateTriggered, {
			host_id: 'host-1',
			software_item_id: 'item-A',
			update_history_id: 'hist-A',
			status: 'pending'
		});
		capturedOnEvent?.(AdminEventType.UpdateTriggered, {
			host_id: 'host-1',
			software_item_id: 'item-B',
			update_history_id: 'hist-B',
			status: 'pending'
		});

		await vi.advanceTimersByTimeAsync(200);
		expect(received).toHaveLength(2);

		unsub();
	});

	it('two UpdateTriggered events with same update_history_id on same host are debounced into one', async () => {
		const { subscribeToEvent } = await import('#lib/stores/events.svelte.ts');

		const received: unknown[] = [];
		const unsub = subscribeToEvent(AdminEventType.UpdateTriggered, (data) => {
			received.push(data);
		});

		capturedOnEvent?.(AdminEventType.UpdateTriggered, {
			host_id: 'host-1',
			software_item_id: 'item-A',
			update_history_id: 'hist-A',
			status: 'pending'
		});
		capturedOnEvent?.(AdminEventType.UpdateTriggered, {
			host_id: 'host-1',
			software_item_id: 'item-A',
			update_history_id: 'hist-A',
			status: 'in_progress'
		});

		await vi.advanceTimersByTimeAsync(200);
		expect(received).toHaveLength(1);

		unsub();
	});
});
