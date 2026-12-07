import { Compass, Download } from "lucide-react";
import { useId } from "react";
import type { DataFolderInfo, Settings, SettingsPatch } from "@/lib/desktop";
import { MovingChoices } from "./ui/moving-choices";
import { Button, SettingSwitch } from "./ui/primitives";

export function GeneralSettings({
  settings,
  patch,
  folder,
  changeFolder,
}: {
  settings: Settings;
  patch: (changes: SettingsPatch) => void;
  folder: DataFolderInfo;
  changeFolder: () => void;
}) {
  const label = useId();
  const folderName =
    folder.mode === "legacy_portable"
      ? "Existing portable folder"
      : folder.mode === "custom"
        ? "Remote or custom folder"
        : "AppData · This computer";

  return (
    <>
      <p className="field-title" id={label}>Default home</p>
      <MovingChoices className="mode-picker download-mode preview-home" value={settings.defaultHome} role="group" aria-labelledby={label}>
        <Button data-choice="downloads" aria-pressed={settings.defaultHome === "downloads"}
          onClick={() => patch({ defaultHome: "downloads" })}>
          <Download className="icon" aria-hidden />Downloads
        </Button>
        <Button data-choice="explore" aria-pressed={settings.defaultHome === "explore"}
          onClick={() => patch({ defaultHome: "explore" })}>
          <Compass className="icon" aria-hidden />Explore
        </Button>
      </MovingChoices>
      <section className="preview-folder-settings" aria-labelledby={`${label}-folder`}>
        <h3 className="field-title" id={`${label}-folder`}>Data folder</h3>
        <p className="dim">
          suonelo stores your settings, bookmarks, and recent searches here. Your downloaded music stays in your download folder.
        </p>
        <div className="actions preview-folder-state">
          <div>
            <strong>{folderName}</strong>
            <p className="dim">{folder.path || folder.defaultAppDataPath}</p>
          </div>
          <Button onClick={changeFolder}>Change location…</Button>
        </div>
      </section>
      <SettingSwitch
        name="prefetchExplore"
        label="Pre-fetch Explore"
        checked={settings.prefetchExplore}
        description="Pre-load Explore tabs in the background for faster browsing. Uses extra memory while enabled."
        change={prefetchExplore => patch({ prefetchExplore })}
      />
      <SettingSwitch
        name="confirmExit"
        label="Confirm before closing with unfinished downloads"
        checked={settings.confirmExitOnPending}
        description="Ask before stopping downloads or clearing releases that are still waiting."
        change={confirmExitOnPending => patch({ confirmExitOnPending })}
      />
    </>
  );
}
