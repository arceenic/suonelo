export type Mode = "system" | "light" | "dark";
export type ApplicationLifecycle = { cycle: number; phase: "awake" | "suspending" | "suspended" | "resuming" };
export type DownloadMode = "sequential" | "concurrent";
export type DefaultHome = "downloads" | "explore";
export type DataFolderMode = "appdata" | "custom" | "legacy_portable";
export type DataFolderStatus = "ready" | "needs_setup" | "offline";
export type ConnectionLimit = "auto" | "unlimited" | 1 | 2 | 4 | 8 | 16 | 32;
export type Theme = "Suonelo" | "Vercel" | "Spotify" | "Material Design" | "Claymorphism" | "Violet";
export type DebugLogVerbosity = "minimal" | "standard" | "verbose";
export type DateRangePreset = "all_time" | "last24_hours" | "last7_days" | "last30_days" | "custom";

export interface DebugLogExportFilter {
  preset: DateRangePreset;
  startTsMs: number | null;
  endTsMs: number | null;
  includeInfo: boolean;
  includeWarning: boolean;
  includeError: boolean;
}

export interface DebugLogStatusDto {
  hasEntries: boolean;
  entryCount: number;
  masterBytes: number;
  backupCount: number;
  lastWriteError: string | null;
}

export interface DebugLogExportCountDto {
  matchingCount: number;
  totalCount: number;
  skippedCorruptLines: number;
}

export interface DebugLogExportResultDto {
  exportedCount: number;
  bytesWritten: number;
  path: string;
}

export interface DataFolderInfo {
  status: DataFolderStatus;
  mode: DataFolderMode | null;
  path: string;
  defaultAppDataPath: string;
  isRemote: boolean;
  reason?: string;
}

export interface CloseDecision {
  requiresConfirmation: boolean;
  activeJobs: number;
  queuedJobs: number;
  activeTransfers: number;
}

export interface Settings {
  revision: number;
  quality: number;
  intervalSeconds: number;
  maxConnections: ConnectionLimit;
  downloadMode: DownloadMode;
  limitedToAlbumReleases: boolean;
  allowFallback: boolean;
  bookletOnly: boolean;
  createPlaylist: boolean;
  smartDiscography: boolean;
  safeMode: boolean;
  folderTemplate: string;
  filenameTemplate: string;
  lyricsMode: "off" | "embed" | "external";
  artwork: "original" | "1200" | "600" | "300";
  downloadCoverArt: boolean;
  embedCoverArt: boolean;
  coverFilename: string;
  tags: Record<string, boolean>;
  outputPath: string;
  appearance: Mode;
  theme: Theme | null;
  lightTheme?: Theme | null;
  darkTheme?: Theme | null;
  outputMissing: boolean;
  defaultHome: DefaultHome;
  confirmExitOnPending: boolean;
  prefetchExplore: boolean;
  debugLoggingEnabled: boolean;
  debugLoggingVerbosity: DebugLogVerbosity;
  audioOutputDevice: string | null;
  audioOutputDeviceName?: string | null;
  bitPerfectMode: boolean;
  playerVolume: number;
}

export type SettingsPatch = Partial<Omit<Settings, "revision" | "outputMissing" | "lightTheme" | "darkTheme" | "theme">> & { theme?: Theme };
export type FileStatus = "queued" | "downloading" | "retrying" | "completed" | "failed" | "cancelled" | "unavailable";
export type FilePhase = "queued" | "connecting" | "transferring" | "processing" | "retrying" | "completed" | "failed" | "cancelled" | "unavailable";

export type TrackLyricsState = "pending" | "ready" | "failed" | "unavailable";
export type LyricsSource = "qobuz" | "lrclib";

export interface TrackLyrics {
  state: TrackLyricsState;
  fileId?: number | null;
  path?: string | null;
  source?: LyricsSource | null;
  timed?: boolean | null;
  reason?: string | null;
}

export interface LyricsLine {
  startMs: number | null;
  text: string;
}

export interface LyricsPreview {
  trackId: string;
  title: string;
  artist: string;
  timed: boolean;
  lines: LyricsLine[];
}

