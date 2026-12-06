import type { ApplicationLifecycle } from "./ipc-types";

export type ApplicationActivity = { active: boolean; cycle: number; revision: number };
type Environment = {
  hidden: () => boolean;
  visibility: (receive: () => void) => () => void;
  listen: (receive: (value: ApplicationLifecycle) => void) => Promise<() => void>;
  snapshot: () => Promise<ApplicationLifecycle>;
  visible: (visible: boolean) => Promise<unknown>;
  failure: (error: unknown) => void;
};
const order = { suspending: 0, suspended: 1, resuming: 2, awake: 3 };
const retryDelays = [500, 1500, 5000, 15000, 30000];

function failureRetry() {
  let timer: ReturnType<typeof setTimeout> | undefined, attempt = 0;
  return {
    reset() { clearTimeout(timer); timer = undefined; attempt = 0; },
    schedule(retry: () => void) {
      if (timer !== undefined) return;
      const delay = retryDelays[Math.min(attempt++, retryDelays.length - 1)];
      timer = setTimeout(() => { timer = undefined; retry(); }, delay);
    },
  };
}

/** Subscribe before reading; only a newer cycle/phase can advance lifecycle. */
export function activityObserver(environment: Environment, receive: (value: ApplicationActivity) => void) {
  let alive = true, eventRevision = 0, revision = 0;
  let lifecycle: ApplicationLifecycle | undefined;
  let published: ApplicationActivity | undefined;
  let visibilityRevision = 0, visibleReady = false;
  let listenerVersion = 0, initialized = false;
  let stopListener: (() => void) | undefined;
  const listenerRetry = failureRetry(), controlRetry = failureRetry();
  const publish = () => {
    const active = visibleReady && !environment.hidden() && lifecycle?.phase === "awake";
    const cycle = lifecycle?.cycle ?? 0;
    if (!alive || (published?.active === active && published.cycle === cycle)) return;
    published = { active, cycle, revision: ++revision };
    receive(published);
  };
  const accept = (value: ApplicationLifecycle) => {
    if (!alive || (lifecycle && (value.cycle < lifecycle.cycle ||
      (value.cycle === lifecycle.cycle && order[value.phase] < order[lifecycle.phase])))) return;
    lifecycle = value;
    publish();
  };
  const read = async (visibilityTicket: number) => {
    const ticket = eventRevision;
    try {
      const value = await environment.snapshot();
      if (!alive || visibilityTicket !== visibilityRevision) return;
      if (ticket === eventRevision) accept(value);
      controlRetry.reset(); visibleReady = true; publish();
    } catch (error) {
      if (!alive || visibilityTicket !== visibilityRevision) return;
      environment.failure(error);
      if (!environment.hidden()) controlRetry.schedule(() => { void read(visibilityTicket); });
    }
  };
  // Serialize visibility commands: a delayed hide must never override a later show.
  let visibilityCommand = Promise.resolve(true);
  const syncVisibility = (initial = false, recovering = false) => {
    if (!recovering) controlRetry.reset();
    const ticket = ++visibilityRevision, visible = !environment.hidden();
    visibleReady = false;
    publish();
    visibilityCommand = visibilityCommand.then(async () => {
      if (!alive || ticket !== visibilityRevision) return false;
      await environment.visible(visible);
      return true;
    }).catch(error => {
      if (alive && ticket === visibilityRevision) {
        environment.failure(error);
        controlRetry.schedule(() => syncVisibility(initial, true));
      }
      return false;
    });
    // Snapshot latency must not hold a later hide/cancellation command hostage.
    void visibilityCommand.then(async applied => {
      if (applied && alive && ticket === visibilityRevision && (visible || initial)) {
        await read(ticket);
      }
    });
  };
  const register = async () => {
    const ticket = ++listenerVersion;
    try {
      const dispose = await environment.listen(value => {
        if (!alive || ticket !== listenerVersion) return;
        eventRevision += 1; accept(value);
      });
      if (!alive || ticket !== listenerVersion) { dispose(); return; }
      stopListener = dispose; listenerRetry.reset(); initialized = true;
      syncVisibility(true);
    } catch (error) {
      if (!alive || ticket !== listenerVersion) return;
      listenerVersion += 1;
      environment.failure(error);
      listenerRetry.schedule(() => { void register(); });
      if (!initialized) { initialized = true; syncVisibility(true); }
    }
  };
  const stopVisibility = environment.visibility(() => syncVisibility());
  void register();
  publish();
  return () => {
    alive = false;
    listenerVersion += 1;
    listenerRetry.reset(); controlRetry.reset();
    stopVisibility(); stopListener?.();
  };
}
