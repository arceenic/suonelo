type VisibilityCallback = (visible: boolean) => void;

class SharedIntersection {
  private observer: IntersectionObserver | null = null;
  private readonly callbacks = new Map<Element, VisibilityCallback>();
  constructor(private readonly rootMargin: string) {}

  observe(element: Element, callback: VisibilityCallback): () => void {
    this.callbacks.set(element, callback);
    if (!this.observer && typeof IntersectionObserver !== "undefined") {
      this.observer = new IntersectionObserver(entries => {
        for (const entry of entries) {
          this.callbacks.get(entry.target)?.(entry.isIntersecting);
        }
      }, { rootMargin: this.rootMargin });
    }
    this.observer?.observe(element);
    return () => {
      this.callbacks.delete(element);
      this.observer?.unobserve(element);
      if (this.callbacks.size === 0 && this.observer) {
        this.observer.disconnect();
        this.observer = null;
      }
    };
  }
}

export const nearArtworkObserver = new SharedIntersection("160px");
export const mountedArtworkObserver = new SharedIntersection("640px");
