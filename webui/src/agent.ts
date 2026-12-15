import { createAgent, registerTools } from '@ui-sdk/react/agent';
import type { AgentAction } from '@ui-sdk/react/agent';
import { api, errorMessage, getUpdates, visibleUpdates, type Status } from './api';

export type AgentAuditEntry = {
  timestamp: string;
  source: string;
  component: string;
  label?: string;
  key: string;
  value: unknown;
  reason: string;
};

type AgentApproval = {
  action: string;
  ref: string;
  label: string;
  warning: string;
  arguments: string;
  answer: (approved: boolean) => void;
};

type WebMcpStatus = {
  supported: boolean;
  registered: boolean;
  pending: boolean;
};

type RegisteredTool = { name: string; source?: Window };

function readOnlyTool(name: string, description: string, read: (init: RequestInit) => Promise<unknown>) {
  return {
    name, description,
    inputSchema: { type: 'object', properties: {}, additionalProperties: false },
    annotations: { readOnlyHint: true, untrustedContentHint: true },
    async execute(_input: unknown, context?: { signal?: AbortSignal }) {
      try {
        return await read({ signal: context?.signal });
      } catch (cause) {
        return { error: errorMessage(cause) };
      }
    },
  };
}

const readTools = [
  readOnlyTool('braid_status', '读取本机、节点链路和出口节点的实时状态。', init => api<Status>('/api/status', init)),
  readOnlyTool('braid_updates', '读取本机版本、受信任发布公钥与可用加密更新。', async init => {
    const updates = await getUpdates(init);
    return updates && visibleUpdates(updates);
  }),
];

type ModelContext = {
  registerTool?: (tool: ReturnType<typeof readOnlyTool>, options: { signal: AbortSignal }) => Promise<void>;
  getTools?: () => Promise<RegisteredTool[]>;
  addEventListener?: EventTarget['addEventListener'];
  removeEventListener?: EventTarget['removeEventListener'];
};

let auditLog: readonly AgentAuditEntry[] = [];
const auditListeners = new Set<() => void>();
export const getAuditLog = () => auditLog;
export function subscribeAuditLog(listener: () => void) {
  auditListeners.add(listener);
  return () => { auditListeners.delete(listener); };
}

function audit(entry: Omit<AgentAuditEntry, 'timestamp'>) {
  auditLog = [...auditLog.slice(-49), { ...entry, timestamp: new Date().toISOString() }];
  auditListeners.forEach(listener => listener());
}

const approvals: AgentApproval[] = [];
const approvalListeners = new Set<() => void>();
export const getAgentApproval = () => approvals[0] ?? null;
export function subscribeAgentApproval(listener: () => void) {
  approvalListeners.add(listener);
  return () => {
    approvalListeners.delete(listener);
    if (approvalListeners.size === 0) denyPendingApprovals();
  };
}

function denyPendingApprovals() {
  [...approvals].forEach(approval => approval.answer(false));
}

function describeArgument(value: unknown): string {
  if (Array.isArray(value)) return '列表';
  if (value === null) return '空值';
  switch (typeof value) {
    case 'string': return '文本';
    case 'number': return '数字';
    case 'boolean': return '布尔值';
    default: return '结构化数据';
  }
}

export function requestAgentApproval(step: AgentAction, signal: AbortSignal): Promise<boolean> {
  if (!step.confirm || signal.aborted || !approvalListeners.size) return Promise.resolve(false);
  const warning = step.confirm;

  return new Promise(resolve => {
    const abort = () => approval.answer(false);
    const approval: AgentApproval = {
      label: step.label || step.component,
      action: step.action,
      ref: step.ref,
      warning,
      arguments: step.args.length ? `${step.args.map(describeArgument).join('、')}（值已隐藏）` : '无',
      answer(approved) {
        const index = approvals.indexOf(approval);
        if (index < 0) return;
        approvals.splice(index, 1);
        signal.removeEventListener('abort', abort);
        approvalListeners.forEach(listener => listener());
        resolve(approved && !signal.aborted);
      },
    };

    signal.addEventListener('abort', abort, { once: true });
    approvals.push(approval);
    approvalListeners.forEach(listener => listener());
  });
}

