import type { Dispatch, SetStateAction } from "react";
import type { Account } from "./ipc-types";

export type AppView = "Explore" | "Downloads" | "Bookmarks" | "Settings";
export type FolderFlow = "offline" | "move" | "blocked" | null;
export type StateSetter<T> = Dispatch<SetStateAction<T>>;

export const accountLabels: Record<Account["state"], string> = {
  missing: "Credentials are missing",
  validating: "Validating credentials",
  unvalidated: "Credentials need validation",
  ready: "Signed in",
  rejected: "Qobuz rejected the saved token",
};
