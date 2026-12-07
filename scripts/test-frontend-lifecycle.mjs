import assert from "node:assert/strict";
import test from "node:test";
import { controlledClock, deferred, hookHost, loadTs, settle } from "./helpers/frontend-test-runtime.mjs";

test("owned Tauri channels unregister immediately on abort and dispose late native success", async () => {
  const callbacks = new Map(), pending = deferred(), calls = []; let nextId = 0, received = 0;
  class Channel {
    constructor(onmessage) { this.id = ++nextId; this.onmessage = onmessage; callbacks.set(this.id, this); }
  }
  const { subscribeOwned } = loadTs("lib/desktop-subscription.ts", {
    "@tauri-apps/api/core": { Channel, invoke: (name, args) => {
      calls.push([name, args]); return name.startsWith("subscribe_") ? pending.promise : Promise.resolve();
    } },
  }, { window: { __TAURI_INTERNALS__: { unregisterCallback: id => callbacks.delete(id) } } });
  const controller = new AbortController();
  const result = subscribeOwned("queue", () => { received += 1; }, controller.signal);
  const channel = callbacks.get(1); channel.onmessage({}); assert.equal(received, 1);
  controller.abort(); assert.equal(callbacks.size, 0);
  channel.onmessage({}); assert.equal(received, 1);
  pending.resolve(1); const dispose = await result; dispose(); await settle();
  assert.equal(calls.filter(([name]) => name === "unsubscribe_queue").length, 2,
    "late registration is explicitly removed even if pre-registration unsubscribe did nothing");
});

test("failed and successful owned subscriptions both release callback/native ownership exactly once", async () => {
  const callbacks = new Set(), calls = []; let id = 0, channel, failing = true;
  class Channel { constructor(onmessage) { this.id = ++id; this.onmessage = onmessage; callbacks.add(this.id); channel = this; } }
  const { subscribeOwned } = loadTs("lib/desktop-subscription.ts", {
    "@tauri-apps/api/core": { Channel, invoke: async (name, args) => {
      calls.push(name);
      if (name.startsWith("subscribe_")) { if (failing) throw new Error("lost"); return args.channel.id; }
    } },
  }, { window: { __TAURI_INTERNALS__: { unregisterCallback: key => callbacks.delete(key) } } });
  await assert.rejects(subscribeOwned("bookmarks", () => {}), /lost/); await settle();
  assert.equal(callbacks.size, 0);
  failing = false; let received = 0;
  const dispose = await subscribeOwned("bookmarks", () => { received += 1; });
  channel.onmessage({}); dispose(); dispose(); channel.onmessage({}); await settle();
  assert.equal(received, 1); assert.equal(callbacks.size, 0);
  assert.equal(calls.filter(name => name === "unsubscribe_bookmarks").length, 2);
});

test("one shared activity observer serves all hooks and cleans both listener surfaces", async () => {
  let listeners = 0, visibility = 0, snapshots = 0;
  const { activityObserver } = loadTs("lib/activity-observer.ts");
  const { observeActivity } = loadTs("lib/application-activity.ts", {
    "./activity-observer": { activityObserver },
    "@tauri-apps/api/event": { listen: async () => { listeners += 1; return () => { listeners -= 1; }; } },
    "./desktop": { desktop: {
      lifecycleSnapshot: async () => { snapshots += 1; return { cycle: 0, phase: "awake" }; },
      applicationVisibility: async () => {},
    } },
  }, { document: { hidden: false, addEventListener: () => { visibility += 1; }, removeEventListener: () => { visibility -= 1; } } });
  const one = [], two = [], three = [];
  const stopOne = observeActivity(value => one.push(value));
  const stopTwo = observeActivity(value => two.push(value));
  const stopThree = observeActivity(value => three.push(value));
  await settle(); assert.equal(snapshots, 1); assert.equal(listeners, 1); assert.equal(visibility, 1);
  assert.equal(one.at(-1).active, true); assert.equal(two.at(-1).active, true); assert.equal(three.at(-1).active, true);
  stopOne(); stopTwo(); assert.equal(listeners, 1);
  stopThree(); await settle(); assert.equal(listeners, 0); assert.equal(visibility, 0);
});

