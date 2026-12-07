import { listen } from "@tauri-apps/api/event";
import { desktop } from "./desktop";
import { activityObserver, type ApplicationActivity } from "./activity-observer";
import type { ApplicationLifecycle } from "./ipc-types";

export type { ApplicationActivity } from "./activity-observer";
const observers = new Set<(value: ApplicationActivity) => void>();
let stop: (() => void) | undefined;
let current: ApplicationActivity = { active: false, cycle: 0, revision: 0 };

/** One renderer lifecycle listener, shared by queue, Explore and player. */
export function observeActivity(receive: (activity: ApplicationActivity) => void) {
  observers.add(receive);
  receive(current);
  if (!stop) stop = activityObserver({
    hidden: () => document.hidden,
    visibility: handler => {
      document.addEventListener("visibilitychange", handler);
      return () => document.removeEventListener("visibilitychange", handler);
    },
    listen: handler => listen<ApplicationLifecycle>("application-lifecycle", ({ payload }) => handler(payload)),
    snapshot: desktop.lifecycleSnapshot,
    visible: desktop.applicationVisibility,
    failure: error => console.warn("Application lifecycle unavailable", error),
  }, value => {
    current = value;
    for (const observer of observers) observer(value);
  });
  return () => {
    observers.delete(receive);
    if (!observers.size) {
      stop?.(); stop = undefined;
      current = { active: false, cycle: 0, revision: 0 };
    }
  };
}
