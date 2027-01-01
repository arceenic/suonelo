import { open } from "@tauri-apps/plugin-dialog";
import { FolderOpen } from "lucide-react";
import { useState } from "react";
import { desktop, errorMessage, type Bootstrap, type DataFolderInfo } from "@/lib/desktop";
import { Modal } from "./ui/modal";
import { MovingChoices } from "./ui/moving-choices";
import { Button, Field } from "./ui/primitives";

interface FolderChoice {
  mode: "appdata" | "custom";
  customPath?: string;
}

const REMOTE_PATH_PATTERN = /^\/(Volumes|mnt|media|net)\//i;

function isRemotePath(value: string): boolean {
  const trimmed = value.trim();
  return trimmed.startsWith("\\\\") || trimmed.startsWith("//") || REMOTE_PATH_PATTERN.test(trimmed);
}

export function useFolderChoice(initial?: Pick<DataFolderInfo, "mode" | "path"> | null) {
  const [mode, setMode] = useState<"appdata" | "custom">(initial?.mode === "custom" ? "custom" : "appdata");
  const [path, setPath] = useState(initial?.mode === "custom" ? initial.path : "");
  const [error, setError] = useState("");

  function commit(): FolderChoice | undefined {
    if (mode === "custom" && !path.trim()) {
      setError("Choose a folder or enter its path to continue.");
      return;
    }
    setError("");
    return { mode, customPath: mode === "custom" ? path.trim() : undefined };
  }

  return {
    mode, path, error, setError, commit,
    setMode: (next: "appdata" | "custom") => { setMode(next); setError(""); },
    setPath: (next: string) => { setPath(next); setError(""); },
  };
}

export function FolderFields({
  mode, path, error, setMode, setPath, setError, disabled = false,
}: ReturnType<typeof useFolderChoice> & { disabled?: boolean }) {
  async function browse() {
    if (disabled) return;
    try {
      const selected = await open({ directory: true, multiple: false, defaultPath: path.trim() || undefined });
      if (typeof selected === "string") setPath(selected);
    } catch (failure) {
      setError(errorMessage(failure));
    }
  }

  return (
    <>
      <MovingChoices className="mode-picker download-mode preview-folder-modes" value={mode} role="group" aria-label="Data folder location">
        <Button data-choice="appdata" aria-pressed={mode === "appdata"} disabled={disabled} onClick={() => setMode("appdata")}>
          AppData · This computer
        </Button>
        <Button data-choice="custom" aria-pressed={mode === "custom"} disabled={disabled} onClick={() => setMode("custom")}>
          Remote or custom folder
        </Button>
      </MovingChoices>
      <div className="data-folder-body">
        {mode === "appdata" ? (
          <p className="dim">Recommended. Use the standard folder on this computer.</p>
        ) : (
          <>
            <Field label="Folder path">
              <input value={path} disabled={disabled} placeholder="Choose or enter a folder"
                onChange={event => setPath(event.target.value)} />
            </Field>
            <Button className="with-icon" disabled={disabled} onClick={() => void browse()}>
              <FolderOpen className="icon" aria-hidden /> Choose folder…
            </Button>
            {isRemotePath(path) && <p className="notice">Keep your shared drive connected while suonelo is open.</p>}
            {error && <p className="notice error" role="alert">{error}</p>}
          </>
        )}
        <p>Sign-in details stay on this computer. Downloaded music stays in your music folder.</p>
      </div>
    </>
  );
}

export function DataFolderDialog({ flow, folder, save, close }: {
  flow: "offline" | "move" | "blocked";
  folder: DataFolderInfo;
  save: (bootstrap: Bootstrap) => void;
  close: () => void;
}) {
  const [choose, setChoose] = useState(flow !== "offline");
  const [retried, setRetried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [ipcError, setIpcError] = useState("");
  const selection = useFolderChoice(flow === "move" ? folder : undefined);

  async function applySelection(choice: FolderChoice) {
    if (busy) return;
    setBusy(true);
    setIpcError("");
    try {
      const boot = flow === "move"
        ? await desktop.relocateDataFolder(choice.mode, choice.customPath)
        : await desktop.selectInitialDataFolder(choice.mode, choice.customPath);
      save(boot);
    } catch (failure) {
      setIpcError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  async function retryOffline() {
    if (busy) return;
    setBusy(true);
    setIpcError("");
    try {
      save(await desktop.retryDataFolder());
    } catch (failure) {
      setRetried(true);
      setIpcError(errorMessage(failure));
    } finally {
      setBusy(false);
    }
  }

  if (flow === "blocked") {
    return (
      <Modal title="Wait for your downloads to finish"
        description="You can move the data folder after the active downloads finish." cancel={close}>
        <div className="actions"><Button data-initial-focus onClick={close}>Back to Settings</Button></div>
      </Modal>
    );
  }

  if (!choose) {
    return (
      <Modal title="Data folder unavailable"
        description={retried ? "The shared drive still can’t be reached. Reconnect it and try again." : "Reconnect your shared drive to open your saved settings and bookmarks."}
        cancel={close} busy={busy}>
        <p>{folder.path}</p>
        <p>Using AppData opens a local profile. Your existing data stays on the shared drive.</p>
        {ipcError && <p className="notice error" role="alert">{ipcError}</p>}
        <div className="actions">
          <Button disabled={busy} onClick={() => void applySelection({ mode: "appdata" })}>Use AppData</Button>
          <Button disabled={busy} onClick={() => { setIpcError(""); setChoose(true); }}>Choose folder…</Button>
          <Button data-initial-focus className="primary" disabled={busy} onClick={() => void retryOffline()}>
            {busy ? "Retrying…" : "Retry"}
          </Button>
        </div>
      </Modal>
    );
  }

  return (
    <Modal className="setup-frame data-folder-dialog"
      title={flow === "move" ? "Change your data folder" : "Choose where suonelo stores its data"}
      description="Your data folder holds settings, bookmarks, and recent searches."
      cancel={flow === "offline" ? () => { if (!busy) setChoose(false); } : close} busy={busy}>
      <FolderFields {...selection} disabled={busy} />
      {ipcError && <p className="notice error" role="alert">{ipcError}</p>}
      <div className="actions">
        <Button disabled={busy} onClick={() => { setIpcError(""); if (flow === "offline") setChoose(false); else close(); }}>
          Cancel
        </Button>
        <Button className="primary" disabled={busy} onClick={() => {
          const selected = selection.commit();
          if (selected) void applySelection(selected);
        }}>
          {busy ? "Saving…" : flow === "move" ? "Move data" : "Use this folder"}
        </Button>
      </div>
    </Modal>
  );
}