test("queue reconciliation rejects old bookmarks, parked snapshots and old-account callbacks", async () => {
  const clock = controlledClock(), queueReads = [], bookmarkReads = [], queued = [], bookmarks = [];
  const queueHandlers = [], bookmarkHandlers = []; let activity, account, stopAccount = 0, disposals = 0;
  const { subscriptionRecovery } = loadTs("lib/subscription-recovery.ts", {}, clock.globals);
  const desktop = {
    queueSnapshot: () => { const read = deferred(); queueReads.push(read); return read.promise; },
    listBookmarks: () => { const read = deferred(); bookmarkReads.push(read); return read.promise; },
    subscribeQueue: async fn => { queueHandlers.push(fn); return () => { disposals += 1; }; },
    subscribeBookmarks: async fn => { bookmarkHandlers.push(fn); return () => { disposals += 1; }; },
  };
  const { observeQueue } = loadTs("lib/queue-subscriptions.ts", {
    "./desktop": { desktop }, "./subscription-recovery": { subscriptionRecovery },
    "./application-activity": { observeActivity: fn => { activity = fn; fn({ active: false }); return () => {}; } },
    "./preload-diagnostic": { preloadStage() {} },
    "@tauri-apps/api/event": { listen: async (_, fn) => { account = fn; return () => { stopAccount += 1; }; } },
  });
  const stop = observeQueue({ alive: () => true, epoch: 1, queue: value => queued.push(value),
    bookmarks: value => bookmarks.push(value), failure() {} });
  activity({ active: true }); await settle();
  bookmarkHandlers[0]({ revision: 5, bookmarks: ["current"] });
  bookmarkReads[0].resolve(["older"]); queueReads[0].resolve({ revision: 2 }); await settle();
  assert.equal(bookmarks.length, 1); assert.equal(bookmarks[0][0], "current");
  activity({ active: false }); assert.equal(clock.count(), 0); assert.equal(disposals, 2);
  queueHandlers[0]({ revision: 3 }); assert.equal(queued.length, 1);
  activity({ active: true }); await settle(); assert.equal(queueReads.length, 2);
  account({ payload: { epoch: 2 } }); await settle(); assert.equal(queueReads.length, 3);
  queueReads[1].resolve({ revision: 100 }); bookmarkReads[1].resolve(["old account"]);
  queueHandlers[1]({ revision: 101 }); bookmarkHandlers[1]({ revision: 8, bookmarks: ["late"] });
  queueReads[2].resolve({ revision: 7 }); bookmarkReads[2].resolve(["new account"]); await settle();
  assert.deepEqual(queued.map(value => value.revision), [2, 7]);
  assert.equal(bookmarks.at(-1)[0], "new account");
  stop(); await settle(); assert.equal(disposals, 6); assert.equal(stopAccount, 1); assert.equal(clock.count(), 0);
});

test("old gap fetch cannot mutate a new queue session or block its missing-event repair", async () => {
  const host = hookHost(), reads = [];
  const { useQueue, emptyQueue } = loadTs("lib/use-queue.ts", {
    react: host.react, "./queue-subscriptions": { observeQueue() {} },
    "./desktop": { desktop: { queueSnapshot: () => { const value = deferred(); reads.push(value); return value.promise; } } },
  });
  const render = () => host.render(() => useQueue(() => {}));
  let queue = render(), oldActive = true;
  queue.acceptQueue({ ...emptyQueue, revision: 1 });
  queue.acceptQueue({ revision: 3, bytesPerSecond: 3 }, () => oldActive);
  oldActive = false;
  queue.acceptQueue({ revision: 4, bytesPerSecond: 4 }, () => true);
  assert.equal(reads.length, 2, "an invalidated gap request cannot suppress a new session's repair");
  reads[1].resolve({ ...emptyQueue, revision: 4 }); await settle();
  reads[0].resolve({ ...emptyQueue, revision: 100 }); await settle();
  queue = render(); assert.equal(queue.queue.revision, 4);
  queue.acceptQueue({ revision: 6, bytesPerSecond: 6 });
  host.unmount(); reads[2].resolve({ ...emptyQueue, revision: 200 }); await settle();
  assert.equal(render().queue.revision, 4, "unmounted action gap repairs cannot publish");
});

