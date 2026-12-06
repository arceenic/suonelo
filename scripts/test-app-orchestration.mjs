import assert from "node:assert/strict";
import test from "node:test";
import { deferred, hookHost, loadTs, settle } from "./helpers/frontend-test-runtime.mjs";

test("application bootstrap waits for account listener, applies initial state and cleans the session", async () => {
  const host = hookHost(), ready = deferred(), boot = deferred(), metadata = deferred(), calls = [], listeners = new Set();
  const preference = { matches: true, addEventListener: (_, fn) => listeners.add(fn), removeEventListener: (_, fn) => listeners.delete(fn) };
  const { useAppBootstrap } = loadTs("lib/use-app-bootstrap.ts", {
    react: host.react, "./desktop": { desktop: {
      bootstrap: () => { calls.push("bootstrap"); return boot.promise; }, metadataCatalog: () => metadata.promise,
    }, errorMessage: String },
  }, { matchMedia: () => preference, clearTimeout: () => calls.push("clear-toast") });
  const options = {
    settings: { initialize: (...values) => calls.push(["settings", ...values]), flush: async () => calls.push("flush") },
    queue: { acceptQueue: value => calls.push(["queue", value]), applyBookmarks: value => calls.push(["bookmarks", value]),
      subscribeChannels: (alive, epoch) => { calls.push(["channels", alive(), epoch]); return () => calls.push("stop-channels"); } },
    account: { listenAccountChanges: () => ({ ready: ready.promise, unlisten: () => calls.push("stop-account") }),
      applyBootstrapAccount: (...value) => calls.push(["account", ...value]) },
    setDataFolder: value => calls.push(["folder", value]), setWizardOpen: value => calls.push(["wizard", value]),
    setFolderFlow: value => calls.push(["flow", value]), setView: value => calls.push(["view", value]),
    setMetadata: value => calls.push(["metadata", value]), setSystemMode: value => calls.push(["system", value]),
    setStartupError: value => calls.push(["error", value]), toastTimer: { current: 1 }, notify() {}, view: "Downloads", section: "General",
  };
  host.render(() => useAppBootstrap(options)); await settle();
  assert.equal(calls.includes("bootstrap"), false);
  ready.resolve(); await settle(); assert.equal(calls.includes("bootstrap"), true);
  const initial = { settings: { theme: "Suonelo", defaultHome: "explore" }, queue: { revision: 3 }, bookmarks: [1],
    dataFolder: { status: "ready" }, account: { epoch: 9 } };
  boot.resolve(initial); await settle();
  assert.ok(calls.some(value => Array.isArray(value) && value[0] === "channels" && value[1] && value[2] === 9));
  assert.ok(calls.some(value => Array.isArray(value) && value[0] === "view" && value[1] === "Explore"));
  host.unmount(); metadata.resolve(["late"]); await settle();
  assert.equal(listeners.size, 0); assert.ok(calls.includes("stop-channels")); assert.ok(calls.includes("stop-account"));
  assert.equal(calls.some(value => Array.isArray(value) && value[0] === "metadata"), false);
});

test("bootstrap cleanup rejects late startup and folder setup keeps account prompts suppressed", async () => {
  const host = hookHost(), boot = deferred(); let subscribed = 0, applied = 0;
  const { useAppBootstrap } = loadTs("lib/use-app-bootstrap.ts", {
    react: host.react, "./desktop": { desktop: { bootstrap: () => boot.promise }, errorMessage: String },
  }, { matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }), clearTimeout() {} });
  const options = { settings: { initialize: () => { applied += 1; }, flush: async () => {} },
    queue: { acceptQueue() {}, applyBookmarks() {}, subscribeChannels: () => { subscribed += 1; return () => {}; } },
    account: { listenAccountChanges: () => ({ ready: Promise.resolve(), unlisten() {} }), applyBootstrapAccount() {} },
    setDataFolder() {}, setWizardOpen() {}, setFolderFlow() {}, setView() {}, setMetadata() {}, setSystemMode() {}, setStartupError() {},
    toastTimer: { current: undefined }, notify() {}, view: "Downloads", section: "General" };
  const apply = host.render(() => useAppBootstrap(options)); await settle(); host.unmount();
  boot.resolve({}); await settle(); assert.equal(applied, 0); assert.equal(subscribed, 0);
  const received = [];
  options.setWizardOpen = value => received.push(["wizard", value]);
  options.account.applyBootstrapAccount = (_, suppressed) => received.push(["suppressed", suppressed]);
  const second = hookHost();
  const secondModule = loadTs("lib/use-app-bootstrap.ts", { react: second.react, "./desktop": { desktop: {}, errorMessage: String } },
    { matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }), clearTimeout() {} });
  // Keep its startup pending while directly exercising the production setup transition.
  options.account.listenAccountChanges = () => ({ ready: new Promise(() => {}), unlisten() {} });
  const setup = second.render(() => secondModule.useAppBootstrap(options));
  setup({ settings: { theme: "Suonelo" }, queue: {}, bookmarks: [], account: {}, dataFolder: { status: "needs_setup" } }, false, true);
  assert.deepEqual(received, [["wizard", true], ["suppressed", true]]); second.unmount();
  assert.equal(typeof apply, "function");
});

