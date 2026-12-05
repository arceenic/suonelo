import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";
import ts from "typescript";

const react = { useCallback: fn => fn, useEffect: () => {}, useState: value => [value, () => {}],
  useSyncExternalStore: (_, get) => get(), useMemo: fn => fn(), useRef: current => ({ current }), useId: () => "volume" };
const jsx = (type, props) => ({ type, props });
function load(file, dependencies, expose = "") {
  const source = readFileSync(new URL(`../${file}`, import.meta.url), "utf8");
  const { outputText } = ts.transpileModule(source, { compilerOptions: {
    module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX,
  } });
  const exports = {};
  vm.runInNewContext(`${outputText}
${expose}`, {
    exports, require: name => name === "react" ? react : name === "react/jsx-runtime" ? { jsx, jsxs: jsx, Fragment: "fragment" }
      : dependencies[name] ?? new Proxy({}, { get: (_, key) => key }),
  }, { filename: file, timeout: 1000 });
  return exports;
}
function hook(desktop = {}) {
  return load("lib/use-audio-player.ts", { "./desktop": { desktop, errorMessage: String } },
    "exports.testApi = { applySnapshot, handleEvent, getSnapshot, getPositionMs, initialSnapshot };");
}
const track = id => ({ jobId: 1, fileId: id });
function snapshot(api, overrides = {}) {
  return { ...api.initialSnapshot, revision: 10, generation: 2, commandId: 3, state: "playing",
    track: track(1), positionMs: 100, durationMs: 5000, ...overrides };
}
function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

test("late ticks, track acknowledgements and snapshot publications cannot replace current playback", () => {
  const { testApi: api } = hook();
  const current = snapshot(api);
  api.applySnapshot(current);
  for (const stale of [{ generation: 1 }, { track: track(2) }, { commandId: 2 }]) {
    api.handleEvent({ kind: "tick", data: { ...current, ...stale, positionMs: 900 } });
    assert.equal(api.getPositionMs(), 100);
  }
  api.handleEvent({ kind: "tick", data: { ...current, positionMs: 200 } });
  assert.equal(api.getPositionMs(), 200);
  api.handleEvent({ kind: "tick", data: { ...current, positionMs: 150 } });
  assert.equal(api.getPositionMs(), 200, "late same-generation ticks cannot move progress backward");
  const newer = snapshot(api, { revision: 12, generation: 3, commandId: 4, track: track(2), positionMs: 25 });
  api.applySnapshot(newer);
  api.applySnapshot({ ...current, revision: 13 });
  api.applySnapshot({ ...newer, revision: 13, track: track(1) });
  api.applySnapshot({ ...newer, revision: 11, state: "loading" });
  assert.equal(api.getSnapshot().state, "playing");
  assert.equal(api.getSnapshot().track.fileId, 2);
  assert.equal(api.getPositionMs(), 25);
});

test("live volume coalesces latest values into small acknowledgements and persists final once", async () => {
  const live = deferred(), calls = [];
  let api;
  const module = hook({
    playerSetTransientVolume: value => { calls.push(["transient", value]); return live.promise; },
    playerSetVolume: async (value, persist) => {
      calls.push(["persistent", value, persist]);
      return snapshot(api, { revision: 1, generation: 1, volume: value });
    },
  });
  api = module.testApi;
  api.applySnapshot(snapshot(api));
  const controls = module.useAudioPlayer();
  const completion = controls.setVolume(0.2, false);
  controls.setVolume(0.3, false);
  controls.setVolume(0.4, false);
  controls.setVolume(0.5, true);
  live.resolve({ generation: 1, track: track(9), volume: 0.2, effectiveGain: 0.2, sessionId: 1 });
  await completion;
  assert.deepEqual(calls, [["transient", 0.2], ["persistent", 0.5, true]]);
  assert.equal(api.getSnapshot().volume, 0.5);
  assert.equal(api.getSnapshot().generation, 2);
  assert.equal(api.getSnapshot().track.fileId, 1);
});

test("keyboard and mute actions use the persistent final-volume command", async () => {
  const calls = [];
  let api, revision = 10;
  const module = hook({ playerSetVolume: async (value, persist) => {
    calls.push([value, persist]);
    return snapshot(api, { revision: ++revision, volume: value });
  } });
  api = module.testApi;
  api.applySnapshot(snapshot(api, { volume: 0.35 }));
  const controls = module.useAudioPlayer();
  await controls.toggleMute();
  await controls.toggleMute();
  await controls.setVolume(0.4);
  assert.deepEqual(calls, [[0, true], [0.35, true], [0.4, true]]);
  assert.equal(api.getSnapshot().volume, 0.4);
});

