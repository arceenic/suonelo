import { Channel, invoke } from "@tauri-apps/api/core";

export async function subscribeOwned<T>(domain: "queue" | "bookmarks", receive: (value: T) => void, signal?: AbortSignal) {
  let active = true;
  const channel = new Channel<T>(value => { if (active) receive(value); });
  const cleanCallback = () => {
    if (!active) return;
    active = false;
    channel.onmessage = () => {};
    // Pinned @tauri-apps/api core.js uses this bridge in private cleanupCallback.
    // There is no public Channel.close. Keep this interop in one tested shim;
    // explicit native unsubscribe releases its Channel and eventual end marker.
    const bridge = (window as unknown as { __TAURI_INTERNALS__: { unregisterCallback(id: number): void } }).__TAURI_INTERNALS__;
    bridge.unregisterCallback(channel.id);
  };
  const unsubscribe = (id: number) => {
    void invoke(`unsubscribe_${domain}`, { id }).catch(error => console.warn("Subscription cleanup failed", domain, error));
  };
  const abort = () => { cleanCallback(); unsubscribe(channel.id); };
  signal?.addEventListener("abort", abort, { once: true });
  if (signal?.aborted) { cleanCallback(); signal.removeEventListener("abort", abort); return () => {}; }
  try {
    const id = await invoke<number>(`subscribe_${domain}`, { channel });
    signal?.removeEventListener("abort", abort);
    if (!active) { unsubscribe(id); return () => {}; }
    return () => {
      if (!active) return;
      cleanCallback();
      unsubscribe(id);
    };
  } catch (error) {
    cleanCallback();
    signal?.removeEventListener("abort", abort);
    void invoke(`unsubscribe_${domain}`, { id: channel.id }).catch(() => {});
    throw error;
  }
}
