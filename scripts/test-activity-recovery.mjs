import assert from "node:assert/strict";
import test from "node:test";
import { controlledClock, deferred, loadTs, settle } from "./helpers/frontend-test-runtime.mjs";

function activityFixture() {
  const values = [], reads = [], visibilityCalls = [];
  let hidden = false, event, visibility, listeners = 0;
  const { activityObserver } = loadTs("lib/activity-observer.ts");
  const stop = activityObserver({
    hidden: () => hidden,
    visibility: receive => { visibility = receive; listeners += 1; return () => { listeners -= 1; }; },
    listen: async receive => { event = receive; listeners += 1; return () => { listeners -= 1; }; },
    snapshot: () => { const read = deferred(); reads.push(read); return read.promise; },
    visible: async visible => { visibilityCalls.push(visible); }, failure: error => { throw error; },
  }, value => values.push(value));
  return {
    values, reads, visibilityCalls, stop, listeners: () => listeners,
    event: (phase, cycle) => event({ phase, cycle }),
    hidden(value) { hidden = value; visibility(); },
  };
}

test("initial lifecycle snapshot survives initial publish, newer events beat in-flight reads", async () => {
  const fixture = activityFixture();
  await settle();
  fixture.reads[0].resolve({ cycle: 0, phase: "awake" }); await settle();
  assert.equal(fixture.values.at(-1).active, true);
  fixture.hidden(true); fixture.hidden(false); await settle();
  fixture.event("suspending", 1);
  fixture.reads[1].resolve({ cycle: 0, phase: "awake" }); await settle();
  assert.equal(fixture.values.at(-1).active, false);
  assert.equal(fixture.values.at(-1).cycle, 1);
  fixture.event("resuming", 1); fixture.event("suspended", 1); fixture.event("awake", 1);
  assert.equal(fixture.values.at(-1).active, true, "same-cycle readiness reopens the UI");
  const count = fixture.values.length;
  fixture.event("awake", 1); fixture.event("suspending", 0); fixture.event("resuming", 1);
  assert.equal(fixture.values.length, count, "duplicate and old transitions are inert");
  fixture.stop(); await settle(); assert.equal(fixture.listeners(), 0);
});

test("hidden startup does no refresh, show reconciles before activation, cleanup cancels late registration", async () => {
  const registered = deferred(), snapshot = deferred(), values = [];
  let hidden = true, visibility, handler, stopped = 0;
  const { activityObserver } = loadTs("lib/activity-observer.ts");
  const stop = activityObserver({
    hidden: () => hidden, visibility: fn => { visibility = fn; return () => { stopped += 1; }; },
    listen: fn => { handler = fn; return registered.promise; },
    snapshot: () => snapshot.promise, visible: async () => {}, failure() {},
  }, value => values.push(value));
  handler({ cycle: 0, phase: "awake" });
  registered.resolve(() => { stopped += 1; }); await settle();
  assert.equal(values.at(-1).active, false);
  hidden = false; visibility(); await settle();
  assert.equal(values.at(-1).active, false);
  snapshot.resolve({ cycle: 1, phase: "suspended" }); await settle();
  assert.equal(values.at(-1).active, false);
  stop(); await settle(); assert.equal(stopped, 2);
  const late = deferred(); let lateCleanup = 0;
  const stopLate = activityObserver({ hidden: () => false, visibility: () => () => {},
    listen: () => late.promise, snapshot: async () => ({ cycle: 0, phase: "awake" }),
    visible: async () => {}, failure() {},
  }, () => {});
  stopLate(); late.resolve(() => { lateCleanup += 1; }); await settle();
  assert.equal(lateCleanup, 1);
});

test("a hanging visibility snapshot cannot delay hide admission and older reads cannot reopen it", async () => {
  const fixture = activityFixture(); await settle();
  fixture.hidden(true); await settle();
  assert.deepEqual(fixture.visibilityCalls, [true, false]);
  fixture.hidden(false); await settle();
  assert.equal(fixture.reads.length, 2);
  fixture.event("suspending", 1); fixture.event("suspended", 1);
  fixture.reads[1].resolve({ cycle: 0, phase: "awake" });
  fixture.reads[0].resolve({ cycle: 0, phase: "awake" }); await settle();
  assert.equal(fixture.values.at(-1).active, false);
  fixture.event("resuming", 1); fixture.event("awake", 1);
  assert.equal(fixture.values.filter(value => value.active).length, 1);
  fixture.stop(); await settle(); assert.equal(fixture.listeners(), 0);
});

