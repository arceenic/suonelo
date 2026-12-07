import assert from "node:assert/strict";
import test from "node:test";
import { controlledClock, deferred, hookHost, loadTs, settle } from "./helpers/frontend-test-runtime.mjs";

const art = (revision, bytes = 100) => ({ revision, variants: [{ width: 192, height: 192, encodedBytes: bytes, url: `local://${revision}` }] });
function artworkHost() {
  const host = hookHost(), reads = [], clock = controlledClock();
  let epoch = 1, active = true;
  const activity = { activation: 1, capture: () => () => active };
  const module = loadTs("lib/use-explore-artwork.ts", { react: host.react,
    "./desktop": { desktop: { exploreArtwork: (...args) => { const read = deferred(); reads.push({ ...read, args }); return read.promise; } } } }, clock.globals);
  const render = () => host.render(() => module.useExploreArtwork(epoch, true, activity));
  return { render, reads, clock, host, account: () => { epoch += 1; }, park: () => { active = false; render().park(); } };
}

test("artwork deduplicates, rejects late generations including finally, clears account ownership and releases detail", async () => {
  const h = artworkHost(); let state = h.render();
  state.loadArtwork("album", "same"); state.loadArtwork("album", "same"); assert.equal(h.reads.length, 1);
  const oldLoad = state.loadArtwork;
  h.account(); state = h.render();
  oldLoad("album", "old-observer"); await settle();
  assert.equal(h.reads.length, 1, "an old account observer cannot start IPC in the new scope");
  assert.equal(state.getArtwork("album:old-observer"), undefined);
  state.loadArtwork("album", "same");
  h.reads[0].resolve(art("old")); await settle();
  state.loadArtwork("album", "same"); assert.equal(h.reads.length, 2, "stale finally cannot clear a new flight");
  assert.equal(h.render().getArtwork("album:same"), undefined);
  h.reads[1].resolve(art("new")); await settle(); assert.equal(h.render().getArtwork("album:same").revision, "new");
  state.loadArtwork("playlist", "detail", true); state.releaseDetail();
  h.reads[2].resolve(art("closed")); await settle(); assert.equal(h.render().getArtwork("playlist:detail:hires"), undefined);
  state.loadArtwork("album", "parked"); h.park(); h.reads[3].resolve(art("parked")); await settle();
  assert.equal(h.render().getArtwork("album:parked"), undefined);
  assert.equal(h.render().getArtwork("album:same").revision, "new", "parking keeps warm covers");
  h.host.unmount();
});

test("artwork evicts oldest unpinned encoded bytes and bounds recent entry count while keeping warm/near priority", async () => {
  const h = artworkHost(); let state = h.render();
  for (const id of ["warm", "old", "new"]) {
    state.loadArtwork("album", id); h.reads.at(-1).resolve(art(id, 16 * 1024 * 1024)); await settle();
    if (id === "warm") state.keepWarm("new_releases", [{ kind: "album", id }]);
    state.loadArtwork("album", id, false, false);
  }
  state = h.render(); assert.equal(state.getArtwork("album:old"), undefined);
  assert.equal(state.getArtwork("album:warm").revision, "warm"); assert.equal(state.getArtwork("album:new").revision, "new");
  for (let i = 0; i < 180; i++) {
    state.loadArtwork("album", `small${i}`); h.reads.at(-1).resolve(art(`${i}`, 1)); await settle();
    state.loadArtwork("album", `small${i}`, false, false);
  }
  state = h.render(); assert.equal(state.getArtwork("album:small0"), undefined); assert.equal(state.getArtwork("album:small179").revision, "179");
  assert.equal(state.getArtwork("album:warm").revision, "warm"); h.host.unmount();
});

test("failed artwork retries briefly only while near and awake, then stops without healthy idle timers", async () => {
  const h = artworkHost(); const state = h.render(); state.loadArtwork("album", "retry");
  h.reads[0].reject(new Error("temporary")); await settle(); assert.equal(h.clock.count(), 1);
  await h.clock.advance(400); assert.equal(h.reads.length, 2);
  h.reads[1].reject(new Error("temporary")); await settle(); await h.clock.advance(1200);
  h.reads[2].reject(new Error("offline")); await settle(); assert.equal(h.clock.count(), 0);
  assert.equal(h.render().getArtwork("album:retry"), null);
  state.loadArtwork("album", "hidden"); h.reads[3].reject(new Error("temporary")); await settle();
  h.park(); assert.equal(h.clock.count(), 0); await h.clock.advance(5000); assert.equal(h.reads.length, 4);
  h.host.unmount();
});

