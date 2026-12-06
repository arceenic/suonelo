import type { Dispatch, SetStateAction } from "react";
export type AppView = "Explore" | "Downloads" | "Bookmarks" | "Settings";
export type FolderFlow = "offline" | "move" | "blocked" | null;
export type StateSetter<T> = Dispatch<SetStateAction<T>>;
