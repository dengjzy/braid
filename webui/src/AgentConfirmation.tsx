import { useSyncExternalStore } from 'react';
import {
  AlertDialog, AlertDialogBackdrop, AlertDialogClose, AlertDialogContent,
  AlertDialogDescription, AlertDialogTitle,
} from '@ui-sdk/react/alert-dialog';
import { getAgentApproval, subscribeAgentApproval } from './agent';

export function AgentConfirmation() {
  const approval = useSyncExternalStore(subscribeAgentApproval, getAgentApproval);
  return (
    <AlertDialog
      open={approval !== null}
      onOpenChange={(open, details) => {
        if (!open) approval?.answer(details.returnValue === 'confirm');
      }}
    >
      <AlertDialogBackdrop />
      <AlertDialogContent className="agent-confirm-dialog" data-agent-hidden>
        <AlertDialogTitle>确认 Agent 操作</AlertDialogTitle>
        <AlertDialogDescription>{approval?.warning}</AlertDialogDescription>
        {approval && (
          <dl className="kv-list">
            <dt>目标</dt><dd>{approval.label} <code>{approval.ref}</code></dd>
            <dt>操作</dt><dd><code>{approval.action}</code></dd>
            <dt>参数</dt><dd>{approval.arguments}</dd>
          </dl>
        )}
        <div className="dialog-actions">
          <AlertDialogClose>拒绝</AlertDialogClose>
          <AlertDialogClose value="confirm" data-variant="solid">允许执行</AlertDialogClose>
        </div>
      </AlertDialogContent>
    </AlertDialog>
  );
}
