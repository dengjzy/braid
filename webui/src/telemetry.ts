import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage, getMembership, getUpdates, historyKey, post, samePeerSession, visibleUpdates } from './api';
import type { Component, Config, ExitNodeEdit, ExitNodeStatus, Histories, Membership, Status, UpdatesStatus } from './api';

export const POLL_INTERVAL = 1_500;
const SAMPLE_LIMIT = 60;

function nextHistory(previous: Telemetry, status: Status): Histories {
  const next: Histories = {};
  for (const [peer, { links }] of Object.entries(status.peers)) {
    const retain = samePeerSession(previous.status, status, peer) && !previous.statusError;
    for (const link of links) {
      const key = historyKey(peer, link.id);
      const value = link.rtt_ms;
      const rtt = link.state === 'up' && typeof value === 'number' && Number.isFinite(value) ? value : null;
      next[key] = retain ? [...(previous.histories[key] ?? []).slice(-(SAMPLE_LIMIT - 1)), rtt] : [rtt];
    }
  }
  return next;
}

interface Telemetry {
  status: Status | null;
  components: Component[];
  histories: Histories;
  sampledAt: number | null;
  statusError: string | null;
  componentError: string | null;
}

export function useTelemetry() {
  const [live, setLive] = useState<Telemetry>({
    status: null, components: [], histories: {}, sampledAt: null, statusError: null, componentError: null,
  });
  const [config, setConfig] = useState<Config | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const configRequest = useRef<AbortController | null>(null);
  const [updates, setUpdates] = useState<UpdatesStatus | null>();
  const [updatesError, setUpdatesError] = useState<string | null>(null);
  const updatesRequest = useRef<AbortController | null>(null);
  const [membership, setMembership] = useState<Membership | null>();
  const [membershipError, setMembershipError] = useState<string | null>(null);
  const membershipRequest = useRef<AbortController | null>(null);
  const exitRequest = useRef<AbortController | null>(null);
  const lastExitEdit = useRef<ExitNodeStatus | null>(null);
  const [exitNodeBusy, setExitNodeBusy] = useState(false);

  const refreshConfig = useCallback(async () => {
    configRequest.current?.abort();
    const request = new AbortController();
    configRequest.current = request;
    try {
      const next = await api<Config>('/api/config', { signal: request.signal });
      if (!request.signal.aborted) {
        setConfig(next);
        setConfigError(null);
      }
    } catch (error) {
      if (!request.signal.aborted) setConfigError(errorMessage(error));
    } finally {
      if (configRequest.current === request) configRequest.current = null;
    }
  }, []);

  const refreshUpdates = useCallback(async () => {
    updatesRequest.current?.abort();
    const request = new AbortController();
    updatesRequest.current = request;
    try {
      const next = await getUpdates({ signal: request.signal });
      if (!request.signal.aborted) {
        setUpdates(next);
        setUpdatesError(null);
      }
    } catch (error) {
      if (!request.signal.aborted) setUpdatesError(errorMessage(error));
    } finally {
      if (updatesRequest.current === request) updatesRequest.current = null;
    }
  }, []);

  const onUpdatesChange = useCallback((next: UpdatesStatus) => {
    // An older poll must never replace the state returned by a live edit or scan.
    updatesRequest.current?.abort();
    updatesRequest.current = null;
    setUpdates(next);
    setUpdatesError(null);
  }, []);

  const refreshMembership = useCallback(async () => {
    membershipRequest.current?.abort();
    const request = new AbortController();
    membershipRequest.current = request;
    try {
      const next = await getMembership({ signal: request.signal });
      if (!request.signal.aborted) {
        setMembership(next);
        setMembershipError(null);
      }
    } catch (error) {
      if (!request.signal.aborted) setMembershipError(errorMessage(error));
    } finally {
      if (membershipRequest.current === request) membershipRequest.current = null;
    }
  }, []);

  const onMembershipChange = useCallback((next: Membership) => {
    membershipRequest.current?.abort();
    membershipRequest.current = null;
    setMembership(next);
    setMembershipError(null);
  }, []);

  const refresh = useCallback(async () => {
    await Promise.all([refreshConfig(), refreshUpdates(), refreshMembership()]);
  }, [refreshConfig, refreshUpdates, refreshMembership]);

  const editExitNode = useCallback(async (edit: ExitNodeEdit) => {
    if (exitRequest.current) throw new Error('正在更新出口节点');
    const request = new AbortController();
    exitRequest.current = request;
    setExitNodeBusy(true);
    try {
      const { exit_node } = await post<{ exit_node: ExitNodeStatus }>('/api/exit-node', edit, { signal: request.signal });
      if (request.signal.aborted) return;
      lastExitEdit.current = exit_node;
      setLive(previous => previous.status
        ? { ...previous, status: { ...previous.status, exit_node } }
        : previous);
      setConfig(previous => previous && { ...previous, exit_node });
      await refresh();
    } finally {
      if (exitRequest.current === request) {
        exitRequest.current = null;
        setExitNodeBusy(false);
      }
    }
  }, [refresh]);

  useEffect(() => {
    const request = new AbortController();
    const { signal } = request;
    let statusPending = false;
    let componentsPending = false;

    function poll() {
      if (!statusPending) {
        statusPending = true;
        const exitBeforePoll = lastExitEdit.current;
        const timeout = new AbortController();
        const deadline = window.setTimeout(() => timeout.abort(), 4 * POLL_INTERVAL);
        const cancel = () => timeout.abort();
        signal.addEventListener('abort', cancel, { once: true });
        void api<Status>('/api/status', { signal: timeout.signal }).then((status) => {
          if (signal.aborted || timeout.signal.aborted) return;
          // A poll started before a live edit can finish after its POST.
          const edited = lastExitEdit.current;
          if (edited && edited !== exitBeforePoll) status = { ...status, exit_node: edited };
          const sampledAt = Date.now();
          setLive((previous) => ({
            ...previous, status, sampledAt, statusError: null, histories: nextHistory(previous, status),
          }));
        }).catch((error: unknown) => {
          if (!signal.aborted) setLive((previous) => ({ ...previous, statusError: timeout.signal.aborted ? '本机响应超时' : errorMessage(error) }));
        }).finally(() => {
          window.clearTimeout(deadline);
          signal.removeEventListener('abort', cancel);
          statusPending = false;
        });
      }
      if (!componentsPending) {
        componentsPending = true;
        void api<Component[]>('/api/components', { signal }).then((components) => {
          if (!signal.aborted) setLive((previous) => ({ ...previous, components, componentError: null }));
        }).catch((error: unknown) => {
          if (!signal.aborted) setLive((previous) => ({ ...previous, componentError: errorMessage(error) }));
        }).finally(() => { componentsPending = false; });
      }
      if (!configRequest.current) void refreshConfig();
      if (!updatesRequest.current) void refreshUpdates();
      if (!membershipRequest.current) void refreshMembership();
    }

    poll();
    const interval = window.setInterval(poll, POLL_INTERVAL);
    return () => {
      window.clearInterval(interval);
      request.abort();
      configRequest.current?.abort();
      configRequest.current = null;
      updatesRequest.current?.abort();
      updatesRequest.current = null;
      membershipRequest.current?.abort();
      membershipRequest.current = null;
      exitRequest.current?.abort();
      exitRequest.current = null;
    };
  }, [refreshConfig, refreshUpdates, refreshMembership]);

  // Apply the same filter to polls, scans and edits before counting upgrades
  // or mounting controls (including controls on inactive tabs).
  const offers = updates && visibleUpdates(updates);
  return {
    ...live, config, configError, updates: offers, updatesError, onUpdatesChange,
    membership, membershipError, onMembershipChange, refresh, editExitNode, exitNodeBusy,
  };
}
