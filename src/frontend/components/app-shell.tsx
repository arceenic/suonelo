import { Compass, Search } from "lucide-react";
import { errorMessage } from "@/lib/desktop";
import { isMac } from "@/lib/platform";
import type { AppModel } from "@/lib/use-app";
import { SpeedControl } from "./connection-controls";
import { filters } from "./library";
import { accountLabels } from "./settings";
import { Toast } from "./toast";
import { SuoneloLogo } from "./SuoneloLogo";
import { Button } from "./ui/primitives";
import { ShellIcon } from "./ui/shell-icon";
import { AppWorkspace } from "./app-workspace";
import { AppDialogs } from "./app-dialogs";

export function AppShell({ app }: { app: AppModel }) {
  const { appRoot, effectiveMode, effectiveTheme, ready, searchLauncher, prompt, plan, setSearchOpen,
    requestClose, view, setView, queue, bookmarks, filter, setFilter, filterCounts, account, transfers,
    settings, modalOpen, subscribeSpeed, getSpeed, saveLimit, acceptQueue, notify, toast, toastTimer, setToast } = app;
  return (
    <div ref={appRoot} id="app" data-mode={effectiveMode} data-theme={effectiveTheme} data-loading={!ready || undefined}>
      <header className="top">
        <div className="brand"><SuoneloLogo /></div>
        {ready && <button ref={searchLauncher} type="button" className="search-launcher" aria-haspopup="dialog" aria-keyshortcuts={isMac ? "Meta+F" : "Control+F"}
          disabled={Boolean(prompt || plan)} onClick={() => setSearchOpen(true)}>
          <Search className="icon" aria-hidden /><span>Search Qobuz</span><kbd>{isMac ? "⌘F" : "Ctrl+F"}</kbd>
        </button>}
        <div className="topright">
          <Button className="ghost with-icon" onClick={() => void requestClose()}><ShellIcon name="exit" /> Exit</Button>
        </div>
      </header>
      <aside aria-label="Application navigation">
        <div className="section-label">Library</div>
        <Button aria-current={view === "Explore"} onClick={() => setView("Explore")}>
          <Compass className="icon" aria-hidden /> Explore
        </Button>
        <Button aria-current={view === "Downloads"} onClick={() => setView("Downloads")}>
          <ShellIcon name="downloads" /> Downloads <span className="count">{queue.jobs.length}</span>
        </Button>
        <Button aria-current={view === "Bookmarks"} onClick={() => setView("Bookmarks")}>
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
          <Button aria-current={view === "Settings"} onClick={() => setView("Settings")}><ShellIcon name="settings" /> Settings</Button>
        </div>
      </aside>
      <AppWorkspace app={app} />
      <footer className="foot">
        <span>{account?.state === "ready" && account.accessMode === "preview" ? "MP3 previews only" : account ? accountLabels[account.state] : "Starting"} · {transfers} active {transfers === 1 ? "transfer" : "transfers"}</span>
        <SpeedControl queue={queue} saved={settings?.maxConnections ?? 1} disabled={!ready || modalOpen}
          subscribeSpeed={subscribeSpeed} getSpeed={getSpeed}
          save={async value => {
            try {
              await saveLimit(value, acceptQueue);
              notify("Max connections saved.", "success");
            } catch (error) {
              notify(errorMessage(error), "error");
              throw error;
            }
          }} />
      </footer>
      <Toast toast={toast} dismiss={() => { clearTimeout(toastTimer.current); setToast(null); }} />
      <AppDialogs app={app} />
    </div>
  );
}
