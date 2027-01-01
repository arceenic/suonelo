import { subscribeOwned } from "./desktop-subscription";
import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  Account, ApplicationLifecycle, AudioDeviceDto, AuthPhase, Bookmark, BookmarkScope, BookmarkSnapshot, Bootstrap,
  CloseDecision, ConnectionLimit, Credentials, DataFolderMode, DebugLogExportCountDto, DebugLogExportFilter,
  DebugLogExportResultDto, DebugLogStatusDto, Destination, ExploreCategory,
  ExploreArtwork, ExploreDetail, ExploreDetailRequest, ExploreFeed, ExploreFeedRequest, ExploreItemKind,
  ExploreSubmissionReport, ExploreSubmissionRequest, LargePlan, LinkFileInspection, LyricsPreview,
  MetadataField, PlayerEvent, PlayerGainAck, PlayerSnapshot, QueueEvent, QueueSnapshot, RecentSearch, SearchDetail,
  SearchGenre, SearchId, SearchQuery, SearchReview, SearchSnapshot, SearchSubmission,
  SearchSubmissionReport, SearchSuggestion, Settings, SettingsPatch, SubmissionReport,
  ValidationResult,
} from "./ipc-types";

export type * from "./ipc-types";

export const desktop = {
  // Application lifecycle & data folder
  lifecycleSnapshot: () => invoke<ApplicationLifecycle>("lifecycle_snapshot"),
  applicationVisibility: (visible: boolean) => invoke<void>("application_visibility", { visible }),
  bootstrap: () => invoke<Bootstrap>("bootstrap"),
  selectInitialDataFolder: (mode: DataFolderMode, customPath?: string) =>
    invoke<Bootstrap>("select_initial_data_folder", { mode, customPath }),
  retryDataFolder: () => invoke<Bootstrap>("retry_data_folder"),
  relocateDataFolder: (mode: DataFolderMode, customPath?: string) =>
    invoke<Bootstrap>("relocate_data_folder", { mode, customPath }),
  requestClose: () => invoke<CloseDecision>("request_close"),
  shutdownSession: () => invoke<void>("shutdown_session"),
  openAboutLink: (link: "project" | "qobuz-privacy") => invoke<void>("open_about_link", { link }),

  // Queue & downloads
  queueSnapshot: () => invoke<QueueSnapshot>("queue_snapshot"),
  setQueuePaused: (paused: boolean) => invoke<QueueSnapshot>("set_queue_paused", { paused }),
  subscribeQueue: (receive: (event: QueueEvent) => void, signal?: AbortSignal) => subscribeOwned("queue", receive, signal),
  submitLinks: (text: string, destination: Destination, qualityOverride?: number) =>
    invoke<SubmissionReport>("submit_links", { text, destination, qualityOverride }),
  inspectLinkFile: (path: string) => invoke<LinkFileInspection>("inspect_link_file", { path }),
  submitImportedLinks: (text: string, destination: Destination, qualityOverride?: number) =>
    invoke<SubmissionReport>("submit_imported_links", { text, destination, qualityOverride }),
  retryJob: (jobId: number) => invoke<void>("retry_job", { jobId }),
  retryFile: (jobId: number, fileId: number) => invoke<void>("retry_file", { jobId, fileId }),
  retryTrackLyrics: (jobId: number, fileId: number) =>
    invoke<void>("retry_track_lyrics", { jobId, fileId }),
  readTrackLyrics: (jobId: number, fileId: number) =>
    invoke<LyricsPreview>("read_track_lyrics", { jobId, fileId }),
  replaceSearchAudio: (jobId: number, fileId: number, token: string) =>
    invoke<void>("replace_search_audio", { jobId, fileId, token }),
  releaseFolderStatus: (jobId: number) =>
    invoke<{ available: boolean; reason: string | null }>("release_folder_status", { jobId }),
  openContainingFolder: (jobId: number, fileId: number) =>
    invoke<void>("open_containing_folder", { jobId, fileId }),
  openReleaseFolder: (jobId: number) => invoke<void>("open_release_folder", { jobId }),
  downloadAgain: (jobId: number) => invoke<void>("download_again", { jobId }),
  cancelJob: (jobId: number) => invoke<void>("cancel_job", { jobId }),
  removeJob: (jobId: number) => invoke<void>("remove_job", { jobId }),
  clearDownloads: () => invoke<{ removed: number; protected: number }>("clear_downloads"),
  applySettingsToPending: (ids: number[]) => invoke<void>("apply_settings_to_pending", { ids }),
  decideLargeSubmission: (plan: LargePlan, decision: boolean) =>
    invoke<void>("decide_large_submission", { id: plan.id, planRevision: plan.planRevision, decision }),
  retryConnection: () => invoke<void>("retry_connection"),

  // Bookmarks
  subscribeBookmarks: (receive: (snapshot: BookmarkSnapshot) => void, signal?: AbortSignal) => subscribeOwned("bookmarks", receive, signal),
  listBookmarks: () => invoke<Bookmark[]>("list_bookmarks"),
  downloadBookmarks: (scope: BookmarkScope) => invoke<SubmissionReport>("download_bookmarks", { scope }),
  retryBookmark: (id: number) => invoke<void>("retry_bookmark", { id }),
  removeBookmarks: (ids: number[]) => invoke<void>("remove_bookmarks", { ids }),

  // Catalog search
  searchGenres: () => invoke<SearchGenre[]>("search_genres"),
  search: (request: SearchQuery) => invoke<SearchSnapshot>("search_query", { request }),
  cancelSearch: (sequence: number) => invoke<void>("search_cancel", { sequence }),
  searchDetail: (request: { sequence: number; generation: number; key: SearchId; cursor?: string | null; retry?: boolean }) =>
    invoke<SearchDetail>("search_detail", { request: { retry: false, ...request } }),
  searchArtwork: (generation: number, key: SearchId) => invoke<string | null>("search_artwork", { generation, key }),
  prepareSearch: (request: SearchSubmission) => invoke<SearchReview>("prepare_search_submission", { request }),
  commitSearch: (token: string) => invoke<SearchSubmissionReport>("commit_search_submission", { token }),
  clearSearchHistory: () => invoke<string>("clear_search_history"),
  listRecentSearches: () => invoke<RecentSearch[]>("list_recent_searches"),
  recordRecentSearch: (query: string) => invoke<void>("record_recent_search", { query }),
  removeRecentSearch: (query: string) => invoke<void>("remove_recent_search", { query }),
  clearRecentSearches: () => invoke<void>("clear_recent_searches"),
  searchSuggest: (sequence: number, query: string) =>
    invoke<SearchSuggestion[]>("search_suggest", { sequence, query }),
  cancelSearchSuggest: (sequence: number) => invoke<void>("search_suggest_cancel", { sequence }),

  // Explore catalog
  exploreFeed: (request: ExploreFeedRequest) => invoke<ExploreFeed>("explore_feed", { request }),
  exploreEmptyCategories: (genres?: number[]) =>
    invoke<ExploreCategory[]>("explore_empty_categories", { genres }),
  exploreCloseDetail: (sequence: number, epoch: number) => invoke<void>("explore_close_detail", { sequence, epoch }),
  exploreDetail: (request: ExploreDetailRequest) => invoke<ExploreDetail>("explore_detail", { request }),
  exploreArtwork: (kind: ExploreItemKind, id: string, hires = false) =>
    invoke<ExploreArtwork | null>("explore_artwork", { kind, id, hires }),
  explorePinArtwork: (category: ExploreCategory, ids: string[]) =>
    invoke<void>("explore_pin_artwork", { request: { category, ids } }),
  exploreSubmit: (request: ExploreSubmissionRequest) =>
    invoke<ExploreSubmissionReport>("explore_submit", { request }),

  // Settings & metadata
  clearBookmarks: () => invoke<void>("clear_bookmarks"),
  readSettings: () => invoke<Settings>("read_settings"),
  patchSettings: (expectedRevision: number, patch: SettingsPatch) =>
    invoke<Settings>("patch_settings", { expectedRevision, patch }),
  saveConnectionLimit: (expectedRevision: number, limit: ConnectionLimit) =>
    invoke<{ settings: Settings; queue: QueueSnapshot }>("save_connection_limit", { expectedRevision, limit }),
  migrateTheme: (expectedRevision: number, legacyDark: boolean) =>
    invoke<Settings>("migrate_theme", { expectedRevision, legacyDark }),
  resetSettings: (expectedRevision: number) => invoke<Settings>("reset_settings", { expectedRevision }),
  debugLogStatus: () => invoke<DebugLogStatusDto>("debug_log_status"),
  countDebugLogExport: (filter: DebugLogExportFilter) =>
    invoke<DebugLogExportCountDto>("debug_log_count_export", { filter }),
  exportDebugLogs: (filter: DebugLogExportFilter, destinationPath: string) =>
    invoke<DebugLogExportResultDto>("debug_log_export", { filter, destinationPath }),
  clearDebugLogs: () => invoke<DebugLogStatusDto>("debug_log_clear"),
  metadataCatalog: () => invoke<MetadataField[]>("metadata_catalog"),
  previewOutput: (folder: string, filename: string, quality: number, safeMode?: boolean) =>
    invoke<{ path: string }>("preview_output", { template: { folder, filename }, quality, safeMode }),

  // Account & keyring
  removeCredentials: () => invoke<Account>("reset_vault", { confirmation: true }),
  retryVaultAccess: () => invoke<Account>("retry_vault_access"),
  validateCredentials: (attempt: string, input?: Credentials, receive?: (phase: AuthPhase) => void) =>
    invoke<ValidationResult>("validate_credentials", { attempt, input, phase: new Channel(receive ?? (() => {})) }),
  startEmailSignIn: (attempt: string, receive: (phase: AuthPhase) => void) =>
    invoke<ValidationResult>("start_email_sign_in", { attempt, phase: new Channel(receive) }),
  focusEmailSignIn: () => invoke<void>("focus_email_sign_in"),
  confirmAccountValidation: (attempt: string) => invoke<Account>("confirm_account_validation", { attempt }),
  cancelAccountValidation: (attempt: string) => invoke<void>("cancel_account_validation", { attempt }),

  // Local audio player
  playerSnapshot: () => invoke<PlayerSnapshot>("player_snapshot"),
  playerListDevices: () => invoke<AudioDeviceDto[]>("player_list_devices"),
  playerPlayReleaseTrack: (jobId: number, fileId: number) =>
    invoke<PlayerSnapshot>("player_play_release_track", { jobId, fileId }),
  playerTogglePause: () => invoke<PlayerSnapshot>("player_toggle_pause"),
  playerSeek: (positionMs: number) => invoke<PlayerSnapshot>("player_seek", { positionMs }),
  playerNext: () => invoke<PlayerSnapshot>("player_next"),
  playerPrevious: () => invoke<PlayerSnapshot>("player_previous"),
  playerStop: () => invoke<PlayerSnapshot>("player_stop"),
  playerSetTransientVolume: (volume: number) => invoke<PlayerGainAck>("player_set_transient_volume", { volume }),
  playerSetVolume: (volume: number, persist = true) =>
    invoke<PlayerSnapshot>("player_set_volume", { volume, persist }),
  playerTrackArtwork: (jobId: number, fileId: number) =>
    invoke<string | null>("player_track_artwork", { jobId, fileId }),
  playerSetOutput: (device: string | null, bitPerfect: boolean) =>
    invoke<PlayerSnapshot>("player_set_output", { device, bitPerfect }),
  subscribePlayer: (receive: (event: PlayerEvent) => void) =>
    invoke<PlayerSnapshot>("subscribe_player", { channel: new Channel(receive) }),
};

export function automaticSetupFailure(code?: string | null): boolean {
  return code === "credential_discovery" || code === "invalid_app_id" || code === "account_rejected";
}

export function errorCode(error: unknown): string | undefined {
  if (typeof error === "object" && error !== null && "code" in error && typeof error.code === "string") return error.code;
}

export function errorMessage(error: unknown): string {
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && "message" in error && typeof error.message === "string") {
    return error.message;
  }
  return "The desktop operation could not be completed.";
}