export interface FileItem {
  id: number;
  kind: "audio" | "artwork" | "booklet" | "lyrics" | "playlist";
  title: string;
  album?: string | null;
  edition?: string | null;
  disc?: number | null;
  status: FileStatus;
  generation: number;
  attempt: number;
  progress: number | null;
  phase: FilePhase;
  receivedBytes: number;
  totalBytes: number | null;
  finalSizeBytes: number | null;
  quality?: string | null;
  path?: string | null;
  reason?: string | null;
  conflictPath?: string | null;
  replacementToken?: string | null;
  reused?: boolean;
  independentRetry?: boolean;
  lyrics?: TrackLyrics | null;
}

export interface Job {
  id: number;
  url: string;
  title: string;
  subtitle: string;
  status: FileStatus | "incomplete";
  mode?: "audio" | "booklet";
  generation: number;
  progress: number | null;
  clearable: boolean;
  thumbnail?: string | null;
  resourceKind?: string;
  driveBlocked?: boolean;
  canRetry?: boolean;
  reason?: string | null;
  files: FileItem[];
}

export interface LargePlan {
  id: number;
  planRevision: number;
  trackCount: number;
  unit?: "tracks" | "pdfs";
}

export interface QueueSnapshot {
  revision: number;
  jobs: Job[];
  confirmations: LargePlan[];
  canClear: boolean;
  protectedCount: number;
  bytesPerSecond: number;
  effectiveMode: DownloadMode;
  requestedMode: DownloadMode;
  liveLimit: ConnectionLimit | null;
  paused: boolean;
  canPause: boolean;
  recovery?: {
    cooldownSeconds?: number | null;
    retryConnection?: boolean;
    workerCap?: number | null;
  };
}

export interface QueueProgress {
  revision: number;
  jobId: number;
  fileId: number;
  generation: number;
  attempt: number;
  progress: number | null;
  phase: FilePhase;
  receivedBytes: number;
  totalBytes: number | null;
  finalSizeBytes: number | null;
  jobProgress: number | null;
}

export interface QueueSpeed { revision: number; bytesPerSecond: number }
export type QueueEvent = QueueSnapshot | QueueProgress | QueueSpeed;

export interface Bookmark {
  id: number;
  url: string;
  title: string;
  albumArtist?: string | null;
  albumName?: string | null;
  bitDepth?: number | null;
  samplingRate?: number | null;
  reason?: string | null;
  thumbnail?: string | null;
  resourceKind?: string;
}

export interface BookmarkSnapshot {
  revision: number;
  bookmarks: Bookmark[];
}

export interface Account {
  state: "missing" | "validating" | "unvalidated" | "ready" | "rejected";
  epoch?: number;
  hasToken: boolean;
  hasAppId: boolean;
  hasSecret: boolean;
  hasSavedCredentials?: boolean;
  hasRememberedAppPair?: boolean;
  canRememberSavedAppPair?: boolean;
  accessMode?: "unknown" | "full" | "preview";
  reasonCode?: string | null;
  reason?: string | null;
  tierLabel?: string | null;
  maskedHint?: string | null;
  authMethod?: "token" | "email" | null;
}

export interface Credentials {
  token: string;
  appId?: string;
  secret?: string;
  forceDiscovery?: boolean;
  rememberSavedAppPair?: boolean;
}

export interface MetadataField {
  id: string;
  label: string;
  defaultEnabled: boolean;
  eligible?: boolean;
  description?: string;
  group?: "album" | "track" | null;
  rawPath?: string | null;
  exportTag?: string | null;
}

export interface Bootstrap {
  settings: Settings;
  queue: QueueSnapshot;
  bookmarks: Bookmark[];
  account: Account;
  dataFolder: DataFolderInfo;
}

export type Destination = "downloads" | "bookmarks";
export type SearchKind = "album" | "track" | "artist";
export type SearchSort = "relevance" | "name_asc" | "name_desc" | "date";
export type SearchAction = "start" | "filter" | "sort" | "more" | "retry";

export interface SearchId {
  kind: SearchKind;
  id: string;
}

export interface SearchGenre {
  id: number;
  label: string;
  parent: number | null;
  path: number[];
  storefrontPath?: number[];
}