test("late action and seek replies cannot overwrite a newer track", async () => {
  const first = deferred(), second = deferred(), seek = deferred();
  const module = hook({ playerNext: () => first.promise, playerPrevious: () => second.promise,
    playerSeek: () => seek.promise });
  const api = module.testApi;
  api.applySnapshot(snapshot(api));
  const controls = module.useAudioPlayer();
  const oldAction = controls.next(), newAction = controls.previous();
  const newer = snapshot(api, { revision: 12, generation: 4, commandId: 5, track: track(2), positionMs: 25 });
  second.resolve(newer);
  await newAction;
  first.resolve(snapshot(api, { revision: 11, generation: 3, commandId: 4 }));
  assert.equal(await oldAction, null, "superseded replies cannot trigger caller side effects");
  assert.equal(api.getSnapshot().track.fileId, 2);
  const pendingSeek = controls.seek(300);
  api.applySnapshot({ ...newer, revision: 14, generation: 6, commandId: 7, track: track(3), positionMs: 30 });
  seek.resolve({ ...newer, revision: 13, generation: 5, commandId: 6, positionMs: 300 });
  await pendingSeek;
  assert.equal(api.getSnapshot().track.fileId, 3);
  assert.equal(api.getPositionMs(), 30);
});

test("an old seek completion cannot release a newer seek preview guard", async () => {
  const oldSeek = deferred(), newSeek = deferred();
  let requests = 0;
  const module = hook({ playerSeek: () => ++requests === 1 ? oldSeek.promise : newSeek.promise });
  const api = module.testApi;
  api.applySnapshot(snapshot(api));
  const controls = module.useAudioPlayer();
  const older = controls.seek(200), newer = controls.seek(400);
  oldSeek.resolve(snapshot(api, { revision: 11, generation: 3, commandId: 4, positionMs: 200 }));
  await older;
  api.handleEvent({ kind: "tick", data: { ...api.getSnapshot(), positionMs: 150 } });
  assert.equal(api.getPositionMs(), 400);
  newSeek.resolve(snapshot(api, { revision: 12, generation: 4, commandId: 5, positionMs: 400 }));
  await newer;
  assert.equal(api.getPositionMs(), 400);
});

test("unverified exclusive keeps unity gain while source and unknown output are displayed separately", () => {
  const controls = load("components/player-controls.tsx", {});
  const sourceTrack = { bitDepth: 16, sampleRate: 44100, isPreview: false };
  const path = { mode: "exclusive_unverified", pcmBitrateKbps: 1411, bitDepth: 16, sampleRate: 44100, fallbackReason: null,
    session: { id: 1, access: "exclusive", outcome: "unverified", acceptedFormat: null,
      formatEvidence: "unknown", decoderExactCapable: true, unityGain: true, processing: [] } };
  const badge = controls.formatSignalBadge(sourceTrack, path);
  assert.match(badge, /16-bit \/ 44.1 kHz/);
  assert.match(badge, /format unverified/);
  assert.doesNotMatch(badge, /Bit-perfect/);
  const signal = controls.Signal({ track: sourceTrack, signalPath: path });
  const rows = signal.props.children;
  assert.equal(rows[0].props.children[1].props.children, "16-bit / 44.1 kHz");
  assert.equal(rows.find(row => row.props.children[0].props.children === "Output").props.children[1].props.children, "Unknown");
  const tools = controls.PlayerTools({ host: null, devices: [], device: null, bitPerfectRequested: true,
    signalPath: path, volume: 0.35, setVolume: () => {}, toggleMute: () => {}, setOutput: () => {} });
  assert.equal(tools.props.children[1].props.locked, true);
  const missingFormat = { ...path, session: { ...path.session, outcome: "exact", formatEvidence: "observed" } };
  assert.doesNotMatch(controls.formatSignalBadge(sourceTrack, missingFormat), /Bit-perfect/);
  const unproven = { ...path, session: { ...path.session, outcome: "exact", formatEvidence: "observed", decoderExactCapable: false } };
  assert.doesNotMatch(controls.formatSignalBadge(sourceTrack, unproven), /Bit-perfect/);
});