function exploreHost() {
  const host = hookHost(), feeds = [], empties = [], details = [], closes = [];
  const account = { state: "ready", epoch: 1 };
  let now = 1000;
  const desktop = { exploreCloseDetail: async (...args) => { closes.push(args); }, exploreFeed: request => { const read = deferred(); feeds.push({ ...read, request }); return read.promise; },
    exploreEmptyCategories: genres => { const read = deferred(); empties.push({ ...read, genres }); return read.promise; },
    exploreDetail: request => { const read = deferred(); details.push({ ...read, request }); return read.promise; } };
  const activity = { activation: 1, state: { current: { active: true } }, capture: () => { const epoch = account.epoch; return () => epoch === account.epoch; } };
  const module = loadTs("lib/use-explore.ts", { react: host.react,
    "./desktop": { desktop, errorCode: err => err.code, errorMessage: String },
    "./use-request-activity": { useRequestActivity: () => activity },
    "./use-explore-artwork": { useExploreArtwork: () => ({ park() {}, getArtwork() {}, loadArtwork() {}, keepWarm() {}, releaseDetail() {} }) },
    "./explore-feed-cache": loadTs("lib/explore-feed-cache.ts"),
    "./use-catalog-search": { isPreviewEligible: () => true, loadSearchGenres: async () => [] },
    "@tauri-apps/api/event": { listen: async () => () => {} },
  }, { Date: { now: () => now }, CSS: { escape: value => value } });
  const scrollPane = { current: null };
  return { feeds, empties, details, closes, scrollPane, account, host, advance: ms => { now += ms; }, render: () => host.render(() => module.useExplore({ account, scrollPane, notify() {} })) };
}
const feed = (category, id, genres = []) => ({ category, genres, items: [{ kind: "album", id, title: id }], nextOffset: 24, hasMore: true });

test("category selection paints the correct first page synchronously, refreshes stale data and rejects superseded replies", async () => {
  const h = exploreHost(); h.render(); h.feeds[0].resolve(feed("new_releases", "first")); await settle();
  let state = h.render(); state.selectCategory("playlists"); h.feeds[1].resolve(feed("playlists", "playlist")); await settle();
  state = h.render(); state.selectCategory("new_releases"); state = h.render();
  assert.equal(state.feed.items[0].id, "first"); assert.equal(state.loading, false);
  assert.equal(h.feeds.at(-1).request.refresh, false, "warm native synchronization cannot delay local paint");
  h.advance(600001); state.selectCategory("playlists"); state = h.render();
  assert.equal(state.feed.items[0].id, "playlist"); assert.equal(h.feeds.at(-1).request.refresh, true);
  h.feeds[2].resolve(feed("new_releases", "late")); await settle(); assert.equal(h.render().feed.items[0].id, "playlist");
  h.feeds.at(-1).resolve(feed("playlists", "fresh")); await settle(); assert.equal(h.render().feed.items[0].id, "fresh");
  h.account.epoch += 1; h.render(); await settle(); assert.equal(h.render().feed, undefined);
  h.host.unmount();
});

test("old genre-empty replies cannot hide or redirect the newer canonical filter", async () => {
  const h = exploreHost(); h.render(); h.feeds[0].resolve(feed("new_releases", "initial")); await settle();
  let state = h.render(); state.changeGenres([112, 80, 112]); state = h.render();
  assert.deepEqual([...state.selectedGenres], [80, 112]);
  h.empties[0].resolve(["new_releases"]); await settle();
  assert.equal(h.render().category, "new_releases");
  assert.ok(h.render().visibleCategories.some(entry => entry.id === "new_releases"));
  h.feeds.at(-1).resolve(feed("new_releases", "filtered", [80, 112])); await settle();
  assert.equal(h.render().feed.items[0].id, "filtered"); h.host.unmount();
});

test("five category metadata pages are keyed by account and canonical genres without retaining additional pages", () => {
  const { ExploreFeedCache } = loadTs("lib/explore-feed-cache.ts"); const cache = new ExploreFeedCache();
  for (const category of ["new_releases", "playlists", "essentials", "top_albums", "awards"]) cache.put(1, feed(category, category, [80, 112]));
  assert.equal(cache.get(1, "awards", [112, 80, 112]).feed.items[0].id, "awards");
  assert.equal(cache.get(2, "awards", [80, 112]), undefined); assert.equal(cache.get(1, "awards", []), undefined);
  cache.put(1, feed("awards", "new-filter", [80])); assert.equal(cache.get(1, "awards", [80, 112]), undefined);
  assert.equal(cache.get(1, "playlists", [80, 112]).feed.items[0].id, "playlists");
});


test("detail Back restores the shelf scroll/focus anchor and closes its native pin without replacing the long feed", async () => {
  const h = exploreHost(), scrolls = [], focus = [];
  h.scrollPane.current = { scrollTop: 750, scrollTo: value => scrolls.push(value.top) };
  h.render(); const first = feed("new_releases", "anchor"); first.items.push({ kind: "album", id: "tail", title: "Tail" });
  h.feeds[0].resolve(first); await settle(); let state = h.render();
  state.shelf.current = { querySelector: selector => ({ focus: options => focus.push({ selector, options }) }) };
  state.openItem(first.items[0]); state = h.render(); assert.equal(scrolls.at(-1), 0);
  h.details[0].resolve({ item: first.items[0], tracks: [] }); await settle(); state = h.render();
  state.back(); state = h.render(); await settle();
  assert.equal(scrolls.at(-1), 750); assert.match(focus.at(-1).selector, /anchor/);
  assert.equal(focus.at(-1).options.preventScroll, true); assert.equal(state.feed.items.length, 2);
  assert.equal(state.openingItem, undefined); assert.equal(h.closes.length, 1); assert.equal(h.closes[0][1], 1);
  assert.equal(h.feeds.length, 1); h.host.unmount();
});