test("failed lifecycle listener reconnects with bounded deadlines and receives later power events", async () => {
  const clock = controlledClock(), values = [];
  let registrations = 0, snapshots = 0, failures = 0, event, cleaned = 0;
  const { activityObserver } = loadTs("lib/activity-observer.ts", {}, clock.globals);
  const stop = activityObserver({
    hidden: () => false, visibility: () => () => {}, visible: async () => {},
    listen: async receive => {
      registrations += 1;
      if (registrations === 1) throw new Error("registration offline");
      event = receive; return () => { cleaned += 1; };
    },
    snapshot: async () => { snapshots += 1; return { cycle: 0, phase: "awake" }; },
    failure: () => { failures += 1; },
  }, value => values.push(value));
  await settle(); assert.equal(values.at(-1).active, true); assert.equal(failures, 1); assert.equal(clock.count(), 1);
  await clock.advance(499); assert.equal(registrations, 1);
  await clock.advance(1); assert.equal(registrations, 2); assert.equal(snapshots, 2); assert.equal(clock.count(), 0);
  event({ cycle: 1, phase: "suspending" }); assert.equal(values.at(-1).active, false);
  event({ cycle: 1, phase: "awake" }); assert.equal(values.at(-1).active, true);
  await clock.advance(120000); assert.equal(registrations, 2); assert.equal(snapshots, 2);
  stop(); assert.equal(cleaned, 1); assert.equal(clock.count(), 0);
});

test("failed initial lifecycle snapshot retries without visibility and healthy state never polls", async () => {
  const clock = controlledClock(), values = [];
  let snapshots = 0, failures = 0, registrations = 0;
  const { activityObserver } = loadTs("lib/activity-observer.ts", {}, clock.globals);
  const stop = activityObserver({ hidden: () => false, visibility: () => () => {}, visible: async () => {},
    listen: async () => { registrations += 1; return () => {}; },
    snapshot: async () => { if (++snapshots === 1) throw new Error("snapshot offline"); return { cycle: 0, phase: "awake" }; },
    failure: () => { failures += 1; },
  }, value => values.push(value));
  await settle(); assert.equal(values.at(-1).active, false); assert.equal(failures, 1);
  await clock.advance(500); assert.equal(values.at(-1).active, true);
  assert.equal(snapshots, 2); assert.equal(registrations, 1); assert.equal(clock.count(), 0);
  await clock.advance(120000); assert.equal(snapshots, 2);
  stop(); assert.equal(clock.count(), 0);
});

test("essential lifecycle retry backs off, cleanup cancels it, and hidden content stays parked", async () => {
  const clock = controlledClock(), values = [];
  let calls = 0, reads = 0, hidden = false, visibility;
  const { activityObserver } = loadTs("lib/activity-observer.ts", {}, clock.globals);
  const stop = activityObserver({ hidden: () => hidden, visibility: receive => { visibility = receive; return () => {}; },
    visible: async () => {}, listen: async () => { calls += 1; throw new Error("offline"); },
    snapshot: async () => { reads += 1; throw new Error("offline"); }, failure() {},
  }, value => values.push(value));
  await settle(); assert.equal(clock.count(), 2);
  hidden = true; visibility(); await settle(); assert.equal(values.at(-1).active, false);
  assert.equal(clock.count(), 1, "hidden snapshot retries park; essential listener recovery remains bounded");
  await clock.advance(112000); assert.ok(calls >= 7 && calls <= 9); assert.equal(reads, 1);
  stop(); assert.equal(clock.count(), 0);
  const count = calls; await clock.advance(120000); assert.equal(calls, count);
});

test("failed initial visibility admission retries before issuing the lifecycle snapshot", async () => {
  const clock = controlledClock(), values = []; let visibilityCalls = 0, reads = 0;
  const { activityObserver } = loadTs("lib/activity-observer.ts", {}, clock.globals);
  const stop = activityObserver({ hidden: () => false, visibility: () => () => {},
    listen: async () => () => {}, visible: async () => { if (++visibilityCalls === 1) throw new Error("offline"); },
    snapshot: async () => { reads += 1; return { cycle: 0, phase: "awake" }; }, failure() {},
  }, value => values.push(value));
  await settle(); assert.equal(reads, 0); assert.equal(values.at(-1).active, false);
  await clock.advance(500); assert.equal(visibilityCalls, 2); assert.equal(reads, 1);
  assert.equal(values.at(-1).active, true); assert.equal(clock.count(), 0); stop();
});

