import { useRef, useState } from 'react';
import type { FormEvent, ReactNode } from 'react';
import { Button } from '@ui-sdk/react/button';
import { Field, FieldDescription, FieldError, FieldLabel } from '@ui-sdk/react/field';
import { Input } from '@ui-sdk/react/input';
import {
  NumberInput, NumberInputControl, NumberInputDecrement, NumberInputGroup, NumberInputIncrement,
} from '@ui-sdk/react/number-input';
import { Switch, SwitchThumb } from '@ui-sdk/react/switch';
import { Textarea } from '@ui-sdk/react/textarea';
import type { Toaster } from '@ui-sdk/react/toast';
import { copyText, errorMessage } from './api';

export type SettingsServices = {
  refresh: () => Promise<void>;
  toaster: Toaster<ReactNode>;
};

export const technicalInput = { autoCorrect: 'off', autoCapitalize: 'none', spellCheck: false } as const;

export function useDraft<T extends object>(source: T) {
  const [edits, setEdits] = useState<Partial<T>>({});
  const value = { ...source, ...edits };
  const set = <K extends keyof T,>(key: K, next: T[K]) => {
    setEdits((current) => ({ ...current, [key]: next }));
  };
  return { value, set, reset: () => setEdits({}) };
}

export function useSave(toaster: SettingsServices['toaster']) {
  const lock = useRef(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  async function run(action: () => Promise<void>, redact?: string) {
    if (lock.current) return;
    lock.current = true;
    setPending(true);
    setError('');
    try {
      await action();
    } catch (cause) {
      const message = errorMessage(cause);
      const safe = redact ? message.replaceAll(redact, '[redacted]') : message;
      setError(safe);
      toaster.error('保存失败', { description: safe });
    } finally {
      lock.current = false;
      setPending(false);
    }
  }
  return { run, pending, error, clearError: () => setError('') };
}

export async function copySetting(value: string, label: string, toaster: SettingsServices['toaster']) {
  try {
    await copyText(value);
    toaster.success(`${label}已复制`);
    return true;
  } catch (cause) {
    toaster.error('复制失败', { description: errorMessage(cause) });
    return false;
  }
}

export function FormError({ children }: { children: ReactNode }) {
  return children ? <p className="settings-error" role="alert">{children}</p> : null;
}

export function FormActions({ label, confirm, pending, error, children }: {
  label: string;
  confirm: string;
  pending: boolean;
  error?: string;
  children?: ReactNode;
}) {
  return (
    <div className="settings-form-actions">
      <FormError>{error}</FormError>
      <div className="actions">
        <Button
          type="submit"
          className="primary"
          aria-label={label}
          data-agent-confirm={confirm}
          disabled={pending}
          focusableWhenDisabled
          aria-busy={pending}
        >
          {pending ? '正在保存…' : label}
        </Button>
        {children}
      </div>
    </div>
  );
}

export function submit(event: FormEvent, action: () => void) {
  event.preventDefault();
  action();
}

type TextFieldProps = {
  label: string;
  name?: string;
  value: string;
  onChange: (value: string) => void;
  onBlur?: () => void;
  error?: string;
  description?: string;
  placeholder?: string;
  multiline?: boolean;
  required?: boolean;
  disabled?: boolean;
};

export function TextField({ label, name, value, onChange, onBlur, error, description, placeholder, multiline, required, disabled }: TextFieldProps) {
  const Control = multiline ? Textarea : Input;
  return (
    <Field name={name} invalid={Boolean(error)} disabled={disabled}>
      <FieldLabel>{label}</FieldLabel>
      <Control
        {...technicalInput}
        aria-label={label}
        className="mono"
        value={value}
        onValueChange={onChange}
        onBlur={onBlur}
        placeholder={placeholder}
        required={required}
        disabled={disabled}
      />
      {description && <FieldDescription>{description}</FieldDescription>}
      {error && <FieldError match>{error}</FieldError>}
    </Field>
  );
}

export function NumericField({ label, name, value, onChange, onBlur, error, description, min, max, step }: {
  label: string;
  name: string;
  value: number | null;
  onChange: (value: number | null) => void;
  onBlur?: () => void;
  error?: string;
  description?: string;
  min?: number;
  max?: number;
  step?: number;
}) {
  return (
    <Field name={name} invalid={Boolean(error)}>
      <FieldLabel>{label}</FieldLabel>
      <NumberInput value={value} onValueChange={onChange} min={min} max={max} step={step} format={{ useGrouping: false }} required>
        <NumberInputGroup>
          <NumberInputDecrement aria-label={`降低 ${label}`} />
          <NumberInputControl className="mono" aria-label={label} onBlur={onBlur} />
          <NumberInputIncrement aria-label={`提高 ${label}`} />
        </NumberInputGroup>
      </NumberInput>
      {description && <FieldDescription>{description}</FieldDescription>}
      {error && <FieldError match>{error}</FieldError>}
    </Field>
  );
}

export function ToggleField({ label, name, checked, onChange, description, disabled, confirm }: {
  label: string; name: string; checked: boolean; onChange: (checked: boolean) => void;
  description?: string; disabled?: boolean; confirm?: string;
}) {
  return (
    <Field name={name} className="settings-toggle" disabled={disabled}>
      <div>
        <FieldLabel>{label}</FieldLabel>
        {description && <FieldDescription>{description}</FieldDescription>}
      </div>
      <Switch aria-label={label} checked={checked} onCheckedChange={onChange} data-agent-confirm={confirm}><SwitchThumb /></Switch>
    </Field>
  );
}

export function ipv4(value: string) {
  const octets = value.split('.');
  if (octets.length !== 4 || !octets.every((octet) => /^(0|[1-9][0-9]{0,2})$/.test(octet) && Number(octet) <= 255)) {
    return null;
  }
  return octets.reduce((address, octet) => address * 256 + Number(octet), 0);
}

export function cidrRange(value: string) {
  const [address, prefix, ...extra] = value.split('/');
  const ip = ipv4(address);
  if (ip === null || !/^(0|[1-9]|[12][0-9]|3[0-2])$/.test(prefix ?? '') || extra.length) return null;
  const span = 2 ** (32 - Number(prefix));
  const start = Math.floor(ip / span) * span;
  return { start, end: start + span };
}

export function stringList(value: string) {
  return value.trim().split(/[\s,]+/).filter(Boolean);
}
