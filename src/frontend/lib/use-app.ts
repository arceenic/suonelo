import { useCallback, useRef, useState } from "react";
import { desktop, type DataFolderInfo, type DebugLogStatusDto, type MetadataField } from "./desktop";
import type { Filter } from "@/components/library";
import type { LyricsModalTarget } from "@/components/lyrics-modal";
import type { Section } from "@/components/settings";
import type { ToastMessage, ToastType } from "@/components/toast";
import type { AppView } from "./app-types";
import { useAccount, type Prompt } from "./use-account";
import { useAudioPlayer } from "./use-audio-player";
import { useQueue } from "./use-queue";
import { useSettings } from "./use-settings";
import { useAppBootstrap } from "./use-app-bootstrap";
import { useSessionClose } from "./use-session-close";
import { useAppNavigation } from "./use-app-navigation";
import { useAppActions } from "./use-app-actions";

export function useApp() {
  const [view, setView] = useState<AppView>("Downloads");
  const [filter, setFilter] = useState<Filter>("Show all");
  const [section, setSection] = useState<Section>("General");
  const [pauseBusy, setPauseBusy] = useState(false);
  const [metadata, setMetadata] = useState<MetadataField[]>([]);
  const [dataFolder, setDataFolder] = useState<DataFolderInfo | null>(null);
  const [folderFlow, setFolderFlow] = useState<"offline" | "move" | "blocked" | null>(null);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [lyricsTarget, setLyricsTarget] = useState<LyricsModalTarget | null>(null);
  const [debugExportOpen, setDebugExportOpen] = useState(false);
  const [debugLogStatus, setDebugLogStatus] = useState<DebugLogStatusDto | null>(null);
  const [systemMode, setSystemMode] = useState<"light" | "dark">("light");
  const [prompt, setPrompt] = useState<Prompt | null>(null);
  const [searchOpen, setSearchOpen] = useState(false);
  const [deciding, setDeciding] = useState<string[]>([]);
  const [toast, setToast] = useState<ToastMessage | null>(null);
  const [startupError, setStartupError] = useState("");

  const appRoot = useRef<HTMLDivElement>(null);
  const mainRef = useRef<HTMLElement>(null);
  const searchLauncher = useRef<HTMLButtonElement>(null);
  const addLinkLauncher = useRef<HTMLButtonElement>(null);
  const toastTimer = useRef<ReturnType<typeof setTimeout>>(undefined);

  const notify = useCallback((message: string, type: ToastType = "info") => {
    clearTimeout(toastTimer.current);
    setToast({ message, type });
    toastTimer.current = setTimeout(() => setToast(null), type === "error" ? 8000 : 4200);
  }, []);

  const dismiss = useCallback(() => setPrompt(null), []);
  const refreshDebugLogStatus = useCallback(() => {
    void desktop.debugLogStatus().then(setDebugLogStatus).catch(() => undefined);
  }, []);
  const accountSettings = useCallback(() => {
    setSection("Account");
    setView("Settings");
  }, []);

  const settingsApi = useSettings(notify);
  const { settings, theme: effectiveTheme, flush, reset, saveStatus } = settingsApi;
  const queueApi = useQueue(notify);
  const { queue, acceptQueue, clearExpanded } = queueApi;
  const player = useAudioPlayer(notify);

  const handleAccountSwitch = useCallback(() => {
    clearExpanded();
    setDeciding([]);
    setFilter("Show all");
  }, [clearExpanded]);

  const folderBlocked = wizardOpen || Boolean(folderFlow)
    || dataFolder?.status === "needs_setup" || dataFolder?.status === "offline";

  const accountApi = useAccount({
    notify,
    setPrompt,
    dismiss,
    onAccountSwitch: handleAccountSwitch,
    openAccountSettings: accountSettings,
    suppressSetup: folderBlocked,
  });
  const { account, validation, cancelValidation } = accountApi;
  const applyBootstrap = useAppBootstrap({ settings: settingsApi, queue: queueApi, account: accountApi,
    setDataFolder, setWizardOpen, setFolderFlow, setView, setMetadata, setSystemMode, setStartupError,
    toastTimer, notify, view, section });
  const requestClose = useSessionClose(flush, notify, setPrompt);
  const plan = queue.confirmations.find(item => !deciding.includes(`${item.id}:${item.planRevision}`));
  const exitConfirmation = prompt?.kind === "confirm" && prompt.label === "Stop & Exit";
  const modalOpen = Boolean(prompt || plan || searchOpen || wizardOpen || folderFlow || lyricsTarget || debugExportOpen);
  const hasSettings = settings != null;
  useAppNavigation({ hasSettings, modalOpen, player, view, section, addLinkLauncher, searchLauncher,
    setPrompt, setSearchOpen, validation, cancelValidation });
  const actions = useAppActions({ flush, reset, queue, acceptQueue, notify, setPrompt, setDeciding, setView,
    setFilter, setLyricsTarget, setFolderFlow });
  const closeSearch = useCallback(() => setSearchOpen(false), []);
  const effectiveMode = settings?.appearance === "system" ? systemMode : (settings?.appearance ?? systemMode);
  const ready = Boolean(settings && account && dataFolder);
  const activeTrack = player.snapshot.queue[player.snapshot.index] ?? null;
  const subtitle = view === "Explore" ? "Browse featured releases and playlists from Qobuz."
    : view === "Downloads" ? (filter === "Show all" ? "Your current download session" : filter)
    : view === "Bookmarks" ? "Saved releases and links" : saveStatus;
  return { ...settingsApi, ...queueApi, ...accountApi, ...actions, player, effectiveTheme, applyBootstrap,
    view, setView, filter, setFilter, section, setSection, pauseBusy, setPauseBusy, metadata, dataFolder,
    folderFlow, setFolderFlow, wizardOpen, setWizardOpen, lyricsTarget, setLyricsTarget,
    debugExportOpen, setDebugExportOpen, debugLogStatus, setDebugLogStatus, refreshDebugLogStatus,
    prompt, setPrompt,
    searchOpen, setSearchOpen, toast, setToast, startupError, appRoot, mainRef, searchLauncher, addLinkLauncher,
    toastTimer, notify, dismiss, requestClose, closeSearch, plan, exitConfirmation, modalOpen, effectiveMode, ready, activeTrack, subtitle };
}
export type AppModel = ReturnType<typeof useApp>;
