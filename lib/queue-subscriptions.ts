import { listen } from "@tauri-apps/api/event";
import { observeActivity } from "./application-activity";
import { desktop, type Account, type Bookmark, type QueueEvent } from "./desktop";
import { preloadStage } from "./preload-diagnostic";
import { subscriptionRecovery } from "./subscription-recovery";

type Accept = () => boolean;
type Options = {
  alive: Accept;
  epoch: number | undefined;
  queue: (value: QueueEvent, accept: Accept) => void;
  bookmarks: (value: Bookmark[]) => void;
  failure: () => void;
};

export function observeQueue(options: Options) {
  let alive = true, epoch = options.epoch, bookmarkRevision = -1;
  const current = (accept: Accept) => () => alive && options.alive() && accept();
  const recovery = subscriptionRecovery({
    connect: [
      async (accept, signal) => {
        const valid = current(accept);
        const dispose = await desktop.subscribeQueue(value => { if (valid()) options.queue(value, valid); }, signal);
        if (valid()) preloadStage("queue");
        return dispose;
      },
      async (accept, signal) => {
        const valid = current(accept);
        const dispose = await desktop.subscribeBookmarks(value => {
          if (!valid() || value.revision <= bookmarkRevision) return;
          bookmarkRevision = value.revision;
          options.bookmarks(value.bookmarks);
        }, signal);
        if (valid()) preloadStage("bookmarks");
        return dispose;
      },
    ],
    refresh: async accept => {
      const valid = current(accept), revision = bookmarkRevision;
      const results = await Promise.allSettled([
        desktop.queueSnapshot().then(value => { if (valid()) options.queue(value, valid); }),
        desktop.listBookmarks().then(value => {
          // list_bookmarks is unversioned; a concurrent Channel snapshot wins.
          if (valid() && revision === bookmarkRevision) options.bookmarks(value);
        }),
      ]);
      const failure = results.find(result => result.status === "rejected");
      if (failure?.status === "rejected") throw failure.reason;
    },
    failure: options.failure,
  });
  let active = false, cycle: number | undefined;
  const stopActivity = observeActivity(activity => {
    const next = activity.active && options.alive();
    const missedWake = next && active && cycle !== undefined && activity.cycle !== cycle;
    active = next; cycle = activity.cycle;
    if (missedWake) recovery.restart(); else recovery.update(next);
  });
  const accountRegistration = listen<Account>("account-changed", ({ payload }) => {
    if (!alive || !options.alive() || payload.epoch === epoch) return;
    epoch = payload.epoch;
    recovery.restart();
  });
  void accountRegistration.catch(error => console.warn("Queue account listener failed", error));
  return () => {
    alive = false;
    recovery.dispose(); stopActivity();
    void accountRegistration.then(stop => stop()).catch(() => {});
  };
}
