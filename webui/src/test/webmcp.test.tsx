import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { Button } from '@ui-sdk/react/button';

type ModelTool = {
  name: string;
  annotations: Record<string, boolean>;
  execute: (input: object) => unknown;
};

it('registers live status, component updates and the WebMCP controls with their approval gate', async () => {
  const tools = new Map<string, ModelTool>();
  const modelContext = new EventTarget();
  const registerTool = vi.fn(async (tool: ModelTool, { signal }: { signal: AbortSignal }) => {
    tools.set(tool.name, tool);
    signal.addEventListener('abort', () => { tools.delete(tool.name); }, { once: true });
  });
  Object.assign(modelContext, { registerTool, getTools: async () => [...tools.values()] });
  Object.defineProperty(document, 'modelContext', { configurable: true, value: modelContext });
  const { agent, disposeAgent, getWebMcpStatus } = await import('../agent');
  const { AgentConfirmation } = await import('../AgentConfirmation');
  try {
    await waitFor(() => expect(getWebMcpStatus()).toMatchObject({ supported: true, registered: true }));
    expect(window.__braidAgent).toMatchObject({
      agent, tools: agent.tools, webmcpSupported: true, webmcpRegistered: true,
    });
    expect([...tools.keys()].sort()).toEqual(['act', 'braid_status', 'braid_updates', 'query', 'snapshot']);
    expect(registerTool).toHaveBeenCalledTimes(5);
    const status = { node: 'laptop', peers: {}, exit_node: { use_node: 'nas', os_route_active: true } };
    const fetcher = vi.fn().mockResolvedValue(Response.json(status));
    vi.stubGlobal('fetch', fetcher);
    const readStatus = tools.get('braid_status')!;
    expect(readStatus.annotations).toMatchObject({ readOnlyHint: true, untrustedContentHint: true });
    expect(await readStatus.execute({})).toEqual(status);
    expect(fetcher).toHaveBeenCalledWith('/api/status', expect.objectContaining({ cache: 'no-store' }));
    const readUpdates = tools.get('braid_updates')!;
    expect(readUpdates.annotations).toMatchObject({ readOnlyHint: true, untrustedContentHint: true });
    for (const rank of [2, 3]) {
      const updates = {
        embedded:true, staged_releases:[], trusted_signers: ['ed25519:release-key'],
        components: [{ component: 'core', installed: { rank: 1 }, available: { component:"core", rank, is_upgrade: true } }],
      };
      fetcher.mockResolvedValueOnce(Response.json(updates));
      expect(await readUpdates.execute({})).toEqual(updates);
      expect(fetcher).toHaveBeenLastCalledWith('/api/updates', expect.objectContaining({ cache: 'no-store' }));
    }
    const core = { component: 'core', available: null };
    const old = { component: 'vnt', binary: 'braid-vnt', available: { component: 'vnt', is_upgrade: true } };
    fetcher.mockResolvedValueOnce(Response.json({
      embedded: true, components: [core, old], staged_releases: [{ component: 'core' }, old.available],
    }));
    expect(await readUpdates.execute({})).toEqual({
      embedded: true, components: [core], staged_releases: [{ component: 'core' }],
    });
    expect(tools.get('act')!.annotations).toMatchObject({ consequentialHint: true, untrustedContentHint: true });
    expect(tools.get('snapshot')!.annotations).toMatchObject({ readOnlyHint: true, untrustedContentHint: true });
    expect(tools.get('query')!.annotations).toMatchObject({ untrustedContentHint: true });
    expect(tools.get('query')!.annotations.readOnlyHint).not.toBe(true);

    const save = vi.fn();
    const safe = vi.fn();
    render(
      <>
        <Button onClick={safe}>读取操作</Button>
        <Button data-agent-confirm="写入本机配置" onClick={save}>写入操作</Button>
        <AgentConfirmation />
      </>,
    );
    const snapshot = tools.get('snapshot')!;
    const query = tools.get('query')!;
    const perform = tools.get('act')!;
    expect(await snapshot.execute({})).toContainEqual(expect.objectContaining({ label: '写入操作' }));
    expect(await query.execute({ kind: 'button' })).toContainEqual(expect.objectContaining({ label: '读取操作' }));
    await act(async () => { await perform.execute({ steps: [{ ref: '读取操作', action: 'press' }] }); });
    expect(safe).toHaveBeenCalledTimes(1);

    const performWrite = () => perform.execute({ steps: [{ ref: '写入操作', action: 'press' }] });
    let pending: unknown;
    await act(async () => { pending = performWrite(); });
    let confirmation = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
    fireEvent.click(within(confirmation).getByRole('button', { name: '拒绝' }));
    const refused = await act(async () => pending);
    expect(refused).toMatchObject({ ok: false, error: { message: expect.stringContaining('写入本机配置') } });
    expect(save).not.toHaveBeenCalled();

    await act(async () => { pending = performWrite(); });
    confirmation = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
    fireEvent.click(within(confirmation).getByRole('button', { name: '允许执行' }));
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    expect(await pending).toMatchObject({ ok: true });
  } finally {
    disposeAgent();
    Reflect.deleteProperty(document, 'modelContext');
  }
  expect(tools.size).toBe(0);
  expect(window.__braidAgent).toBeUndefined();
});
