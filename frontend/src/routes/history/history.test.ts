import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { flushSync } from 'svelte';
import { Actions, type UpdateHistoryResponse } from '#lib/api/index.ts';
import { page } from '$app/state';
import { goto } from '$app/navigation';
import type { InteractiveCallbacks } from '#lib/interactive.ts';

const interactiveMocks = vi.hoisted(() => ({
	disconnect: vi.fn(),
	sendSignal: vi.fn(),
	sendInput: vi.fn()
}));

// Captures the callbacks object passed to `connectInteractiveSession` so tests
// can drive `onOutput`/`onStdinAttention` directly, as the real WebSocket
// handler would.
let capturedCallbacks: InteractiveCallbacks | undefined;

// Mock xterm.js so tests can simulate typed input via `onDataHandler` without
// depending on the real terminal/canvas rendering pipeline (same pattern as
// TerminalOutput.test.ts).
const xtermMocks = vi.hoisted(() => {
	class MockTerminal {
		options: Record<string, unknown>;
		loadAddon = vi.fn();
		open = vi.fn();
		onData = vi.fn((handler: (data: string) => void) => {
			this.onDataHandler = handler;
			const dispose = vi.fn(() => {
				if (this.onDataHandler === handler) {
					this.onDataHandler = null;
				}
			});
			return { dispose };
		});
		write = vi.fn();
		clear = vi.fn();
		dispose = vi.fn();
		onDataHandler: ((data: string) => void) | null = null;

		constructor(options: Record<string, unknown>) {
			this.options = options;
			xtermMocks.terminalInstances.push(this);
		}
	}

	class MockFitAddon {
		fit = vi.fn();
	}

	class MockWebLinksAddon {}

	return {
		terminalInstances: [] as MockTerminal[],
		MockTerminal,
		MockFitAddon,
		MockWebLinksAddon
	};
});

vi.mock('@xterm/xterm', () => ({
	Terminal: xtermMocks.MockTerminal
}));

vi.mock('@xterm/addon-fit', () => ({
	FitAddon: xtermMocks.MockFitAddon
}));

vi.mock('@xterm/addon-web-links', () => ({
	WebLinksAddon: xtermMocks.MockWebLinksAddon
}));

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

vi.mock('#lib/api/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api/index.ts')>()),
	listUpdateHistory: vi.fn(),
	triggerUpdate: vi.fn(),
	listSoftwareItems: vi.fn(),
	getUpdateHistory: vi.fn(),
	getSoftwareItem: vi.fn()
}));

vi.mock('#lib/auth.svelte.ts', () => ({
	getUser: vi.fn(() => null)
}));

vi.mock('#lib/notifications.svelte.ts', () => ({
	showSuccess: vi.fn(),
	showError: vi.fn()
}));

vi.mock('#lib/interactive.ts', () => ({
	connectInteractiveSession: vi.fn((_id: string, callbacks: InteractiveCallbacks) => {
		capturedCallbacks = callbacks;
		return interactiveMocks;
	})
}));

vi.mock('#lib/sse.ts', () => ({
	connectEventStream: vi.fn(() => () => {})
}));

import HistoryPage, {
	statusLabel,
	statusBadgeTone,
	historyStatusGlyph,
	historyStatusGlyphClasses
} from './+page.svelte';
import * as api from '#lib/api/index.ts';
import * as auth from '#lib/auth.svelte.ts';

const user = {
	id: '00000000-0000-0000-0000-000000000102',
	email: 'history@example.com',
	first_name: 'History',
	last_name: 'User',
	has_pending_email_change: false,
	actions: [Actions.SOFTWARE_READ, Actions.UPDATES_TRIGGER],
	authority: 'ok' as const
};

const queuedItem = {
	id: 'hist-queued',
	host_id: 'host-1',
	host_name: 'prod-01',
	software_item_id: 'software-1',
	software_item_name: 'nginx',
	from_version: '1.24.0',
	to_version: '1.25.0',
	status: 'queued',
	started_at: '2026-02-01T10:00:00Z',
	completed_at: null,
	output: '',
	output_truncated: true,
	interactive: false,
	actor_type: 'user',
	actor_id: 'actor-1',
	actor_name: 'Alice Smith',
	created_at: '2026-02-01T10:00:00Z',
	update_category: 'unknown'
} satisfies UpdateHistoryResponse;

