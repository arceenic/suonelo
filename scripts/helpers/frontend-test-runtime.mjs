import { readFileSync } from "node:fs";
import vm from "node:vm";
import ts from "typescript";

export function loadTs(file, dependencies = {}, globals = {}, expose = "") {
  const source = readFileSync(new URL(`../../src/frontend/${file}`, import.meta.url), "utf8");
  const { outputText } = ts.transpileModule(source, { compilerOptions: {
    module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022,
  } });
  const exports = {};
  vm.runInNewContext(`${outputText}\n${expose}`, {
    exports, require: name => {
      if (!(name in dependencies)) throw new Error(`Missing test dependency ${name} for ${file}`);
      return dependencies[name];
    }, console: { warn() {} }, AbortController, setTimeout, clearTimeout, ...globals,
  }, { filename: file, timeout: 1000 });
  return exports;
}
export function deferred() {
  let resolve, reject;
  const promise = new Promise((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}
export async function settle() { for (let i = 0; i < 24; i += 1) await Promise.resolve(); }

export function controlledClock() {
  let now = 0, nextId = 0;
  const timers = new Map();
  return {
    globals: {
      setTimeout: (fn, delay) => { const id = ++nextId; timers.set(id, { at: now + delay, fn }); return id; },
      clearTimeout: id => timers.delete(id),
    },
    count: () => timers.size,
    async advance(ms) {
      const end = now + ms;
      for (;;) {
        const next = [...timers].filter(([, value]) => value.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
        if (!next) break;
        now = next[1].at; timers.delete(next[0]); next[1].fn(); await settle();
      }
      now = end; await settle();
    },
  };
}

/** Minimal effect/state host: real production hooks run, promises and cleanup remain observable. */
export function hookHost() {
  const slots = [], effects = [];
  let cursor = 0, pending = [];
  const same = (a, b) => a && b && a.length === b.length && a.every((value, i) => Object.is(value, b[i]));
  const memo = (fn, deps) => {
    const i = cursor++, prior = slots[i];
    if (!prior || !same(prior.deps, deps)) slots[i] = { deps, value: fn() };
    return slots[i].value;
  };
  const effect = (fn, deps) => {
    const i = cursor++, prior = effects[i];
    if (!prior || !same(prior.deps, deps)) pending.push(() => {
      prior?.cleanup?.(); effects[i] = { deps, cleanup: fn() };
    });
  };
  const react = {
    useCallback: (fn, deps) => memo(() => fn, deps), useMemo: memo,
    useRef: value => { const i = cursor++; return slots[i] ??= { current: value }; },
    useState: value => {
      const i = cursor++;
      if (!(i in slots)) slots[i] = typeof value === "function" ? value() : value;
      return [slots[i], next => { slots[i] = typeof next === "function" ? next(slots[i]) : next; }];
    },
    useEffect: effect, useLayoutEffect: effect,
    useSyncExternalStore: (_, get) => get(),
  };
  return {
    react,
    render(fn) { cursor = 0; const result = fn(); const jobs = pending; pending = []; jobs.forEach(run => run()); return result; },
    unmount() { effects.forEach(value => value?.cleanup?.()); },
  };
}
