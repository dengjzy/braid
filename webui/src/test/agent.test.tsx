import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Button } from '@ui-sdk/react/button';
import { PasswordInput, PasswordInputControl, PasswordInputToggle } from '@ui-sdk/react/password-input';
import { AgentConfirmation } from '../AgentConfirmation';
import { agent, getAuditLog, requestAgentApproval } from '../agent';

const warning = '将修改本机配置，重启后生效';

function example(save = vi.fn()) {
  render(
    <>
      <div data-agent-secret>
        <PasswordInput>
          <PasswordInputControl aria-label="测试凭据" />
          <PasswordInputToggle aria-label="显示测试凭据" />
        </PasswordInput>
      </div>
      <Button data-agent-confirm={warning} onClick={save}>保存测试配置</Button>
      <AgentConfirmation />
    </>,
  );
  const saveRef = agent.snapshot().find(item => item.label === '保存测试配置');
  expect(saveRef).toMatchObject({ confirm: warning, actions: ['press'] });
  return { save, ref: saveRef!.ref };
}

afterEach(() => {
  expect(document.querySelector('[data-slot="alert-dialog-content"][data-open]')).toBeNull();
});

describe('Agent Bridge', () => {
  it('redacts filled and revealed PasswordInput values in snapshots, action results, and audit entries', async () => {
    example();
    const secret = 'braid-test-credential';
    const input = agent.snapshot().find(item => item.label === '测试凭据');
    expect(input).toMatchObject({ component: 'password-input' });
    const result = await act(() => agent.act({
      steps: [{ ref: input!.ref, action: 'setValue', args: [secret] }],
    }));
    expect(result.ok).toBe(true);
    expect(Object.values(result.values)).toContain('[redacted]');
    expect(JSON.stringify(result)).not.toContain(secret);

    fireEvent.click(screen.getByRole('button', { name: '显示测试凭据' }));
    expect(screen.getByRole('textbox', { name: '测试凭据' })).toHaveValue(secret);
    expect(agent.snapshot()).toContainEqual(expect.objectContaining({ ref: input!.ref, value: '[redacted]' }));
    expect(getAuditLog()).toContainEqual(expect.objectContaining({ label: '测试凭据', key: 'value', value: '[redacted]' }));
    expect(JSON.stringify(getAuditLog())).not.toContain(secret);
  });

  it('waits for approval before pressing a marked control and surfaces refusal', async () => {
    const { save, ref } = example();
    const startSave = () => agent.act({ steps: [{ ref, action: 'press' }] });
    let pending!: ReturnType<typeof startSave>;
    await act(async () => { pending = startSave(); });
    const dialog = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
    expect(dialog).toHaveTextContent(warning);
    expect(dialog).toHaveTextContent(ref);
    expect(dialog).toHaveTextContent('press');
    expect(save).not.toHaveBeenCalled();
    fireEvent.click(within(dialog).getByRole('button', { name: '拒绝' }));
    const refused = await act(() => pending);
    expect(refused).toMatchObject({ ok: false, error: { message: expect.stringContaining(warning) } });
    expect(save).not.toHaveBeenCalled();

    await act(async () => { pending = startSave(); });
    const approval = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
    fireEvent.click(within(approval).getByRole('button', { name: '允许执行' }));
    const approved = await act(() => pending);
    expect(approved.ok).toBe(true);
    expect(save).toHaveBeenCalledTimes(1);
    expect(getAuditLog()).toContainEqual(expect.objectContaining({ key: 'press', reason: '已拒绝' }));
    expect(getAuditLog()).toContainEqual(expect.objectContaining({ key: 'press', reason: '已允许' }));
  });

  it('closes the confirmation and cancels the step when its signal aborts', async () => {
    const { save, ref } = example();
    const controller = new AbortController();
    let pending!: ReturnType<typeof agent.act>;
    await act(async () => {
      pending = agent.act({ steps: [{ ref, action: 'press' }] }, { signal: controller.signal });
    });
    expect(await screen.findByRole('alertdialog', { name: '确认 Agent 操作' })).toBeInTheDocument();
    const cancelled = await act(async () => {
      controller.abort();
      return pending;
    });
    expect(cancelled.ok).toBe(false);
    expect(screen.queryByRole('alertdialog', { name: '确认 Agent 操作' })).not.toBeInTheDocument();
    expect(save).not.toHaveBeenCalled();
  });

  it('summarizes argument types without exposing text and skips cancelled approvals in the queue', async () => {
    example();
    const first = new AbortController();
    const second = new AbortController();
    const third = new AbortController();
    const step = {
      ref: 'c500', component: 'input', label: '设置测试凭据', action: 'setValue',
      args: [{ nested: ['sensitive-value'] }, 'sensitive-text'], confirm: warning,
    };
    let result!: Promise<boolean[]>;
    await act(async () => {
      result = Promise.all([
        requestAgentApproval(step, first.signal),
        requestAgentApproval({ ...step, label: '取消操作' }, second.signal),
        requestAgentApproval({ ...step, label: '下一项操作' }, third.signal),
      ]);
    });
    const dialog = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
    expect(dialog).toHaveTextContent('结构化数据、文本（值已隐藏）');
    expect(dialog).not.toHaveTextContent('sensitive');
    act(() => second.abort());
    fireEvent.click(within(dialog).getByRole('button', { name: '拒绝' }));
    const next = await screen.findByRole('alertdialog', { name: '确认 Agent 操作' });
    expect(next).toHaveTextContent('下一项操作');
    fireEvent.click(within(next).getByRole('button', { name: '允许执行' }));
    expect(await result).toEqual([false, false, true]);
  });
});