test("close requests coalesce, preserve the prior prompt, and shut down only after confirmed flush", async () => {
  const host = hookHost(), decision = deferred(), calls = [];
  let closeEvent, prompt = { kind: "setup" }, stopped = 0;
  const { useSessionClose } = loadTs("lib/use-session-close.ts", {
    react: host.react,
    "@tauri-apps/api/event": { listen: async (_, fn) => { closeEvent = fn; return () => { stopped += 1; }; } },
    "./preload-diagnostic": { preloadStage() {} },
    "./desktop": { desktop: { requestClose: () => { calls.push("decision"); return decision.promise; },
      shutdownSession: async () => calls.push("shutdown") }, errorMessage: String },
  });
  const request = host.render(() => useSessionClose(async () => calls.push("flush"), () => {},
    value => { prompt = typeof value === "function" ? value(prompt) : value; }));
  closeEvent(); await settle(); const duplicate = request(); await duplicate;
  assert.equal(calls.filter(value => value === "decision").length, 1);
  decision.resolve({ requiresConfirmation: true, activeJobs: 2, queuedJobs: 3 }); await settle();
  assert.equal(prompt.title, "Exit while 2 downloads are active?"); assert.equal(prompt.restore.kind, "setup");
  assert.equal(calls.includes("shutdown"), false);
  await prompt.action(); assert.deepEqual(calls, ["flush", "decision", "flush", "shutdown"]);
  host.unmount(); await settle(); assert.equal(stopped, 1);
});

test("navigation shortcuts respect modals, interactive targets, view scope and validation ownership", () => {
  const host = hookHost(), calls = []; let keydown, options;
  class Element { constructor(interactive) { this.interactive = interactive; } closest() { return this.interactive; } }
  const { useAppNavigation } = loadTs("lib/use-app-navigation.ts", {
    react: host.react, "./platform": { isMac: false },
  }, { Element, window: { addEventListener: (_, fn) => { keydown = fn; }, removeEventListener() {} } });
  options = { hasSettings: true, modalOpen: false, player: { open: true, togglePause: () => calls.push("pause") },
    view: "Downloads", section: "General", addLinkLauncher: { current: { focus: () => calls.push("focus-add") } },
    searchLauncher: { current: { focus: () => calls.push("focus-search") } }, setPrompt: value => calls.push(value.kind),
    setSearchOpen: value => calls.push(["search", value]), validation: null, cancelValidation: () => calls.push("cancel-validation") };
  const render = () => host.render(() => useAppNavigation(options)); render();
  const press = overrides => keydown({ code: "KeyN", key: "n", ctrlKey: true, preventDefault() {}, ...overrides });
  press({}); assert.deepEqual(calls, ["focus-add", "add"]);
  options.modalOpen = true; render(); press({}); assert.equal(calls.length, 2);
  options.modalOpen = false; options.view = "Explore"; render(); press({}); assert.equal(calls.length, 2);
  press({ code: "Space", key: " ", ctrlKey: false, target: new Element(true) }); assert.equal(calls.length, 2);
  press({ code: "Space", key: " ", ctrlKey: false, target: new Element(false) }); assert.equal(calls.at(-1), "pause");
  options.validation = { origin: "settings" }; render(); assert.equal(calls.at(-1), "cancel-validation");
  host.unmount();
});
