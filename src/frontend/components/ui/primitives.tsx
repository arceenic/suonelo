import { LoaderCircle } from "lucide-react";
import * as ProgressPrimitive from "@radix-ui/react-progress";
import { useId, type ComponentProps, type ReactNode } from "react";

export function Button({
  className,
  children,
  ...props
}: ComponentProps<"button">) {
  return <button type="button" className={className} {...props}>{children}</button>;
}

export function ValidationButton({ label, validating, className, ...props }: ComponentProps<"button"> & {
  label: string; validating: boolean;
}) {
  return (
    <Button {...props} className={["validation-button", className].filter(Boolean).join(" ")}
      data-label={label} aria-busy={validating} aria-label={validating ? "Validating…" : label}>
      <span>{validating ? <><LoaderCircle className="validation-spinner" aria-hidden />Validating…</> : label}</span>
    </Button>
  );
}

export function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="field">
      {label}
      {children}
    </label>
  );
}

export function SettingSwitch({ name, label, description, checked, disabled, change }: {
  name: string; label: string; description: string; checked: boolean; disabled?: boolean; change: (checked: boolean) => void;
}) {
  const descriptionId = useId();
  return (
    <label className="switch-row" data-disabled={disabled || undefined}>
      <span className="switch-copy">
        <span>{label}</span>
        <small id={descriptionId}>{description}</small>
      </span>
      <span className="switch-control">
        <input type="checkbox" role="switch" data-setting={name} checked={checked} disabled={disabled}
          aria-label={label} aria-describedby={descriptionId} onChange={event => { if (!disabled) change(event.target.checked); }} />
        <span className="switch-track" aria-hidden />
      </span>
    </label>
  );
}

export function Progress({ value, label, active = true, paused }: { value: number | null; label: string; active?: boolean; paused?: boolean }) {
  const percent = value === null ? null : Math.min(100, Math.max(0, value));
  return (
    <ProgressPrimitive.Root value={percent} className="meter" data-active={active} data-paused={paused} aria-label={label}>
      <ProgressPrimitive.Indicator className="progress-fill" style={percent === null ? undefined : { width: `${percent}%` }} />
    </ProgressPrimitive.Root>
  );
}

export function interactiveTarget(target: EventTarget): boolean {
  return target instanceof Element && Boolean(target.closest("button,a,input,textarea,select,label"));
}
