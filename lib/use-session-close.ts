import { useCallback, useEffect, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import { desktop, errorMessage } from "./desktop";
import { preloadStage } from "./preload-diagnostic";
import type { Notify } from "@/components/toast";
import type { Prompt } from "./use-account";
import type { StateSetter } from "./app-types";

export function useSessionClose(flush: () => Promise<void>, notify: Notify, setPrompt: StateSetter<Prompt | null>) {
  const closeBusy = useRef(false);
  const requestClose = useCallback(async () => {
    if (closeBusy.current) return;
    closeBusy.current = true;
    try {
      await flush();
      const decision = await desktop.requestClose();
      if (decision.requiresConfirmation) {
        const active = decision.activeJobs;
        const queued = decision.queuedJobs;
        const title = active > 0
          ? `Exit while ${active} ${active === 1 ? "download is" : "downloads are"} active?`
          : queued > 0
            ? `Exit with ${queued} queued ${queued === 1 ? "download" : "downloads"} remaining?`
            : "Exit with unfinished downloads?";
        const description = `${active && queued ? `${queued} more ${queued === 1 ? "download is" : "downloads are"} waiting. ` : ""}Closing stops active downloads and clears the queue. Completed files stay on your computer.`;
        setPrompt(previous => ({
          kind: "confirm",
          title,
          description,
          label: "Stop & Exit",
          cancelLabel: "Keep downloading",
          destructive: true,
          action: async () => { await flush(); await desktop.shutdownSession(); },
          restore: previous?.kind === "confirm" && previous.label === "Stop & Exit" ? previous.restore : previous,
        }));
      } else {
        await desktop.shutdownSession();
      }
    } catch (error) {
      notify(errorMessage(error), "error");
    } finally {
      closeBusy.current = false;
    }
  }, [flush, notify]);

  useEffect(() => {
    const registration = listen("close-requested", () => void requestClose());
    void registration.then(() => preloadStage("close")).catch(() => undefined);
    return () => { void registration.then(unlisten => unlisten()).catch(() => undefined); };
  }, [requestClose]);
  return requestClose;
}
