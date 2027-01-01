import { useState } from "react";
import { errorMessage } from "@/lib/desktop";
import { Modal } from "./ui/modal";
import { Button, ValidationButton } from "./ui/primitives";

export function Confirmation({
  title, description, label, confirm, close, validateAccount = false, cancelLabel = "Cancel", destructive = false,
}: {
  title: string; description: string; label: string; confirm: () => Promise<void>; close: () => Promise<void> | void;
  validateAccount?: boolean; cancelLabel?: string; destructive?: boolean;
}) {
  const [busy, setBusy] = useState<"confirm" | "cancel" | null>(null);
  const [error, setError] = useState("");
  async function act(action: () => Promise<void> | void, phase: "confirm" | "cancel") {
    if (busy) return;
    setBusy(phase);
    setError("");
    try { await action(); }
    catch (failure) { setError(errorMessage(failure)); }
    finally { setBusy(null); }
  }
  return (
    <Modal title={title} description={description} cancel={() => void act(close, "cancel")} busy={Boolean(busy)}>
      {error && <p className="notice error" role="alert">{error}</p>}
      <div className="actions">
        <Button data-initial-focus disabled={Boolean(busy)} onClick={() => act(close, "cancel")}>{cancelLabel}</Button>
        {validateAccount
          ? <ValidationButton className="primary" label={label} validating={busy === "confirm"} disabled={Boolean(busy)} onClick={() => act(confirm, "confirm")} />
          : <Button className={destructive ? "danger" : "primary"} disabled={Boolean(busy)} onClick={() => act(confirm, "confirm")}>{label}</Button>}
      </div>
    </Modal>
  );
}