test("an awake-only new cycle refreshes once, replaces handles and rejects old callbacks and snapshots", async () => {
  const clock = controlledClock(), reads = [], handlers = [], written = [];
  let activity, disposed = 0;
  const { subscriptionRecovery } = loadTs("lib/subscription-recovery.ts", {}, clock.globals);
  const { observeQueue } = loadTs("lib/queue-subscriptions.ts", {
    "./subscription-recovery": { subscriptionRecovery }, "./preload-diagnostic": { preloadStage() {} },
    "./application-activity": { observeActivity: receive => { activity = receive; receive({ active: false, cycle: 0 }); return () => {}; } },
    "@tauri-apps/api/event": { listen: async () => () => {} },
    "./desktop": { desktop: {
      subscribeQueue: async receive => { handlers.push(receive); return () => { disposed += 1; }; },
      subscribeBookmarks: async () => () => { disposed += 1; },
      queueSnapshot: () => { const value = deferred(); reads.push(value); return value.promise; }, listBookmarks: async () => [],
    } },
  });
  const stop = observeQueue({ alive: () => true, epoch: 1, queue: value => written.push(value.revision), bookmarks() {}, failure() {} });
  activity({ active: true, cycle: 0 }); await settle(); assert.equal(reads.length, 1);
  activity({ active: true, cycle: 1 }); await settle(); assert.equal(reads.length, 2); assert.equal(disposed, 2);
  activity({ active: true, cycle: 1 }); await settle(); assert.equal(reads.length, 2);
  handlers[0]({ revision: 100 }); reads[0].resolve({ revision: 101 });
  handlers[1]({ revision: 7 }); reads[1].resolve({ revision: 8 }); await settle();
  assert.deepEqual(written, [7, 8]); assert.equal(clock.count(), 0);
  stop(); await settle(); assert.equal(disposed, 4); assert.equal(clock.count(), 0);
});

test("player visibility parks UI ticks, refreshes once per activation and keeps one generic subscription", async () => {
  const host = hookHost(), initial = deferred(), wake = deferred(), notices = [];
  let activity, playerEvent, subscriptions = 0, snapshotReads = 0, deviceReads = 0;
  const module = loadTs("lib/use-audio-player.ts", {
    react: host.react,
    "./application-activity": { observeActivity: fn => { activity = fn; fn({ active: false }); return () => {}; } },
    "./desktop": { desktop: {
      playerListDevices: async () => { deviceReads += 1; return []; },
      subscribePlayer: fn => { subscriptions += 1; playerEvent = fn; return initial.promise; },
      playerSnapshot: () => { snapshotReads += 1; return wake.promise; },
    }, errorCode: error => error?.code, errorMessage: String },
  }, {}, "exports.testApi = { initialSnapshot, getPositionMs, getSnapshot };");
  const render = () => host.render(() => module.useAudioPlayer(message => notices.push(message)));
  render();
  assert.equal(deviceReads, 0); assert.equal(subscriptions, 0);
  activity({ active: true }); await settle();
  const snapshot = { ...module.testApi.initialSnapshot, revision: 2, generation: 1, commandId: 1,
    track: { jobId: 2, fileId: 3 }, state: "playing", positionMs: 1200 };
  initial.resolve(snapshot); await settle();
  assert.equal(module.testApi.getPositionMs(), 1200);
  activity({ active: false });
  playerEvent({ kind: "tick", data: { ...snapshot, positionMs: 1400 } });
  assert.equal(module.testApi.getPositionMs(), 1200);
  activity({ active: true }); await settle();
  assert.equal(subscriptions, 1); assert.equal(snapshotReads, 1); assert.equal(deviceReads, 2);
  wake.resolve({ ...snapshot, revision: 3, commandId: 2, state: "paused", positionMs: 1300 }); await settle();
  assert.equal(module.testApi.getSnapshot().track.fileId, 3);
  assert.equal(module.testApi.getSnapshot().state, "paused");
  assert.equal(module.testApi.getPositionMs(), 1300); assert.equal(notices.length, 0);
  host.unmount();
  playerEvent({ kind: "tick", data: { ...snapshot, commandId: 2, positionMs: 2000 } });
  assert.equal(module.testApi.getPositionMs(), 1300);
});

