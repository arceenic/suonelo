import { Compass, Search } from "lucide-react";
import { useCallback } from "react";
import { accountLabels } from "@/lib/app-types";
import { errorMessage, type ConnectionLimit } from "@/lib/desktop";
import { isMac } from "@/lib/platform";
import type { AppModel } from "@/lib/use-app";
import { AppDialogs } from "./app-dialogs";
import { AppWorkspace } from "./app-workspace";
import { SpeedControl } from "./connection-controls";
import { filters } from "./library";
import { SuoneloLogo } from "./SuoneloLogo";
import { Toast } from "./toast";
import { Button } from "./ui/primitives";
import { ShellIcon } from "./ui/shell-icon";

const preloadSearch = () => { void import("./catalog-search"); };
const preloadExplore = () => { void import("./explore"); };
const preloadBookmarks = () => { void import("./bookmarks"); };
const preloadSettings = () => { void import("./settings"); };

export function AppShell({ app }: { app: AppModel }) {
  const { appRoot, effectiveMode, effectiveTheme, ready, searchLauncher, prompt, plan, setSearchOpen,
    requestClose, view, setView, queue, bookmarks, filter, setFilter, filterCounts, account, transfers,
    settings, modalOpen, subscribeSpeed, getSpeed, saveLimit, acceptQueue, notify, toast, toastTimer, setToast } = app;

  const dismissToast = useCallback(() => {
    clearTimeout(toastTimer.current);
    setToast(null);
  }, [setToast, toastTimer]);

  const saveSpeedLimit = useCallback(async (value: ConnectionLimit) => {
    try {
      await saveLimit(value, acceptQueue);
      notify("Max connections saved.", "success");
    } catch (error) {
      notify(errorMessage(error), "error");
      throw error;
    }
  }, [acceptQueue, notify, saveLimit]);

  return (
    <div ref={appRoot} id="app" data-mode={effectiveMode} data-theme={effectiveTheme} data-loading={!ready || undefined}>
      <header className="top">
        <div className="brand"><SuoneloLogo /></div>
        {ready && (
          <button ref={searchLauncher} type="button" className="search-launcher" aria-haspopup="dialog"
            aria-keyshortcuts={isMac ? "Meta+F" : "Control+F"} disabled={Boolean(prompt || plan)}
            onMouseEnter={preloadSearch} onFocus={preloadSearch} onClick={() => setSearchOpen(true)}>
            <Search className="icon" aria-hidden /><span>Search Qobuz</span><kbd>{isMac ? "⌘F" : "Ctrl+F"}</kbd>
          </button>
        )}
        <div className="topright">
          <Button className="ghost with-icon" onClick={() => void requestClose()}><ShellIcon name="exit" /> Exit</Button>
        </div>
      </header>
      <aside aria-label="Application navigation">
        <div className="section-label">Library</div>
        <Button aria-current={view === "Explore"} onMouseEnter={preloadExplore} onFocus={preloadExplore} onClick={() => setView("Explore")}>
          <Compass className="icon" aria-hidden /> Explore
        </Button>
        <Button aria-current={view === "Downloads"} onClick={() => setView("Downloads")}>
          <ShellIcon name="downloads" /> Downloads <span className="count">{queue.jobs.length}</span>
        </Button>
        <Button aria-current={view === "Bookmarks"} onMouseEnter={preloadBookmarks} onFocus={preloadBookmarks} onClick={() => setView("Bookmarks")}>
          <ShellIcon name="bookmarks" /> Bookmarks <span className="count">{bookmarks.length}</span>
        </Button>
        {view === "Downloads" && (
          <>
            <div className="section-label">Queue status</div>
            {filters.map(name => (
              <Button key={name} aria-current={filter === name} onClick={() => setFilter(name)}>
                {name} <span className="count">{filterCounts[name]}</span>
              </Button>
            ))}
          </>
        )}
        <div className="sidebar-footer">
          <div className="section-label">Application</div>
          <Button aria-current={view === "Settings"} onMouseEnter={preloadSettings} onFocus={preloadSettings} onClick={() => setView("Settings")}>
            <ShellIcon name="settings" /> Settings
          </Button>
        </div>
      </aside>
      <AppWorkspace app={app} />
      <footer className="foot">
        <span>{account?.state === "ready" && account.accessMode === "preview" ? "MP3 previews only" : account ? accountLabels[account.state] : "Starting"} · {transfers} active {transfers === 1 ? "transfer" : "transfers"}</span>
        <SpeedControl queue={queue} saved={settings?.maxConnections ?? 1} disabled={!ready || modalOpen}
          subscribeSpeed={subscribeSpeed} getSpeed={getSpeed} save={saveSpeedLimit} />
      </footer>
      <Toast toast={toast} dismiss={dismissToast} />
      <AppDialogs app={app} />
    </div>
  );
}
