import type { ExploreCategory, ExploreFeed } from "./desktop";

export const canonicalExploreGenres = (genres: number[]) => [...new Set(genres)].sort((a, b) => a - b);
export const exploreGenreKey = (genres: number[]) => canonicalExploreGenres(genres).join(",");
const key = (epoch: number, category: ExploreCategory, genres: number[]) => `${epoch}:${category}:${exploreGenreKey(genres)}`;

/** Only one first page per category, at most five; further pages remain native/disk-owned. */
export class ExploreFeedCache {
  private pages = new Map<string, { feed: ExploreFeed; at: number }>();
  get(epoch: number, category: ExploreCategory, genres: number[]) {
    return this.pages.get(key(epoch, category, genres));
  }
  put(epoch: number, feed: ExploreFeed, at = Date.now()) {
    for (const [id, entry] of this.pages) if (entry.feed.category === feed.category) this.pages.delete(id);
    this.pages.set(key(epoch, feed.category, feed.genres), { feed, at });
    while (this.pages.size > 5) this.pages.delete(this.pages.keys().next().value!);
  }
  retainCategory(category: ExploreCategory) {
    for (const [id, entry] of this.pages) if (entry.feed.category !== category) this.pages.delete(id);
  }
  clear() { this.pages.clear(); }
}