export interface SearchRow {
  key: SearchId;
  title: string;
  credits: { id: string; name: string }[];
  byline: string | null;
  edition: string | null;
  date: string | null;
  genreId: number | null;
  bitDepth: number | null;
  sampleRate: number | null;
  hires: boolean | null;
  explicit: boolean | null;
  streamable: boolean | null;
  trackCount: number | null;
  disc: number | null;
  number: number | null;
  duration: number | null;
  release: string | null;
}

export interface SearchGroup {
  rows: SearchRow[];
  count: number;
  cursor: string | null;
  providerTotal: number | null;
  limited: boolean;
  error: { code: string; message: string; retryable: boolean } | null;
}

export interface SearchSnapshot {
  generation: number;
  groups: Record<SearchKind, SearchGroup>;
  history: number;
  historyError: SearchGroup["error"];
}

export interface SearchDetail {
  row: SearchRow;
  group: SearchGroup;
}

export interface SearchQuery {
  sequence: number;
  generation: number;
  query: string;
  genres: number[];
  sort: SearchSort;
  kind: SearchKind;
  action: SearchAction;
  cursor?: string | null;
}

export interface SearchSubmission {
  generation: number;
  category: SearchKind;
  detail?: SearchId;
  wholeRelease: boolean;
  selected: SearchId[];
  destination: Destination;
}

export interface SearchReview {
  token: string | null;
  count: number;
  skipped: SearchId[];
}

export interface SearchSubmissionReport {
  accepted: SearchId[];
  skipped: SearchId[];
  conflicts: SearchId[];
}

export type BookmarkScope = { kind: "all" } | { kind: "selected"; ids: number[] } | { kind: "single"; id: number };

export interface SubmissionReport {
  accepted: string[];
  duplicates: string[];
  invalid: { url: string; reason: string }[];
}

export interface LinkFileInspection {
  valid: boolean;
  filename: string;
  sizeBytes: number;
  encoding: "UTF-8";
  content: string | null;
  totalUrls: number;
  uniqueUrls: number;
  duplicates: number;
  invalidCount: number;
  invalid: { line: number; url: string; reason: string }[];
  reason?: string | null;
}

export type ValidationResult = { account: Account | null; confirmation: "switch" | "active" | null };
export type AuthPhase =
  | "discovering_bundle"
  | "preparing_oauth"
  | "waiting_for_browser"
  | "exchanging_code"
  | "verifying_identity"
  | "probing_stream";

export type ExploreCategory = "new_releases" | "playlists" | "essentials" | "top_albums" | "awards";
export type ExploreItemKind = "album" | "playlist";

export interface ExploreArtworkVariant {
  width: number;
  height: number;
  encodedBytes: number;
  url: string;
}

export interface ExploreArtwork {
  revision: string;
  variants: ExploreArtworkVariant[];
}

export interface ExploreItem {
  id: string;
  kind: ExploreItemKind;
  title: string;
  byline: string | null;
  date: string | null;
  edition: string | null;
  award: string | null;
  genreId: number | null;
  genre: string | null;
  trackCount: number | null;
  duration: number | null;
  bitDepth: number | null;
  sampleRate: number | null;
  hires: boolean | null;
  explicit: boolean | null;
  streamable: boolean | null;
  description: string | null;
}

export interface ExploreFeedRequest {
  sequence: number;
  category: ExploreCategory;
  genres?: number[];
  offset?: number;
  refresh?: boolean;
}

export interface ExploreFeed {
  category: ExploreCategory;
  genres: number[];
  items: ExploreItem[];
  total: number | null;
  nextOffset: number;
  hasMore: boolean;
  cached: boolean;
}

export interface ExploreDetailRequest {
  sequence: number;
  kind: ExploreItemKind;
  id: string;
}

export interface ExploreDetail {
  item: ExploreItem;
  tracks: SearchRow[];
  total: number | null;
}

export interface ExploreSubmissionRequest {
  kind: ExploreItemKind;
  id: string;
  trackIds?: string[];
  wholeItem?: boolean;
  destination: Destination;
}

export interface ExploreSubmissionReport {
  accepted: number;
  duplicates: number;
}

export interface RecentSearch {
  query: string;
  usedAtUs: number;
}

export type SuggestionKind = "recent" | "album" | "track" | "artist";

export interface SearchSuggestion {
  value: string;
  byline: string | null;
  kind: SuggestionKind;
}

