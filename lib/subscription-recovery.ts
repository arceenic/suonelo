type Dispose = () => void;
type Accept = () => boolean;
type Options = {
  connect: ((accept: Accept, signal: AbortSignal) => Promise<Dispose>)[];
  refresh: (accept: Accept) => Promise<unknown>;
  failure: (error: unknown) => void;
};
export const subscriptionDiagnostics = { failures: 0, fallbackRequests: 0, reconnects: 0 };
const delays = [500, 1500, 5000, 15000, 30000];

/** Each activation owns its async completions, native handles and retry deadlines. */
export function subscriptionRecovery(options: Options) {
  let generation = 0, active = false, disposed = false, connected = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let fallback: ReturnType<typeof setTimeout> | undefined;
  let refreshing: object | undefined;
  let attemptController: AbortController | undefined;
  let fallbackDelay = 1500;
  const handles = new Set<Dispose>();
  const valid = (ticket: number) => !disposed && active && ticket === generation;
  const clear = () => {
    clearTimeout(retry); clearTimeout(fallback);
    retry = undefined; fallback = undefined;
    attemptController?.abort(); attemptController = undefined;
    for (const dispose of handles) dispose();
    handles.clear();
    refreshing = undefined;
    connected = false;
  };
  const refresh = async (ticket: number, counted = false) => {
    const accept = () => valid(ticket) && (!counted || !connected);
    if (refreshing || !accept()) return;
    const request = {};
    refreshing = request;
    if (counted) subscriptionDiagnostics.fallbackRequests += options.connect.length;
    try { await options.refresh(accept); }
    catch (error) { if (accept()) console.warn("Live snapshot refresh failed", error); }
    finally { if (refreshing === request) refreshing = undefined; }
  };
  const poll = (ticket: number) => {
    if (fallback || !valid(ticket) || connected) return;
    fallback = setTimeout(async () => {
      fallback = undefined;
      await refresh(ticket, true);
      if (valid(ticket) && !connected) poll(ticket);
    }, fallbackDelay);
  };
  const connect = async (ticket: number, attempt: number) => {
    let failed = false;
    const controller = new AbortController();
    attemptController = controller;
    const acquired = new Set<Dispose>();
    const accept = () => valid(ticket) && !failed;
    try {
      await Promise.all(options.connect.map(async register => {
        const dispose = await register(accept, controller.signal);
        if (!accept()) { dispose(); return; }
        acquired.add(dispose); handles.add(dispose);
      }));
      if (!accept()) return;
      connected = true;
      clearTimeout(fallback); fallback = undefined;
      subscriptionDiagnostics.reconnects += 1;
    } catch (error) {
      failed = true;
      controller.abort();
      for (const dispose of acquired) { handles.delete(dispose); dispose(); }
      if (!valid(ticket)) return;
      subscriptionDiagnostics.failures += 1;
      console.warn("Live subscription failed", { attempt, error });
      if (attempt === 0) options.failure(error);
      const delay = delays[Math.min(attempt, delays.length - 1)];
      fallbackDelay = Math.max(1500, delay);
      retry = setTimeout(() => { retry = undefined; void connect(ticket, attempt + 1); }, delay);
      poll(ticket);
    }
  };
  const activate = () => {
    generation += 1;
    clear();
    if (active) { void refresh(generation); void connect(generation, 0); }
  };
  return {
    update(next: boolean) { if (!disposed && next !== active) { active = next; activate(); } },
    restart() { if (!disposed) activate(); },
    dispose() { disposed = true; active = false; generation += 1; clear(); },
  };
}