const completedItem = {
	id: 'hist-completed',
	host_id: 'host-5',
	host_name: 'prod-05',
	software_item_id: 'software-5',
	software_item_name: 'grafana',
	from_version: '11.0.0',
	to_version: '11.1.0',
	status: 'completed',
	started_at: '2026-02-01T08:00:00Z',
	completed_at: '2026-02-01T08:10:00Z',
	output: 'Completed.',
	output_truncated: false,
	interactive: false,
	actor_type: 'user',
	actor_id: 'actor-5',
	actor_name: 'Bob Jones',
	created_at: '2026-02-01T08:00:00Z',
	update_category: 'unknown'
} satisfies UpdateHistoryResponse;

const failedItem = {
	id: 'hist-failed',
	host_id: 'host-2',
	host_name: 'prod-02',
	software_item_id: 'software-2',
	software_item_name: 'redis',
	from_version: '7.0.0',
	to_version: '7.2.0',
	status: 'failed',
	started_at: '2026-01-31T09:30:00Z',
	completed_at: '2026-01-31T09:45:00Z',
	output: 'Error output',
	output_truncated: false,
	interactive: false,
	actor_type: 'user',
	actor_id: 'actor-2',
	actor_name: 'Carol Lee',
	created_at: '2026-01-31T09:30:00Z',
	update_category: 'unknown'
} satisfies UpdateHistoryResponse;

const inProgressItem = {
	id: 'hist-in-progress',
	host_id: 'host-3',
	host_name: 'prod-03',
	software_item_id: 'software-3',
	software_item_name: 'postgresql',
	from_version: '16.1',
	to_version: '16.2',
	status: 'in_progress',
	started_at: '2026-01-30T08:00:00Z',
	completed_at: null,
	output: '',
	output_truncated: false,
	interactive: true,
	actor_type: 'user',
	actor_id: 'actor-3',
	actor_name: 'Dave Kim',
	created_at: '2026-01-30T08:00:00Z',
	update_category: 'unknown'
} satisfies UpdateHistoryResponse;

const pendingItem = {
	id: 'hist-pending',
	host_id: 'host-4',
	host_name: 'prod-04',
	software_item_id: 'software-4',
	software_item_name: 'docker',
	from_version: '27.0.0',
	to_version: '27.1.0',
	status: 'pending',
	started_at: '2026-01-30T12:00:00Z',
	completed_at: null,
	output: '',
	output_truncated: false,
	interactive: false,
	actor_type: 'user',
	actor_id: 'actor-4',
	actor_name: 'Eve Park',
	created_at: '2026-01-30T12:00:00Z',
	update_category: 'unknown'
} satisfies UpdateHistoryResponse;

const interruptedItem = {
	id: 'hist-interrupted',
	host_id: 'host-6',
	host_name: 'prod-06',
	software_item_id: 'software-6',
	software_item_name: 'caddy',
	from_version: '2.7.0',
	to_version: '2.8.0',
	status: 'interrupted',
	started_at: '2026-01-30T07:00:00Z',
	completed_at: '2026-01-30T07:05:00Z',
	output: 'Connection lost.',
	output_truncated: false,
	interactive: false,
	actor_type: 'user',
	actor_id: 'actor-6',
	actor_name: 'Frank Ng',
	created_at: '2026-01-30T07:00:00Z',
	update_category: 'unknown'
} satisfies UpdateHistoryResponse;

