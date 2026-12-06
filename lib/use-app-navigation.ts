import { useEffect, type RefObject } from "react";
import { isMac } from "./platform";
import type { AppView, StateSetter } from "./app-types";
import type { Section } from "@/components/settings";
import type { Prompt, useAccount } from "./use-account";
import type { useAudioPlayer } from "./use-audio-player";

function isInteractiveTarget(target: EventTarget | null) {
  return target instanceof Element && Boolean(target.closest("input, textarea, select, button, a, [contenteditable], [role='slider']"));
}

type Options = {
  hasSettings: boolean; modalOpen: boolean; player: ReturnType<typeof useAudioPlayer>; view: AppView; section: Section;
  addLinkLauncher: RefObject<HTMLButtonElement | null>; searchLauncher: RefObject<HTMLButtonElement | null>;
  setPrompt: StateSetter<Prompt | null>; setSearchOpen: StateSetter<boolean>;
  validation: ReturnType<typeof useAccount>["validation"]; cancelValidation: ReturnType<typeof useAccount>["cancelValidation"];
};
export function useAppNavigation({ hasSettings, modalOpen, player, view, section, addLinkLauncher,
  searchLauncher, setPrompt, setSearchOpen, validation, cancelValidation }: Options) {
  useEffect(() => {
    function shortcut(event: KeyboardEvent) {
      if (!hasSettings || modalOpen || event.repeat || event.defaultPrevented) return;
      if (event.code === "Space" && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) {
        if (!player.open || isInteractiveTarget(event.target)) return;
        event.preventDefault();
        void player.togglePause();
        return;
      }
      const primaryModifier = isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
      if (!primaryModifier || event.altKey || event.shiftKey) return;
      switch (event.key.toLowerCase()) {
        case "n":
          if (view === "Explore") return;
          event.preventDefault();
          addLinkLauncher.current?.focus();
          setPrompt({ kind: "add" });
          break;
        case "f":
          event.preventDefault();
          searchLauncher.current?.focus();
          setSearchOpen(true);
          break;
      }
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, [hasSettings, modalOpen, player.open, player.togglePause, view]);

  useEffect(() => {
    if ((validation?.origin === "settings" && (view !== "Settings" || section !== "Account")) ||
        (validation?.origin === "notice" && view === "Settings")) {
      void cancelValidation();
    }
  }, [view, section, validation?.origin, cancelValidation]);
}
