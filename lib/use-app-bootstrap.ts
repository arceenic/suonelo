import { useCallback, useEffect, useRef, type RefObject } from "react";
import { desktop, errorMessage, type DataFolderInfo, type MetadataField } from "./desktop";
import type { Bootstrap } from "./desktop";
import type { Notify } from "@/components/toast";
import type { Section } from "@/components/settings";
import type { AppView, FolderFlow, StateSetter } from "./app-types";
import type { useSettings } from "./use-settings";
import type { useQueue } from "./use-queue";
import type { useAccount } from "./use-account";

type Options = {
  settings: ReturnType<typeof useSettings>; queue: ReturnType<typeof useQueue>; account: ReturnType<typeof useAccount>;
  setDataFolder: StateSetter<DataFolderInfo | null>; setWizardOpen: StateSetter<boolean>; setFolderFlow: StateSetter<FolderFlow>;
  setView: StateSetter<AppView>; setMetadata: StateSetter<MetadataField[]>; setSystemMode: StateSetter<"light" | "dark">;
  setStartupError: StateSetter<string>; toastTimer: RefObject<ReturnType<typeof setTimeout> | undefined>;
  notify: Notify; view: AppView; section: Section;
};

export function useAppBootstrap({ settings, queue, account, setDataFolder, setWizardOpen, setFolderFlow,
  setView, setMetadata, setSystemMode, setStartupError, toastTimer, notify, view, section }: Options) {
  const { initialize, flush } = settings;
  const { acceptQueue, applyBookmarks, subscribeChannels } = queue;
  const { applyBootstrapAccount, listenAccountChanges } = account;
  const defaultHomeApplied = useRef(false);
  const applyBootstrap = useCallback((boot: Bootstrap, systemDark: boolean, isInitial = false) => {
    initialize(boot.settings, systemDark);
    if (boot.settings.theme == null) void flush().catch(() => undefined);
    acceptQueue(boot.queue);
    applyBookmarks(boot.bookmarks);
    setDataFolder(boot.dataFolder);
    const needsWizard = boot.dataFolder.status === "needs_setup";
    const isOffline = boot.dataFolder.status === "offline";
    if (isInitial) {
      if (needsWizard) setWizardOpen(true);
      else if (isOffline) setFolderFlow("offline");
    }
    applyBootstrapAccount(boot.account, !isInitial || needsWizard || isOffline);
    if (!defaultHomeApplied.current && boot.dataFolder.status === "ready") {
      defaultHomeApplied.current = true;
      setView(boot.settings.defaultHome === "explore" ? "Explore" : "Downloads");
    }
  }, [acceptQueue, applyBookmarks, applyBootstrapAccount, flush, initialize]);

  useEffect(() => {
    let active = true;
    let stopChannels: (() => void) | undefined;
    const isActive = () => active;
    const preference = matchMedia("(prefers-color-scheme: dark)");
    const syncSystem = () => setSystemMode(preference.matches ? "dark" : "light");
    syncSystem();
    preference.addEventListener("change", syncSystem);
    const accountListener = listenAccountChanges(isActive);

    void accountListener.ready.then(() => desktop.bootstrap()).then(initial => {
      if (!active) return;
      applyBootstrap(initial, preference.matches, true);
      void desktop.metadataCatalog().then(catalog => {
        if (active) setMetadata(catalog);
      }).catch(error => { if (active) notify(errorMessage(error), "error"); });
      stopChannels = subscribeChannels(isActive, initial.account.epoch);
    }).catch(error => {
      if (active) setStartupError(errorMessage(error));
    });

    return () => {
      active = false;
      accountListener.unlisten();
      preference.removeEventListener("change", syncSystem);
      stopChannels?.();
      clearTimeout(toastTimer.current);
    };
  }, [applyBootstrap, listenAccountChanges, notify, subscribeChannels]);

  useEffect(() => {
    if (view !== "Settings" || section !== "Artwork & Metadata") return;
    let current = true;
    void desktop.metadataCatalog().then(catalog => { if (current) setMetadata(catalog); }).catch(() => undefined);
    return () => { current = false; };
  }, [view, section]);
  return applyBootstrap;
}