// WebMCP checks each step in both the bridge and the registration hook.
const decisions = new WeakMap<AgentAction, boolean | Promise<boolean>>();
function allow(step: AgentAction, { signal }: { signal: AbortSignal }): boolean | Promise<boolean> {
  if (signal.aborted) return false;
  const existing = decisions.get(step);
  if (existing !== undefined) return existing;

  const logDecision = (approved: boolean) => {
    audit({
      source: 'agent',
      component: step.component,
      label: step.label,
      key: step.action,
      value: approved,
      reason: !step.confirm ? '安全操作' : approved ? '已允许' : '已拒绝',
    });
    return approved;
  };
  const decision = step.confirm ? requestAgentApproval(step, signal).then(logDecision) : logDecision(true);
  decisions.set(step, decision);
  return decision;
}

export const agent = createAgent({ allow });
const unsubscribe = agent.subscribe(change => {
  audit({
    source: change.source,
    component: change.component,
    label: change.label,
    key: change.key,
    value: change.value,
    reason: change.reason,
  });
});

const modelContext = typeof document === 'undefined' ? undefined
  : (document as Document & { modelContext?: ModelContext }).modelContext;
const supported = typeof modelContext?.registerTool === 'function';
let webMcpStatus: WebMcpStatus = { supported, registered: false, pending: false };
let disposed = false;
const webMcpListeners = new Set<() => void>();
export const getWebMcpStatus = () => webMcpStatus;
export function subscribeWebMcpStatus(listener: () => void) {
  webMcpListeners.add(listener);
  return () => { webMcpListeners.delete(listener); };
}

function updateWebMcpStatus(registered: boolean, pending = false) {
  if (webMcpStatus.registered === registered && webMcpStatus.pending === pending) return;
  webMcpStatus = { supported, registered, pending };
  webMcpListeners.forEach(listener => listener());
}

let statusRequest = 0;
async function checkTools() {
  const request = ++statusRequest;
  let tools: RegisteredTool[] = [];
  try {
    tools = await modelContext?.getTools?.() ?? [];
  } catch {
    // Some contexts expose discovery without permission to list tools.
  }
  if (disposed || request !== statusRequest) return;
  updateWebMcpStatus([...agent.tools, ...readTools].every(tool => tools.some(
    registered => registered.name === tool.name && (!registered.source || registered.source === window),
  )));
}

let unregister: (() => void) | undefined;
const registration = new AbortController();
try {
  unregister = registerTools(agent, { allow });
  if (modelContext?.registerTool) {
    updateWebMcpStatus(false, true);
    if (modelContext.getTools) modelContext.addEventListener?.('toolchange', checkTools);
    void Promise.all(readTools.map(tool => modelContext.registerTool!(tool, { signal: registration.signal }))).then(() => {
      if (disposed) return;
      if (modelContext.getTools) void checkTools();
      else updateWebMcpStatus(true);
    }).catch(() => { if (!disposed) updateWebMcpStatus(false); });
  }
} catch {
  // A browser can expose WebMCP while disallowing tool registration in this document.
  updateWebMcpStatus(false);
}

const handle = {
  agent, tools: agent.tools, webmcpSupported: supported, getAuditLog,
  get webmcpRegistered() { return webMcpStatus.registered; },
};
declare global {
  interface Window { __braidAgent?: typeof handle }
}
if (typeof window !== 'undefined') window.__braidAgent = handle;

export function disposeAgent() {
  if (disposed) return;
  disposed = true;
  denyPendingApprovals();
  unsubscribe();
  modelContext?.removeEventListener?.('toolchange', checkTools);
  registration.abort();
  unregister?.();
  updateWebMcpStatus(false);
  if (typeof window !== 'undefined' && window.__braidAgent === handle) delete window.__braidAgent;
}

if (import.meta.hot) import.meta.hot.dispose(disposeAgent);