export type AudioTransportKind =
  | "unknown"
  | "wired"
  | "bluetooth"
  | "air_play"
  | "virtual"
  | "system_mixer";

export type BluetoothCodec =
  | "unknown"
  | "sbc"
  | "aac"
  | "aptx"
  | "aptx_hd"
  | "aptx_lossless"
  | "ldac"
  | "lc3";

export interface AudioDeviceDto {
  id: string;
  name: string;
  isDefault: boolean;
  supportsExclusive: boolean;
  transportKind: AudioTransportKind;
  bluetoothCodec?: BluetoothCodec | null;
  exclusiveUnavailableReason: string | null;
}

export interface LocalTrackEntry {
  jobId: number;
  fileId: number;
  path: string;
  title: string;
  artist: string;
  album: string;
  thumbnail: string | null;
  durationSecs: number;
  bitDepth: number | null;
  sampleRate: number | null;
  isPreview: boolean;
}

export type SignalPathMode = "shared" | "bit_perfect" | "fallback_shared" | "exclusive_unverified" | "converted_exclusive";

export type FormatEvidence = "observed" | "inferred" | "unknown";
export interface PcmFormatDto {
  sampleRate: number; channels: number; channelLayout: string[] | null; layoutEvidence: FormatEvidence;
  validBits: number; containerBits: number; representation: "signed_integer" | "float"; alignment: "packed" | "msb" | "lsb";
}
export interface OutputSessionDto {
  id: number; requestedDevice: string | null; requestedExclusive: boolean; deviceId: string | null;
  access: "shared" | "exclusive"; outcome: "exact" | "converted" | "shared" | "unverified";
  acceptedFormat: PcmFormatDto | null; formatEvidence: FormatEvidence; processing: string[];
  formatScope: "client_stream"; sharedEngineFormat: PcmFormatDto | null; physicalFormat: PcmFormatDto | null;
  decoderExactCapable: boolean; unityGain: boolean; hardwareVolumeControl?: boolean; fallbackToSystemDefault?: boolean;
}
export interface PresentationClockDto {
  quality: "device" | "rendered_minus_queue" | "estimated" | "unknown";
  sourceFrame: number | null; sourceSampleRate: number | null; submittedFrames: number | null;
  renderedFrames: number | null; downstreamQueueFrames: number | null; converterDelayFrames: number | null;
}
export interface PlayerTrackIdentity { jobId: number; fileId: number }
export interface PlayerGainAck {
  generation: number; track: PlayerTrackIdentity | null; sessionId: number | null; volume: number; effectiveGain: number;
}

export interface SignalPathDto {
  mode: SignalPathMode;
  source: PcmFormatDto | null;
  session: OutputSessionDto | null;
  pcmBitrateKbps: number | null;
  bitDepth: number | null;
  sampleRate: number | null;
  fallbackReason: string | null;
}

export type PlayerPlaybackState = "idle" | "playing" | "paused" | "loading" | "error";

export interface PlayerSnapshot {
  revision: number;
  commandId: number;
  generation: number;
  track: PlayerTrackIdentity | null;
  clock: PresentationClockDto;
  state: PlayerPlaybackState;
  queue: LocalTrackEntry[];
  index: number;
  positionMs: number;
  durationMs: number;
  volume: number;
  device: string | null;
  deviceName?: string | null;
  pinnedDeviceAbsent?: boolean;
  pinnedDeviceReconnecting?: boolean;
  bitPerfectRequested: boolean;
  signalPath: SignalPathDto;
  error: string | null;
}

export interface PlayerTick {
  commandId: number;
  generation: number;
  track: PlayerTrackIdentity | null;
  clock: PresentationClockDto;
  positionMs: number;
}

export type PlayerNoticeKind =
  | "fallback_shared"
  | "pinned_disconnected_to_default"
  | "pinned_reconnected";

export interface PlayerNotice {
  id: number;
  kind: PlayerNoticeKind;
  dedupeKey: string;
  message: string;
}

export type PlayerEvent =
  | { kind: "snapshot"; data: PlayerSnapshot }
  | { kind: "tick"; data: PlayerTick }
  | { kind: "devicesChanged"; data: AudioDeviceDto[] }
  | { kind: "notice"; data: PlayerNotice };
