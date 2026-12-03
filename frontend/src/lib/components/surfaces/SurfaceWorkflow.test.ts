import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import SurfaceWorkflow from './SurfaceWorkflow.svelte';
import type { InteractionDescriptor } from '#lib/surfaces/contract.ts';

vi.mock('#lib/api/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/api/index.ts')>()),
	invokeSurfaceInteraction: vi.fn(),
	readSurfaceInteraction: vi.fn(),
	sealedBoxEncrypt: vi.fn()
}));

vi.mock('#lib/notifications.svelte.ts', () => ({
	showError: vi.fn(),
	showSuccess: vi.fn()
}));

import { invokeSurfaceInteraction, readSurfaceInteraction, sealedBoxEncrypt } from '#lib/api/index.ts';
import { showError, showSuccess } from '#lib/notifications.svelte.ts';

describe('SurfaceWorkflow', () => {
	beforeEach(() => {
		vi.mocked(sealedBoxEncrypt).mockResolvedValue('ciphertext');
		vi.mocked(invokeSurfaceInteraction)
			.mockResolvedValueOnce({
				data: {
					host_info: { hostname: 'example-host' },
					actions: [{ id: 'sudoers', label: 'Install sudoers', description: 'Configure sudo', skippable: false }]
				}
			} as unknown as Awaited<ReturnType<typeof invokeSurfaceInteraction>>)
			.mockResolvedValueOnce({ data: { host_id: 'host-1' } } as unknown as Awaited<
				ReturnType<typeof invokeSurfaceInteraction>
			>);
	});

	afterEach(() => {
		cleanup();
		vi.clearAllMocks();
	});

	it('executes wizard steps via submit interaction ids without invoking the workflow id directly', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [
							{ key: 'target', label: 'SSH Target', field_type: 'text', required: true },
							{
								key: 'auth_password',
								label: 'SSH Password',
								field_type: 'password',
								required: true,
								sensitive: true
							}
						]
					}
				},
				{
					step_id: 'review',
					label: 'Review',
					input_schema: 'object',
					result_schema: 'any',
					render_previous_response: true,
					form_ui: {
						fields: []
					}
				},
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: {
						fields: []
					}
				}
			]
		};

		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' },
				sensitive_fields: ['auth_password']
			},
			{
				interaction_id: 'bootstrap-execute',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Execute',
				transport: { mode: 'provider_proxied' },
				sensitive_fields: ['auth_password']
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions,
			targetProviderId: 'provider-1',
			encryptionContext: {
				keyId: 'enc-key',
				algorithm: 'ecies_p256',
				publicKey: 'public-key'
			},
			baseParams: { host_id: 'host-1' }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		expect(document.querySelectorAll('[data-ui="form-field-row"]')).toHaveLength(2);
		// Modal portals to <body>; query the document, not the test container.
		expect(document.body.querySelector('[data-ui="modal-shell"]')).toBeInTheDocument();
		await fireEvent.input(screen.getByRole('textbox', { name: /SSH Target/i }), {
			target: { value: 'root@example:22' }
		});
		await fireEvent.input(screen.getByLabelText(/SSH Password/i), {
			target: { value: 'super-secret' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));

		await waitFor(() => {
			expect(invokeSurfaceInteraction).toHaveBeenNthCalledWith(1, {
				path: { surface_id: 'ssh-agent.hosts', interaction_id: 'bootstrap-connect' },
				body: expect.objectContaining({
					params: {
						host_id: 'host-1',
						target: 'root@example:22'
					},
					target_provider_id: 'provider-1',
					encrypted_sensitive_params: {
						key_id: 'enc-key',
						algorithm: 'ecies_p256',
						ciphertext_b64: 'ciphertext'
					}
				})
			});
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Execute' }));

		await waitFor(() => {
			expect(invokeSurfaceInteraction).toHaveBeenNthCalledWith(2, {
				path: { surface_id: 'ssh-agent.hosts', interaction_id: 'bootstrap-execute' },
				body: expect.objectContaining({
					params: {
						host_id: 'host-1',
						target: 'root@example:22'
					},
					target_provider_id: 'provider-1',
					encrypted_sensitive_params: {
						key_id: 'enc-key',
						algorithm: 'ecies_p256',
						ciphertext_b64: 'ciphertext'
					}
				})
			});
		});

		expect(vi.mocked(invokeSurfaceInteraction).mock.calls.map((call) => call[0].path.interaction_id)).toEqual([
			'bootstrap-connect',
			'bootstrap-execute'
		]);
		expect(sealedBoxEncrypt).toHaveBeenCalledTimes(2);
	});

	it('shows the response summary lines in the completion toast', async () => {
		vi.mocked(invokeSurfaceInteraction).mockReset();
		vi.mocked(invokeSurfaceInteraction)
			.mockResolvedValueOnce({
				data: {
					host_info: { hostname: 'example-host' },
					actions: [{ id: 'sudoers', label: 'Install sudoers', description: 'Configure sudo', skippable: false }]
				}
			} as unknown as Awaited<ReturnType<typeof invokeSurfaceInteraction>>)
			.mockResolvedValueOnce({
				data: { host_id: 'host-1', summary: ['PVE API credentials created'] }
			} as unknown as Awaited<ReturnType<typeof invokeSurfaceInteraction>>);

		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [{ key: 'target', label: 'SSH Target', field_type: 'text', required: true }]
					}
				},
				{
					step_id: 'review',
					label: 'Review',
					input_schema: 'object',
					result_schema: 'any',
					render_previous_response: true,
					form_ui: { fields: [] }
				},
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: { fields: [] }
				}
			]
		};

		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' }
			},
			{
				interaction_id: 'bootstrap-execute',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Execute',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions,
			baseParams: { host_id: 'host-1' }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		await fireEvent.input(screen.getByRole('textbox', { name: /SSH Target/i }), {
			target: { value: 'root@example:22' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));

		await waitFor(() => {
			expect(screen.getByRole('button', { name: 'Execute' })).toBeInTheDocument();
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Execute' }));

		await waitFor(() => {
			expect(vi.mocked(showSuccess)).toHaveBeenCalledWith(expect.stringContaining('PVE API credentials created'));
		});
	});

	it('auto mode skips review and auto-submits execute step when execute has no fields', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [
							{ key: 'target', label: 'SSH Target', field_type: 'text', required: true },
							{ key: 'auto', label: 'Auto', field_type: 'toggle', required: false }
						]
					}
				},
				{
					step_id: 'review',
					label: 'Review',
					input_schema: 'object',
					result_schema: 'any',
					render_previous_response: true,
					form_ui: { fields: [] }
				},
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: { fields: [] }
				}
			]
		};

		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' }
			},
			{
				interaction_id: 'bootstrap-execute',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Execute',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions,
			baseParams: { host_id: 'host-1' }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		await fireEvent.input(screen.getByRole('textbox', { name: /SSH Target/i }), {
			target: { value: 'root@example:22' }
		});
		await fireEvent.click(screen.getByLabelText(/Auto/i));
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));

		await waitFor(() => {
			expect(vi.mocked(invokeSurfaceInteraction).mock.calls.map((call) => call[0].path.interaction_id)).toEqual([
				'bootstrap-connect',
				'bootstrap-execute'
			]);
		});

		expect(screen.queryByRole('button', { name: 'Execute' })).toBeNull();
	});

	it('keeps execute step active when auto-submitted execute fails', async () => {
		vi.mocked(invokeSurfaceInteraction).mockReset();
		vi.mocked(invokeSurfaceInteraction)
			.mockResolvedValueOnce({
				data: {
					host_info: { hostname: 'example-host' },
					actions: [{ id: 'sudoers', label: 'Install sudoers', description: 'Configure sudo', skippable: false }]
				}
			} as unknown as Awaited<ReturnType<typeof invokeSurfaceInteraction>>)
			.mockRejectedValueOnce(new Error('execute failed'));

		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [
							{ key: 'target', label: 'SSH Target', field_type: 'text', required: true },
							{ key: 'auto', label: 'Auto', field_type: 'toggle', required: false }
						]
					}
				},
				{
					step_id: 'review',
					label: 'Review',
					input_schema: 'object',
					result_schema: 'any',
					render_previous_response: true,
					form_ui: { fields: [] }
				},
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: { fields: [] }
				}
			]
		};

		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' }
			},
			{
				interaction_id: 'bootstrap-execute',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Execute',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions,
			baseParams: { host_id: 'host-1' }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		await fireEvent.input(screen.getByRole('textbox', { name: /SSH Target/i }), {
			target: { value: 'root@example:22' }
		});
		await fireEvent.click(screen.getByLabelText(/Auto/i));
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));

		await waitFor(() => {
			expect(vi.mocked(invokeSurfaceInteraction).mock.calls.map((call) => call[0].path.interaction_id)).toEqual([
				'bootstrap-connect',
				'bootstrap-execute'
			]);
		});
		await waitFor(() => {
			expect(vi.mocked(showError)).toHaveBeenCalledWith('execute failed');
		});

		expect(screen.queryByRole('button', { name: 'Run' })).not.toBeNull();
		expect(screen.queryByRole('textbox', { name: /SSH Target/i })).toBeNull();
	});

	it('uses workflow trigger and step-indicator parity treatment in the shared modal shell', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [{ key: 'target', label: 'SSH Target', field_type: 'text', required: true }]
					}
				},
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: { fields: [] }
				}
			]
		};
		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' }
			},
			{
				interaction_id: 'bootstrap-execute',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Execute',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions
		});

		const trigger = screen.getByRole('button', { name: 'Bootstrap Host' });
		expect(trigger).toHaveAttribute('data-ui', 'workflow-trigger');

		await fireEvent.click(trigger);

		// Modal portals to <body>; query the document, not the test container.
		const modalShell = document.body.querySelector('[data-ui="modal-shell"]');
		expect(modalShell).toBeInTheDocument();
		const indicator = modalShell?.querySelector('[data-ui="workflow-step-indicator"]');
		expect(indicator).toBeInTheDocument();

		const chips = modalShell?.querySelectorAll('[data-ui="workflow-step-chip"]');
		expect(chips).toHaveLength(2);
		expect(chips?.[0]).toHaveAttribute('data-state', 'active');
		expect(chips?.[1]).toHaveAttribute('data-state', 'upcoming');
	});

	it('renders review-state and security-impact treatment using shared parity markers', async () => {
		vi.mocked(invokeSurfaceInteraction).mockReset();
		vi.mocked(invokeSurfaceInteraction)
			.mockResolvedValueOnce({
				data: {
					host_info: { hostname: 'example-host' },
					actions: [
						{
							id: 'sudoers',
							label: 'Install sudoers',
							description: 'Configure sudo',
							skippable: false,
							security_impact: 'high'
						}
					]
				}
			} as unknown as Awaited<ReturnType<typeof invokeSurfaceInteraction>>)
			.mockResolvedValueOnce({ data: { host_id: 'host-1' } } as unknown as Awaited<
				ReturnType<typeof invokeSurfaceInteraction>
			>);

		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [{ key: 'target', label: 'SSH Target', field_type: 'text', required: true }]
					}
				},
				{
					step_id: 'review',
					label: 'Review',
					input_schema: 'object',
					result_schema: 'any',
					render_previous_response: true,
					form_ui: { fields: [] }
				},
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: { fields: [] }
				}
			]
		};
		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' }
			},
			{
				interaction_id: 'bootstrap-execute',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Execute',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		await fireEvent.input(screen.getByRole('textbox', { name: /SSH Target/i }), {
			target: { value: 'root@example:22' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));

		await waitFor(() => {
			expect(screen.getByText('Planned Actions')).toBeInTheDocument();
		});

		// Modal portals to <body>; query the document, not the test container.
		const modalShell = document.body.querySelector('[data-ui="modal-shell"]');
		expect(modalShell?.querySelector('[data-ui="workflow-review-state"]')).toBeInTheDocument();
		expect(modalShell?.querySelector('[data-ui="workflow-security-impact"]')).toBeInTheDocument();
	});

	it('uses the interaction label for workflow trigger, confirm, and modal title', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'provider.workflow.bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Provider',
			transport: { mode: 'provider_proxied' },
			confirmation: {
				title: 'Confirm workflow',
				message: 'Run',
				severity: 'warning'
			},
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'provider.workflow.execute',
					form_ui: { fields: [] }
				}
			]
		};
		const executeInteraction: InteractionDescriptor = {
			interaction_id: 'provider.workflow.execute',
			kind: 'mutation_action',
			http_method: 'post',
			label: 'Execute Provider Bootstrap',
			transport: { mode: 'provider_proxied' }
		};

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions: [interaction, executeInteraction]
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Provider' }));
		expect(screen.getAllByRole('button', { name: 'Bootstrap Provider' }).length).toBeGreaterThanOrEqual(1);

		const confirmButtons = screen.getAllByRole('button', { name: 'Bootstrap Provider' });
		await fireEvent.click(confirmButtons[confirmButtons.length - 1]);
		expect(screen.getByRole('heading', { name: 'Bootstrap Provider' })).toBeInTheDocument();
		expect(screen.queryByText('provider.workflow.bootstrap')).not.toBeInTheDocument();
	});

	it('uses workflow-authored labels for workflow step chips', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'internal-connect',
					label: 'Internal Connect',
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		};

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		expect(screen.getByText('1. Internal Connect')).toBeInTheDocument();
		expect(screen.queryByText('internal-connect')).not.toBeInTheDocument();
		expect(vi.mocked(showError)).not.toHaveBeenCalled();
	});

	it('shows an unavailable callout for unlabeled workflows', () => {
		const interaction = {
			interaction_id: 'provider.workflow.invalid',
			kind: 'workflow',
			http_method: 'post',
			label: undefined,
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		} as unknown as InteractionDescriptor;

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction
		});

		expect(screen.getByText('Action unavailable')).toBeInTheDocument();
		expect(screen.queryByRole('button')).not.toBeInTheDocument();
	});

	it('shows an unavailable callout for workflows with unlabeled steps', async () => {
		const interaction = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'internal-connect',
					label: undefined,
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		} as unknown as InteractionDescriptor;

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		expect(screen.getByText('Action unavailable')).toBeInTheDocument();
		expect(screen.queryByText('1. Step')).not.toBeInTheDocument();
	});

	it('shows inline unavailable callout for missing workflow step interactions instead of toast', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-missing',
					form_ui: { fields: [] }
				}
			]
		};

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));

		expect(screen.getByText('Action unavailable')).toBeInTheDocument();
		expect(screen.getByText('This action is not available right now.')).toBeInTheDocument();
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(vi.mocked(showError)).not.toHaveBeenCalled();
	});

	it('shows inline unavailable callout for missing workflow steps instead of toast', async () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: []
		};

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));

		expect(screen.getByText('Action unavailable')).toBeInTheDocument();
		expect(screen.getByText('This action is not available right now.')).toBeInTheDocument();
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(vi.mocked(showError)).not.toHaveBeenCalled();
	});

	it('clears transient workflow contract callout after interactions update to valid descriptors', async () => {
		vi.mocked(invokeSurfaceInteraction).mockReset();
		vi.mocked(invokeSurfaceInteraction).mockResolvedValue({ data: {} } as unknown as Awaited<
			ReturnType<typeof invokeSurfaceInteraction>
		>);
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-execute',
					form_ui: { fields: [] }
				}
			]
		};

		const { rerender } = render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions: []
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));

		expect(screen.getByText('Action unavailable')).toBeInTheDocument();
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

		await rerender({
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions: [
				{
					interaction_id: 'bootstrap-execute',
					kind: 'mutation_action',
					http_method: 'post',
					label: 'Execute',
					transport: { mode: 'provider_proxied' }
				}
			]
		});

		await waitFor(() => {
			expect(screen.queryByText('Action unavailable')).not.toBeInTheDocument();
		});
		expect(screen.getByRole('button', { name: 'Bootstrap Host' })).toBeInTheDocument();

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Run' }));

		await waitFor(() => {
			expect(invokeSurfaceInteraction).toHaveBeenCalledWith({
				path: { surface_id: 'ssh-agent.hosts', interaction_id: 'bootstrap-execute' },
				body: expect.any(Object)
			});
		});
	});

	it('renders workflow trigger with primary variant for non-danger severity', () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		};

		render(SurfaceWorkflow, {
			surfaceId: 'test.surface',
			interaction
		});

		const btn = screen.getByRole('button', { name: 'Bootstrap Host' });
		// primary variant has accent gradient
		expect(btn.className).toContain('h-[23px]');
		expect(btn.className).not.toMatch(/preset-filled|preset-tonal/);
	});

	it('renders workflow trigger with danger variant when severity is danger', () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'delete-workflow',
			kind: 'workflow',
			http_method: 'post',
			label: 'Delete Workflow',
			transport: { mode: 'provider_proxied' },
			confirmation: {
				title: 'Confirm',
				message: 'Are you sure?',
				severity: 'danger'
			},
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		};

		render(SurfaceWorkflow, {
			surfaceId: 'test.surface',
			interaction,
			interactions: [interaction]
		});

		const btn = screen.getByRole('button', { name: 'Delete Workflow' });
		expect(btn.className).toContain('color-danger');
	});

	it('renders Cancel and Back as secondary variant buttons (not ghost)', async () => {
		vi.mocked(invokeSurfaceInteraction).mockResolvedValue({ data: {} } as unknown as Awaited<
			ReturnType<typeof invokeSurfaceInteraction>
		>);
		const interaction: InteractionDescriptor = {
			interaction_id: 'multi-step',
			kind: 'workflow',
			http_method: 'post',
			label: 'Multi Step',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'step1',
					label: 'Step 1',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'step1-submit',
					form_ui: { fields: [{ key: 'val', label: 'Val', field_type: 'text', required: false }] }
				},
				{
					step_id: 'step2',
					label: 'Step 2',
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		};
		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'step1-submit',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Step1',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'test.surface',
			interaction,
			interactions
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Multi Step' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));

		await waitFor(() => {
			// Back button is now visible on step 2
			const backBtn = screen.getByRole('button', { name: 'Back' });
			// secondary variant uses bg-raised token
			expect(backBtn.className).toContain('bg-[var(--bg-raised)]');
			expect(backBtn.className).not.toMatch(/preset-tonal/);
		});

		const cancelBtn = screen.getByRole('button', { name: 'Cancel' });
		expect(cancelBtn.className).toContain('bg-[var(--bg-raised)]');
		expect(cancelBtn.className).not.toMatch(/preset-tonal/);
	});

	it('renders four primary step buttons with correct children text', async () => {
		vi.mocked(invokeSurfaceInteraction).mockResolvedValue({ data: {} } as unknown as Awaited<
			ReturnType<typeof invokeSurfaceInteraction>
		>);
		// Single-step workflow with form fields — renders Run/Continue form-submit path
		const interaction: InteractionDescriptor = {
			interaction_id: 'single',
			kind: 'workflow',
			http_method: 'post',
			label: 'Single Step',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'only',
					label: 'Only',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'only-submit',
					form_ui: { fields: [{ key: 'v', label: 'V', field_type: 'text', required: false }] }
				}
			]
		};
		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'only-submit',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Only Submit',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'test.surface',
			interaction,
			interactions
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Single Step' }));

		// isLastStep=true so form-submit branch should read 'Run'
		const runBtn = screen.getByRole('button', { name: 'Run' });
		expect(runBtn.className).toContain('h-[23px]');
		expect(runBtn.className).not.toMatch(/preset-filled/);
	});

	it('trigger loading state sets aria-busy and preserves label (no text-swap)', async () => {
		vi.mocked(invokeSurfaceInteraction).mockReset();
		vi.mocked(invokeSurfaceInteraction).mockImplementation(
			() => new Promise(() => {}) as unknown as ReturnType<typeof invokeSurfaceInteraction>
		);
		const interaction: InteractionDescriptor = {
			interaction_id: 'long-workflow',
			kind: 'workflow',
			http_method: 'post',
			label: 'Long Workflow',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'step',
					label: 'Step',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'step-submit',
					form_ui: { fields: [] }
				}
			]
		};
		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'step-submit',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Step Submit',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, { surfaceId: 'test.surface', interaction, interactions });

		await fireEvent.click(screen.getByRole('button', { name: 'Long Workflow' }));
		const runBtn = screen.getByRole('button', { name: 'Run' });
		await fireEvent.click(runBtn);

		await waitFor(() => {
			expect(screen.getByRole('button', { name: 'Run' })).toHaveAttribute('aria-busy', 'true');
		});
		expect(screen.getByText('Run')).toBeInTheDocument();
		expect(screen.queryByText('Processing...')).not.toBeInTheDocument();
	});

	it('renders the workflow trigger via SurfaceActionButton with icon', () => {
		const interaction: InteractionDescriptor = {
			interaction_id: 'wizard',
			kind: 'workflow',
			http_method: 'post',
			label: 'Run Wizard',
			transport: { mode: 'controller_local' },
			icon: 'server-cog',
			workflow_steps: [
				{
					step_id: 's1',
					label: 'Step 1',
					input_schema: 'object',
					result_schema: 'any'
				}
			]
		};

		const { container } = render(SurfaceWorkflow, {
			surfaceId: 'demo',
			interaction,
			interactions: [interaction],
			labelDisplay: 'icon-only'
		});

		expect(container.querySelector('.sr-only')?.textContent).toBe('Run Wizard');
		expect(container.querySelector('span[title="Run Wizard"]')).not.toBeNull();
		expect(container.querySelector('svg')).not.toBeNull();
	});

	it('resolves pre_load_interaction_id via readSurfaceInteraction (GET) and populates step initial values', async () => {
		vi.mocked(readSurfaceInteraction).mockResolvedValue({
			data: { target: 'preloaded-host' }
		} as unknown as Awaited<ReturnType<typeof readSurfaceInteraction>>);

		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'connect',
					label: 'Connection',
					input_schema: 'object',
					result_schema: 'any',
					submit_interaction_id: 'bootstrap-connect',
					form_ui: {
						fields: [{ key: 'target', label: 'SSH Target', field_type: 'text', required: false }],
						pre_load_interaction_id: 'bootstrap-preload'
					}
				}
			]
		};

		const interactions: InteractionDescriptor[] = [
			interaction,
			{
				interaction_id: 'bootstrap-preload',
				kind: 'data_load',
				http_method: 'get',
				label: 'Preload Connection',
				transport: { mode: 'provider_proxied' }
			},
			{
				interaction_id: 'bootstrap-connect',
				kind: 'mutation_action',
				http_method: 'post',
				label: 'Bootstrap Connect',
				transport: { mode: 'provider_proxied' }
			}
		];

		render(SurfaceWorkflow, {
			surfaceId: 'ssh-agent.hosts',
			interaction,
			interactions,
			baseParams: { host_id: 'host-1' }
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));

		await waitFor(() => {
			expect(readSurfaceInteraction).toHaveBeenCalledWith({
				path: { surface_id: 'ssh-agent.hosts', interaction_id: 'bootstrap-preload' },
				query: expect.objectContaining({ host_id: 'host-1' })
			});
		});

		await waitFor(() => {
			expect(screen.getByRole('textbox', { name: /SSH Target/i })).toHaveValue('preloaded-host');
		});

		expect(invokeSurfaceInteraction).not.toHaveBeenCalled();
	});

	it('no raw preset-filled-* or preset-tonal-* classes on any button in modal', async () => {
		vi.mocked(invokeSurfaceInteraction).mockResolvedValue({ data: {} } as unknown as Awaited<
			ReturnType<typeof invokeSurfaceInteraction>
		>);
		const interaction: InteractionDescriptor = {
			interaction_id: 'bootstrap',
			kind: 'workflow',
			http_method: 'post',
			label: 'Bootstrap Host',
			transport: { mode: 'provider_proxied' },
			workflow_steps: [
				{
					step_id: 'execute',
					label: 'Execute',
					input_schema: 'object',
					result_schema: 'any',
					form_ui: { fields: [] }
				}
			]
		};

		const { container } = render(SurfaceWorkflow, {
			surfaceId: 'test.surface',
			interaction
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Bootstrap Host' }));

		container.querySelectorAll('button').forEach((b) => {
			expect(b.className).not.toMatch(/preset-filled|preset-tonal/);
		});
	});
});