describe('interrupted status helpers', () => {
	it('labels interrupted', () => {
		expect(statusLabel('interrupted')).toBe('Interrupted');
	});

	it('uses a warning tone distinct from the danger tone used for failed', () => {
		expect(statusBadgeTone('interrupted')).toBe('warning');
		expect(statusBadgeTone('interrupted')).not.toBe(statusBadgeTone('failed'));
	});

	it('maps interrupted to a non-empty glyph distinct from failed', () => {
		const glyph = historyStatusGlyph('interrupted');
		expect(glyph).not.toBe('');
		expect(glyph).not.toBe(historyStatusGlyph('failed'));
	});

	it('uses warning styling classes for the interrupted glyph', () => {
		expect(historyStatusGlyphClasses('interrupted')).toContain('--color-warning');
	});
});

describe('History Route', () => {
	beforeAll(() => {
		class ResizeObserverMock {
			observe = vi.fn();
			disconnect = vi.fn();
		}
		vi.stubGlobal('ResizeObserver', ResizeObserverMock);
		vi.stubGlobal(
			'matchMedia',
			vi.fn(() => ({
				matches: false,
				media: '',
				onchange: null,
				addEventListener: vi.fn(),
				removeEventListener: vi.fn(),
				addListener: vi.fn(),
				removeListener: vi.fn(),
				dispatchEvent: vi.fn(() => false)
			}))
		);
	});

	beforeEach(() => {
		Object.defineProperty(page, 'url', {
			value: new URL('http://localhost/history'),
			configurable: true
		});
		vi.useFakeTimers();
		vi.setSystemTime(new Date('2026-02-01T12:00:00Z'));
		vi.mocked(auth.getUser).mockReturnValue(user);
		vi.mocked(api.listUpdateHistory).mockResolvedValue({
			data: {
				items: [queuedItem, completedItem, failedItem, inProgressItem, pendingItem],
				total: 5,
				page: 1,
				per_page: 25,
				total_pages: 1
			}
		} as unknown as Awaited<ReturnType<typeof api.listUpdateHistory>>);
		capturedCallbacks = undefined;
		xtermMocks.terminalInstances.length = 0;
	});

	afterEach(() => {
		vi.clearAllMocks();
		vi.useRealTimers();
	});

	afterAll(() => {
		vi.unstubAllGlobals();
	});

	it('renders chronological feed entries with required glyphs and date grouping', async () => {
		render(HistoryPage);

		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());
		expect(document.querySelector('[data-ui="page-shell"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="section-card"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="history-feed-list"]')).toBeInTheDocument();
		const nginxEntryTitle = screen.getByText('nginx on prod-01');
		expect(nginxEntryTitle).toBeInTheDocument();
		const nginxEntry = nginxEntryTitle.closest('article');
		expect(nginxEntry).not.toBeNull();
		expect(nginxEntry).toHaveTextContent(/1\.24\.0\s*→\s*1\.25\.0/);
		expect(screen.getAllByRole('button', { name: /view logs/i }).length).toBeGreaterThan(0);
		expect(screen.getByText('Today')).toBeInTheDocument();
		expect(screen.getByText('Yesterday')).toBeInTheDocument();
		const glyphTexts = [...document.querySelectorAll('[data-ui="history-status-glyph"]')]
			.map((glyph) => glyph.textContent?.trim())
			.filter((value): value is string => Boolean(value));
		expect(glyphTexts).toEqual(expect.arrayContaining(['✓', '✕', '↑', '·']));
	});

	it('renders the Interrupted badge for an interrupted feed entry', async () => {
		vi.mocked(api.listUpdateHistory).mockResolvedValue({
			data: {
				items: [interruptedItem],
				total: 1,
				page: 1,
				per_page: 25,
				total_pages: 1
			}
		} as unknown as Awaited<ReturnType<typeof api.listUpdateHistory>>);

		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const entry = screen.getByText('caddy on prod-06').closest('article')!;
		expect(within(entry).getByText('Interrupted')).toBeInTheDocument();
	});

	it('opens waiting-state output in the shared terminal modal shell', async () => {
		render(HistoryPage);

		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());
		const nginxEntry = screen.getByText('nginx on prod-01').closest('article')!;
		const viewLogButton = within(nginxEntry).getByRole('button', { name: /view logs/i });
		expect(viewLogButton).not.toBeNull();
		await fireEvent.click(viewLogButton);

		const waitingMessage = await screen.findByText(/waiting for another update/i);
		const shell = document.querySelector('[data-ui="terminal-shell"]');
		expect(shell).toBeInTheDocument();
		expect(waitingMessage.closest('[data-ui="terminal-shell"]')).toBe(shell);
		expect(screen.getByText('Output truncated')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="terminal-critical-banner"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="terminal-empty-state"]')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="terminal-output"]')).not.toBeInTheDocument();
		expect(document.querySelector('[data-ui="terminal-shell"] [data-ui="callout"]')).not.toBeInTheDocument();

		expect(screen.queryByText('user (actor-1)')).not.toBeInTheDocument();
		await fireEvent.click(screen.getByRole('button', { name: /details/i }));
		expect(screen.getByText('Actor')).toBeInTheDocument();
		expect(screen.getByText('user (actor-1)')).toBeInTheDocument();
	});

	it('shows in-modal Ctrl+C for live entries and forwards SIGINT to the interactive session', async () => {
		render(HistoryPage);

		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());
		const pgEntry = screen.getByText('postgresql on prod-03').closest('article')!;
		const viewLogButton = within(pgEntry).getByRole('button', { name: /attach terminal/i });
		expect(viewLogButton).not.toBeNull();
		await fireEvent.click(viewLogButton);
		vi.runOnlyPendingTimers();

		const sigintButton = await screen.findByRole('button', { name: 'Ctrl+C' });
		expect(sigintButton.closest('[data-ui="terminal-shell"]')).toBeInTheDocument();
		await fireEvent.click(sigintButton);
		expect(interactiveMocks.sendSignal).toHaveBeenCalledWith(2);
	});

	describe('interactive terminal input gating (PTY evidence)', () => {
		// `TerminalOutput` snapshots `liveMode` (derived from `onInput`) only at
		// construction time, so an unlock transition updates the existing xterm
		// instance's options in place rather than recreating it. Read the latest
		// instance via this helper anyway, so tests stay valid regardless of
		// remount behavior.
		function latestTerminal() {
			const terminal = xtermMocks.terminalInstances.at(-1);
			expect(terminal).toBeDefined();
			return terminal!;
		}

		async function openInteractiveModal() {
			render(HistoryPage);
			await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());
			const pgEntry = screen.getByText('postgresql on prod-03').closest('article')!;
			const attachButton = within(pgEntry).getByRole('button', { name: /attach terminal/i });
			await fireEvent.click(attachButton);
			vi.runOnlyPendingTimers();
			await screen.findByRole('button', { name: 'Ctrl+C' });
			expect(capturedCallbacks).toBeDefined();
			return pgEntry;
		}

		it('(a) keeps stdin disabled with no evidence yet', async () => {
			await openInteractiveModal();

			const terminal = latestTerminal();
			expect(terminal.options.disableStdin).toBe(true);
			terminal.onDataHandler?.('ls\n');
			expect(interactiveMocks.sendInput).not.toHaveBeenCalled();
		});

		it('(b) does not unlock on pre-promotion hook/system output frames', async () => {
			await openInteractiveModal();

			capturedCallbacks?.onOutput?.({
				id: 'line-1',
				text: 'running pre-hook…\n',
				stream: 'pre_hook',
				timestamp: '2026-02-01T12:00:00Z',
				seq: 1
			});
			capturedCallbacks?.onOutput?.({
				id: 'line-2',
				text: 'starting update pipeline\n',
				stream: 'system',
				timestamp: '2026-02-01T12:00:01Z',
				seq: 2
			});
			flushSync();

			const terminal = latestTerminal();
			expect(terminal.options.disableStdin).toBe(true);
			terminal.onDataHandler?.('ls\n');
			expect(interactiveMocks.sendInput).not.toHaveBeenCalled();
		});

		it('(c) unlocks on the first stdout output frame and forwards typed input', async () => {
			await openInteractiveModal();

			capturedCallbacks?.onOutput?.({
				id: 'line-3',
				text: 'Reading package lists...\n',
				stream: 'stdout',
				timestamp: '2026-02-01T12:00:02Z',
				seq: 3
			});
			flushSync();

			const terminal = latestTerminal();
			expect(terminal.options.disableStdin).toBe(false);
			terminal.onDataHandler?.('y\n');
			expect(interactiveMocks.sendInput).toHaveBeenCalledWith('y\n');
		});

		it('(d) acceptance: zero-output case unlocks only via stdin_attention', async () => {
			await openInteractiveModal();

			// No onOutput calls of any kind (no stdout, no hook/system frames).
			expect(latestTerminal().options.disableStdin).toBe(true);

			capturedCallbacks?.onStdinAttention?.(null);
			flushSync();

			const terminal = latestTerminal();
			expect(terminal.options.disableStdin).toBe(false);
			terminal.onDataHandler?.('y\n');
			expect(interactiveMocks.sendInput).toHaveBeenCalledWith('y\n');
		});

		it('(e) reconnecting the same item re-locks input until fresh evidence', async () => {
			const pgEntry = await openInteractiveModal();

			capturedCallbacks?.onOutput?.({
				id: 'line-4',
				text: 'unlocked\n',
				stream: 'stdout',
				timestamp: '2026-02-01T12:00:03Z',
				seq: 4
			});
			flushSync();
			expect(latestTerminal().options.disableStdin).toBe(false);

			// Close and reattach — simulates a reconnect against the same item.
			await fireEvent.click(screen.getByRole('button', { name: 'Close terminal' }));
			await fireEvent.click(within(pgEntry).getByRole('button', { name: /attach terminal/i }));
			vi.runOnlyPendingTimers();
			await screen.findByRole('button', { name: 'Ctrl+C' });

			const reconnectedTerminal = latestTerminal();
			expect(reconnectedTerminal.options.disableStdin).toBe(true);
			reconnectedTerminal.onDataHandler?.('ls\n');
			expect(interactiveMocks.sendInput).not.toHaveBeenCalled();
		});

		it('(f) regression: the unlock transition updates the existing xterm instance instead of remounting it', async () => {
			await openInteractiveModal();

			const instanceCountBeforeUnlock = xtermMocks.terminalInstances.length;
			const terminalBeforeUnlock = latestTerminal();
			terminalBeforeUnlock.write('$ apt upgrade\r\n');
			expect(terminalBeforeUnlock.options.disableStdin).toBe(true);

			capturedCallbacks?.onOutput?.({
				id: 'line-5',
				text: 'Do you want to continue? [Y/n] ',
				stream: 'stdout',
				timestamp: '2026-02-01T12:00:04Z',
				seq: 5
			});
			flushSync();

			// No new xterm instance was constructed across the flip — the buffered
			// output written above must survive, since it is never replayed in live
			// mode (see TerminalOutput.svelte's replay effect, which only fires
			// when !liveMode).
			expect(xtermMocks.terminalInstances.length).toBe(instanceCountBeforeUnlock);
			expect(terminalBeforeUnlock.dispose).not.toHaveBeenCalled();

			// The SAME instance had its options flipped in place by the runtime
			// options effect.
			const terminalAfterUnlock = latestTerminal();
			expect(terminalAfterUnlock).toBe(terminalBeforeUnlock);
			expect(terminalAfterUnlock.options.disableStdin).toBe(false);
			terminalAfterUnlock.onDataHandler?.('y\n');
			expect(interactiveMocks.sendInput).toHaveBeenCalledWith('y\n');
		});
	});

	describe('status filter (FilterBar)', () => {
		it('renders the status Select inside the FilterBar with no separate Filters SectionCard', async () => {
			render(HistoryPage);
			await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

			const filterBar = document.querySelector('[data-ui="filter-bar"]');
			expect(filterBar).not.toBeNull();
			const select = filterBar!.querySelector('#history-status-filter') as HTMLSelectElement | null;
			expect(select).not.toBeNull();
			// 7 options: all, in_progress, queued, pending, failed, interrupted, completed
			expect(select!.querySelectorAll('option')).toHaveLength(7);
			// No separate Filters SectionCard heading.
			expect(screen.queryByRole('heading', { name: 'Filters' })).not.toBeInTheDocument();
		});

		it('changing the status select calls goto with the new status param', async () => {
			render(HistoryPage);
			await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

			vi.mocked(goto).mockClear();
			const select = document.querySelector('#history-status-filter') as HTMLSelectElement;
			expect(select).not.toBeNull();
			await fireEvent.change(select, { target: { value: 'completed' } });
			expect(vi.mocked(goto)).toHaveBeenCalled();
			const target = vi.mocked(goto).mock.calls[0][0] as URL;
			expect(target.searchParams.get('status')).toBe('completed');
		});

		it('reads status=completed from the URL on initial render', async () => {
			Object.defineProperty(page, 'url', {
				value: new URL('http://localhost/history?status=completed'),
				configurable: true
			});
			vi.mocked(api.listUpdateHistory).mockResolvedValue({
				data: {
					items: [completedItem],
					total: 1,
					page: 1,
					per_page: 25,
					total_pages: 1
				}
			} as unknown as Awaited<ReturnType<typeof api.listUpdateHistory>>);
			render(HistoryPage);
			await waitFor(() => expect(vi.mocked(api.listUpdateHistory)).toHaveBeenCalled());
			const lastCall = vi.mocked(api.listUpdateHistory).mock.calls.at(-1);
			expect(lastCall?.[0]).toMatchObject({ query: { status: 'completed' } });
		});
	});

	describe('per-row action buttons', () => {
		it('renders View logs for non-interactive idle row', async () => {
			render(HistoryPage);
			await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

			// completedItem: interactive=false, status=completed, not expanded
			const viewButtons = screen.getAllByRole('button', { name: /view logs/i });
			expect(viewButtons.length).toBeGreaterThan(0);
		});

		it('renders Attach terminal for interactive in_progress row when collapsed', async () => {
			render(HistoryPage);
			await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

			// inProgressItem: interactive=true, status=in_progress
			const attachButton = screen.getByRole('button', { name: /attach terminal/i });
			expect(attachButton).toBeInTheDocument();
		});
	});

	it('renders the summary strip only on page 1 with the all filter', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const summaryStrip = document.querySelector('[data-ui="history-summary-strip"]') as HTMLElement;
		expect(within(summaryStrip).getByText('Running')).toBeInTheDocument();
		expect(within(summaryStrip).getByText('Waiting')).toBeInTheDocument();
		expect(within(summaryStrip).getByText('Failed')).toBeInTheDocument();
		expect(within(summaryStrip).getByText('Completed')).toBeInTheDocument();
	});

	it('hides the summary strip for non-all filters and later pages', async () => {
		Object.defineProperty(page, 'url', {
			value: new URL('http://localhost/history?status=completed&page=2'),
			configurable: true
		});
		vi.mocked(api.listUpdateHistory).mockResolvedValue({
			data: {
				items: [completedItem],
				total: 5,
				page: 2,
				per_page: 25,
				total_pages: 2
			}
		} as unknown as Awaited<ReturnType<typeof api.listUpdateHistory>>);

		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		expect(document.querySelector('[data-ui="history-summary-strip"]')).toBeNull();
	});

	it('does not render the summary strip while the page-1 all-results load is pending', async () => {
		vi.mocked(api.listUpdateHistory).mockImplementation(
			() => new Promise(() => undefined) as ReturnType<typeof api.listUpdateHistory>
		);

		render(HistoryPage);
		expect(screen.getByText('Loading update history…')).toBeInTheDocument();
		expect(document.querySelector('[data-ui="history-summary-strip"]')).toBeNull();
	});

	it('renders actor display names in collapsed row metadata', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const nginxEntry = screen.getByText('nginx on prod-01').closest('article')!;
		expect(nginxEntry).toHaveTextContent('Triggered by user Alice Smith');
	});

	it('does not render the Input Required badge in the feed', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		expect(screen.queryByText(/input required/i)).not.toBeInTheDocument();
	});

	it('falls back to trigger source unknown when actor type is missing', async () => {
		vi.mocked(api.listUpdateHistory).mockResolvedValue({
			data: {
				items: [{ ...queuedItem, actor_type: '', actor_name: null }],
				total: 1,
				page: 1,
				per_page: 25,
				total_pages: 1
			}
		} as unknown as Awaited<ReturnType<typeof api.listUpdateHistory>>);

		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		expect(screen.getByText('Trigger source unknown')).toBeInTheDocument();
	});

	it('falls back to type-only label when actor name is absent', async () => {
		vi.mocked(api.listUpdateHistory).mockResolvedValue({
			data: {
				items: [{ ...queuedItem, actor_type: 'user', actor_name: null }],
				total: 1,
				page: 1,
				per_page: 25,
				total_pages: 1
			}
		} as unknown as Awaited<ReturnType<typeof api.listUpdateHistory>>);

		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		expect(screen.getByText('Triggered by user')).toBeInTheDocument();
	});

	it('renders summary bucket counts that match fixture data', async () => {
		// Default mock has 5 items:
		// queuedItem (queued)         -> Waiting
		// completedItem (completed)   -> Completed
		// failedItem (failed)         -> Failed
		// inProgressItem (in_progress)-> Running
		// pendingItem (pending)       -> Waiting
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const summaryStrip = document.querySelector('[data-ui="history-summary-strip"]') as HTMLElement;
		expect(summaryStrip).not.toBeNull();

		const bucketBy = (label: string) => within(summaryStrip).getByText(label).closest('div') as HTMLElement;

		expect(within(bucketBy('Running')).getByText('1')).toBeInTheDocument();
		expect(within(bucketBy('Waiting')).getByText('2')).toBeInTheDocument();
		expect(within(bucketBy('Failed')).getByText('1')).toBeInTheDocument();
		expect(within(bucketBy('Completed')).getByText('1')).toBeInTheDocument();
	});

	it('keeps stable visible row action labels after opening the modal', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const pgEntry = screen.getByText('postgresql on prod-03').closest('article')!;
		const attachBtn = screen.getByRole('button', { name: 'Attach terminal' });
		await fireEvent.click(attachBtn);
		vi.runOnlyPendingTimers();

		expect(pgEntry).toHaveTextContent('Attach terminal');
		expect(within(pgEntry).queryByRole('button', { name: /close terminal/i })).not.toBeInTheDocument();
	});

	it('does not render aria-expanded on row actions', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const action = screen.getByRole('button', { name: 'Attach terminal' });
		expect(action).not.toHaveAttribute('aria-expanded');
	});

	it('does not close the modal when clicking the action for the already-open row', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const attachBtn = screen.getByRole('button', { name: 'Attach terminal' });
		await fireEvent.click(attachBtn);
		vi.runOnlyPendingTimers();
		expect(document.querySelector('[data-ui="terminal-shell"]')).toBeInTheDocument();

		await fireEvent.click(attachBtn);
		expect(document.querySelector('[data-ui="terminal-shell"]')).toBeInTheDocument();
	});

	it('retargets the existing modal when clicking a different row action', async () => {
		render(HistoryPage);
		await waitFor(() => expect(screen.getByText('Update History')).toBeInTheDocument());

		const grafanaButton = screen
			.getByText('grafana on prod-05')
			.closest('article')!
			.querySelector('button') as HTMLElement;
		await fireEvent.click(grafanaButton);
		expect(await screen.findByRole('dialog', { name: 'grafana on prod-05' })).toBeInTheDocument();

		const secondButton = screen
			.getByText('nginx on prod-01')
			.closest('article')!
			.querySelector('button') as HTMLElement;
		await fireEvent.click(secondButton);

		expect(await screen.findByRole('dialog', { name: 'nginx on prod-01' })).toBeInTheDocument();
		expect(screen.queryByRole('dialog', { name: 'grafana on prod-05' })).not.toBeInTheDocument();
	});
});