test("Explore parks requests while preserving warm feed/detail/artwork and ignores old completions", async () => {
  const host = hookHost(), feedReads = [], detailReads = [], artReads = [];
  let activity, stopped = 0, eventListeners = 0;
  const { useRequestActivity } = loadTs("lib/use-request-activity.ts", {
    react: host.react,
    "./application-activity": { observeActivity: fn => { activity = fn; fn({ active: false }); return () => { stopped += 1; }; } },
  });
  const deferredRead = list => { const value = deferred(); list.push(value); return value.promise; };
  const desktopModule = { desktop: {
    exploreFeed: () => deferredRead(feedReads), exploreDetail: () => deferredRead(detailReads),
    exploreArtwork: () => deferredRead(artReads), exploreEmptyCategories: async () => [],
  }, errorCode: error => error?.code, errorMessage: String };
  const artworkModule = loadTs("lib/use-explore-artwork.ts", { react: host.react, "./desktop": desktopModule });
  const { useExplore } = loadTs("lib/use-explore.ts", {
    react: host.react, "./use-request-activity": { useRequestActivity },
    "./use-explore-artwork": artworkModule,
    "./explore-feed-cache": loadTs("lib/explore-feed-cache.ts"),
    "@tauri-apps/api/event": { listen: async () => { eventListeners += 1; return () => { eventListeners -= 1; }; } },
    "./use-catalog-search": { isPreviewEligible: () => true, loadSearchGenres: async () => [] },
    "./desktop": desktopModule,
  });
  const item = { kind: "album", id: "1", title: "Warm album" };
  const art = revision => ({ revision, variants: [{ width: 192, height: 192, encodedBytes: 100, url: revision }] });
  const account = { state: "ready", epoch: 1 };
  const render = () => host.render(() => useExplore({ account, scrollPane: { current: null }, notify() {} }));
  let explore = render(); assert.equal(feedReads.length, 0);
  activity({ active: true }); explore = render(); await settle();
  assert.equal(feedReads.length, 1);
  feedReads[0].resolve({ category: "new_releases", genres: [], items: [item], hasMore: false }); await settle();
  explore = render(); explore.loadArtwork("album", "1"); artReads[0].resolve(art("warm-art")); await settle();
  explore.openItem(item); detailReads[0].resolve({ item, tracks: [] }); await settle();
  explore = render(); explore.loadArtwork("album", "2");
  activity({ active: false }); artReads[1].resolve(art("stale-art")); await settle();
  explore = render(); assert.equal(explore.feed.items[0].id, "1"); assert.equal(explore.detail.item.id, "1");
  assert.equal(explore.getArtwork("album:1")?.revision, "warm-art"); assert.equal(explore.getArtwork("album:2"), undefined);
  explore.loadArtwork("album", "3"); await explore.loadMore(); explore.retryDetail();
  assert.equal(artReads.length, 2); assert.equal(detailReads.length, 1); assert.equal(feedReads.length, 1);
  activity({ active: true }); explore = render(); await settle();
  assert.equal(detailReads.length, 1, "a warm open detail does not refetch unnecessarily");
  explore.loadArtwork("album", "2"); artReads[2].resolve(art("fresh-art")); await settle();
  explore = render(); assert.equal(explore.getArtwork("album:2")?.revision, "fresh-art", "cancelled visible artwork can retry on wake");
  explore.refresh(); assert.equal(feedReads.length, 2);
  explore.retryDetail(); assert.equal(detailReads.length, 2);
  account.epoch = 2; explore = render(); await settle();
  assert.equal(feedReads.length, 3, "account switch refreshes even while the old cached detail is open");
  feedReads[1].resolve({ category: "new_releases", genres: [], items: [{ ...item, id: "stale" }] }); await settle();
  detailReads[1].resolve({ item: { ...item, id: "stale-detail" }, tracks: [] }); await settle();
  explore = render(); assert.notEqual(explore.feed?.items[0]?.id, "stale");
  assert.equal(explore.detail, undefined);
  feedReads[2].resolve({ category: "new_releases", genres: [], items: [{ ...item, id: "new account" }] }); await settle();
  explore = render(); assert.equal(explore.feed.items[0].id, "new account"); assert.equal(explore.detail, undefined);
  explore.loadArtwork("album", "4");
  account.state = "unvalidated"; explore = render(); artReads[3].resolve(art("old-ready-account-art")); await settle();
  explore = render(); assert.equal(explore.getArtwork("album:4"), undefined);
  host.unmount(); await settle(); assert.equal(stopped, 1); assert.equal(eventListeners, 0);
});