test("partial subscription failure disposes early and late handles, retry recovers and stops fallback", async () => {
  const clock = controlledClock(), late = deferred(), calls = [], disposals = [];
  let attempt = 0, warnings = 0, refreshes = 0;
  const { subscriptionRecovery, subscriptionDiagnostics } = loadTs("lib/subscription-recovery.ts", {}, clock.globals);
  const recovery = subscriptionRecovery({
    connect: [
      async () => { const id = ++attempt; calls.push(id); return () => disposals.push(id); },
      () => attempt === 1 ? Promise.reject(new Error("offline")) : attempt === 2 ? late.promise : Promise.resolve(() => disposals.push("bookmark")),
    ],
    refresh: async accept => { if (accept()) refreshes += 1; }, failure: () => { warnings += 1; },
  });
  recovery.update(true); await settle();
  assert.deepEqual(disposals, [1]); assert.equal(warnings, 1); assert.equal(refreshes, 1);
  await clock.advance(500);
  assert.equal(calls.length, 2);
  await clock.advance(1000);
  assert.equal(subscriptionDiagnostics.fallbackRequests, 2);
  assert.equal(refreshes, 2);
  late.resolve(() => disposals.push("late")); await settle();
  assert.equal(clock.count(), 0, "successful subscriptions cancel fallback immediately");
  await clock.advance(120000); assert.equal(refreshes, 2, "recovery does not fetch a duplicate snapshot");
  recovery.update(false); assert.deepEqual(disposals, [1, 2, "late"]);
  recovery.dispose(); assert.equal(clock.count(), 0);
});

test("park invalidates old fallback and async subscriptions; wake takes one fresh snapshot", async () => {
  const clock = controlledClock(), pending = deferred(), snapshots = [], leases = [];
  let connects = 0, cleaned = 0, writes = 0;
  const { subscriptionRecovery } = loadTs("lib/subscription-recovery.ts", {}, clock.globals);
  const recovery = subscriptionRecovery({
    connect: [async accept => {
      leases.push(accept); connects += 1;
      if (connects === 1) throw new Error("offline");
      if (connects === 2) return pending.promise;
      return () => { cleaned += 1; };
    }],
    refresh: accept => { const value = deferred(); snapshots.push({ value, accept }); return value.promise.then(() => { if (accept()) writes += 1; }); },
    failure() {},
  });
  recovery.update(true); await settle(); snapshots[0].value.resolve(); await settle();
  await clock.advance(1500);
  assert.equal(snapshots.length, 2);
  recovery.update(false); assert.equal(clock.count(), 0);
  assert.equal(leases[1](), false);
  snapshots[1].value.resolve(); pending.resolve(() => { cleaned += 1; }); await settle();
  assert.equal(writes, 1); assert.equal(cleaned, 1);
  await clock.advance(90000); assert.equal(connects, 2);
  recovery.update(true); recovery.update(true); await settle();
  assert.equal(snapshots.length, 3); snapshots[2].value.resolve(); await settle();
  assert.equal(writes, 2); assert.equal(clock.count(), 0);
  recovery.dispose(); assert.equal(cleaned, 2);
});

test("late success after a sibling failure cannot leak a subscription and retries cap their frequency", async () => {
  const clock = controlledClock(), late = deferred(); let cleaned = 0, calls = 0;
  const { subscriptionRecovery } = loadTs("lib/subscription-recovery.ts", {}, clock.globals);
  const recovery = subscriptionRecovery({
    connect: [() => ++calls === 1 ? late.promise : Promise.resolve(() => {}), async () => { throw new Error("offline"); }],
    refresh: async () => {}, failure() {},
  });
  recovery.update(true); await settle();
  late.resolve(() => { cleaned += 1; }); await settle(); assert.equal(cleaned, 1);
  await clock.advance(112000);
  assert.ok(calls >= 7 && calls <= 9, `retry backoff bounded calls to ${calls}`);
  recovery.update(false); assert.equal(clock.count(), 0);
  const count = calls; await clock.advance(120000); assert.equal(calls, count);
  recovery.dispose();
});
