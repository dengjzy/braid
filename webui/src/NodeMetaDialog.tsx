import { useState, type ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import { Dialog, DialogBackdrop, DialogClose, DialogContent, DialogDescription, DialogTitle } from '@ui-sdk/react/dialog';
import { Field, FieldDescription, FieldError, FieldLabel } from '@ui-sdk/react/field';
import { Input } from '@ui-sdk/react/input';
import type { Toaster } from '@ui-sdk/react/toast';
import { errorMessage, put, type NodeMetaResponse } from './api';

const PRESET_TAGS = ['主力', '工作', '家用', 'NAS', '服务器', '出差'];
const MAX_TAGS = 12;

export function NodeMetaDialog({
  target,
  onClose,
  refresh,
  toaster,
}: {
  target: { name: string; isSelf: boolean; note: string; tags: string[] } | null;
  onClose: () => void;
  refresh: () => Promise<void>;
  toaster: Toaster<ReactNode>;
}) {
  if (!target) return null;
  return (
    <NodeMetaDialogInner
      key={`${target.name}:${target.note}:${target.tags.join(',')}`}
      target={target}
      onClose={onClose}
      refresh={refresh}
      toaster={toaster}
    />
  );
}

function NodeMetaDialogInner({
  target,
  onClose,
  refresh,
  toaster,
}: {
  target: { name: string; isSelf: boolean; note: string; tags: string[] };
  onClose: () => void;
  refresh: () => Promise<void>;
  toaster: Toaster<ReactNode>;
}) {
  const [note, setNote] = useState(target.note);
  const [tags, setTags] = useState<string[]>(target.tags);
  const [tagInput, setTagInput] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');

  function addTag(raw: string) {
    const clean = raw.trim().replace(/^#+/, '').trim();
    if (!clean) return;
    if (clean.length > 24) {
      setError('单个标签最多 24 个字符。');
      return;
    }
    if (tags.includes(clean)) {
      setTagInput('');
      return;
    }
    if (tags.length >= MAX_TAGS) {
      setError(`每个节点最多添加 ${MAX_TAGS} 个标签。`);
      return;
    }
    setError('');
    setTags((prev) => [...prev, clean]);
    setTagInput('');
  }

  function removeTag(tag: string) {
    setTags((prev) => prev.filter((item) => item !== tag));
  }

  async function save() {
    if (pending) return;
    const nextTags = [...tags];
    const pendingTag = tagInput.trim().replace(/^#+/, '').trim();
    if (pendingTag && !nextTags.includes(pendingTag)) {
      if (pendingTag.length > 24) {
        setError('单个标签最多 24 个字符。');
        return;
      }
      if (nextTags.length >= MAX_TAGS) {
        setError(`每个节点最多添加 ${MAX_TAGS} 个标签。`);
        return;
      }
      nextTags.push(pendingTag);
    }
    if (note.trim().length > 120) {
      setError('备注最多 120 个字符。');
      return;
    }
    setPending(true);
    setError('');
    try {
      const { synced } = await put<NodeMetaResponse>(`/api/nodes/${encodeURIComponent(target.name)}/meta`, {
        note: note.trim() || null,
        tags: nextTags,
      });
      await refresh();
      toaster.success(`已保存 ${target.name} 的备注与标签`, {
        description: `本机配置已生效，备注同步${synced ? '已开启' : '未开启'}。`,
      });
      onClose();
    } catch (cause) {
      const msg = errorMessage(cause);
      setError(msg);
      toaster.error('保存失败', { description: msg });
    } finally {
      setPending(false);
    }
  }

  return (
    <Dialog open dismissible={!pending} onOpenChange={(open, details) => {
      if (!open && pending) details.cancel();
      else if (!open) onClose();
    }}>
      <DialogBackdrop />
      <DialogContent className="settings-dialog meta-dialog">
        <div className="meta-dialog-head">
          <div>
            <DialogTitle className="mono">{target.name}{target.isSelf ? '（本机）' : ''} · 备注与标签</DialogTitle>
            <DialogDescription>保存到 braid.yaml 后立即生效。开启备注同步时会向其他在线节点发送这些信息。</DialogDescription>
          </div>
          <DialogClose aria-label="关闭备注与标签窗口">关闭</DialogClose>
        </div>

        <form className="meta-form" onSubmit={(e) => { e.preventDefault(); void save(); }}>
          <Field name="note" invalid={Boolean(error)}>
            <FieldLabel>备注（位置 / 机型 / 用途）</FieldLabel>
            <Input
              aria-label="节点备注"
              value={note}
              onValueChange={(v) => { setNote(v); setError(''); }}
              placeholder="例如：客厅 Ubuntu 小主机 · Docker"
              disabled={pending}
            />
            <FieldDescription>显示在拓扑卡片和节点列表上，一眼分辨机器。</FieldDescription>
          </Field>

          <Field name="tags">
            <FieldLabel>标签</FieldLabel>
            <div className="meta-tag-list">
              {tags.length > 0 ? tags.map((tag) => (
                <span key={tag} className="meta-tag-chip mono">
                  #{tag}
                  <button
                    type="button"
                    aria-label={`移除标签 ${tag}`}
                    disabled={pending}
                    onClick={() => removeTag(tag)}
                  >
                    ×
                  </button>
                </span>
              )) : <span className="muted meta-tag-empty">暂无标签，输入或点下方推荐添加</span>}
            </div>
            <div className="meta-tag-input-row">
              <Input
                aria-label="添加新标签"
                value={tagInput}
                onValueChange={(v) => { setTagInput(v); setError(''); }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    addTag(tagInput);
                  }
                }}
                placeholder="输入标签按回车添加…"
                disabled={pending}
              />
              <Button type="button" disabled={pending || !tagInput.trim()} onClick={() => addTag(tagInput)}>
                添加
              </Button>
            </div>
            <div className="meta-preset-row">
              {PRESET_TAGS.filter((t) => !tags.includes(t)).map((preset) => (
                <button
                  key={preset}
                  type="button"
                  className="meta-preset-chip mono"
                  disabled={pending}
                  onClick={() => addTag(preset)}
                >
                  + {preset}
                </button>
              ))}
            </div>
            {error && <FieldError match>{error}</FieldError>}
          </Field>

          <div className="dialog-actions">
            <Button type="button" data-variant="ghost" disabled={pending} onClick={onClose}>取消</Button>
            <Button
              type="submit"
              className="primary"
              aria-label={`保存 ${target.name} 备注与标签`}
              data-agent-confirm={`更新节点 ${target.name} 的备注与标签，开启备注同步时会向其他在线节点发送这些信息`}
              disabled={pending}
              aria-busy={pending}
            >
              {pending ? '正在保存…' : '保存'}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
