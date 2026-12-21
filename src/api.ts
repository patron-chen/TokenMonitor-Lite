import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export type Period = 'today' | 'month' | 'week' | 'last7' | 'last30' | 'allTime';
export type StatisticsRange = Extract<Period, 'week' | 'last7' | 'last30'>;
export type View = 'home' | 'limits' | 'tools' | 'models' | 'sessions' | 'devices';
export type Sort = 'newest' | 'tokens';
export type ToolMode = 'tokens' | 'models';
export type Backdrop = 'none' | 'system' | 'accent';
export const toolIds = ['codex', 'antigravity', 'dsh'] as const;
export type ToolId = typeof toolIds[number];
export type ToolSelection = Record<ToolId, boolean>;
export type Cadence = 'live' | '5m' | '15m' | '30m';
export type QuotaRefresh = 'ifStale' | 'panel' | 'manual';
export type UiLanguage = 'en' | 'zh-CN';
export type Language = 'system' | UiLanguage;
export const homeModuleIds = ['limits', 'tools', 'models', 'activity', 'sessions', 'devices'] as const;
export type HomeModuleId = typeof homeModuleIds[number];
export type SettingsSection = 'appearance' | 'home' | 'collection' | 'quotas' | 'sync' | 'network' | 'about';

export const minHomeItemCount = 1;
export const maxHomeItemCount = 20;
export const defaultHomeOrder: HomeModuleId[] = ['limits', 'tools', 'models', 'activity', 'sessions', 'devices'];
export const defaultHomeHidden: HomeModuleId[] = ['tools', 'devices'];

export interface HomeModuleCounts
{
  tools: number;
  models: number;
  sessions: number;
  devices: number;
}

export interface HomeLimitsSettings
{
  order: ToolId[];
  hidden: ToolId[];
}

export interface HomeActivitySettings
{
  heatmap: boolean;
  trend: boolean;
}

export interface HomeSettings
{
  order: HomeModuleId[];
  hidden: HomeModuleId[];
  counts: HomeModuleCounts;
  limits: HomeLimitsSettings;
  activity: HomeActivitySettings;
}

export const defaultHomeCounts: HomeModuleCounts = { tools: 5, models: 4, sessions: 5, devices: 4 };

export const defaultHomeSettings: HomeSettings = {
  order: [...defaultHomeOrder],
  hidden: [...defaultHomeHidden],
  counts: { ...defaultHomeCounts },
  limits: { order: [...toolIds], hidden: [] },
  activity: { heatmap: true, trend: true }
};

export interface Preferences
{
  language: Language;
  statisticsRange: StatisticsRange;
  home: HomeSettings;
  collection: { cadence: Cadence; tools: ToolSelection };
  quotas: { refreshMinutes: number; tools: ToolSelection; codexResetForecast: boolean };
  autoUpdate: boolean;
}

export interface ProxySettings
{
  proxyUrl: string;
  noProxy: string;
}

export interface ProxyStatus extends ProxySettings
{
  source: 'custom' | 'launchArgument' | 'environment' | 'windows';
}

export interface UpdateStatus
{
  version: string;
  availableVersion: string | null;
  checkedAt: number | null;
  phase: 'idle' | 'checking' | 'current' | 'available' | 'downloading' | 'ready' | 'installing';
  failure: 'network' | 'missingManifest' | 'invalidManifest' | 'download' | 'invalidArchive' | 'storage'
    | 'installDirectory' | 'installFailed' | null;
  lastInstall: 'updated' | 'installFailed' | 'rollbackFailed' | null;
  canInstall: boolean;
}

export interface CollectionStatus
{
  timezone: string;
  updatedAt: number | null;
  scanning: boolean;
  failure: string | null;
  watching: boolean;
  sources: { tool: ToolId; tokens: number | null; roots: { path: string; exists: boolean }[] }[];
}

export const defaultPreferences: Preferences = {
  language: 'system',
  statisticsRange: 'last30',
  home: {
    order: [...defaultHomeOrder],
    hidden: [...defaultHomeHidden],
    counts: { ...defaultHomeCounts },
    limits: { order: [...toolIds], hidden: [] },
    activity: { heatmap: true, trend: true }
  },
  collection: { cadence: 'live', tools: { codex: true, antigravity: true, dsh: true } },
  quotas: { refreshMinutes: 2, tools: { codex: true, antigravity: true, dsh: true }, codexResetForecast: false },
  autoUpdate: true
};

export interface Counts
{
  input: number | null;
  output: number | null;
  cacheRead: number | null;
  cacheWrite: number | null;
  reasoning: number | null;
}

export interface Usage
{
  counts: Counts;
  tokens: number;
  costUsd: number | null;
  missingPrice: boolean;
}

export interface Breakdown
{
  key: string;
  usage: Usage;
  models: Breakdown[];
}

export interface Summary
{
  updatedAt: number | null;
  usage: Usage;
  tools: Breakdown[];
  models: Breakdown[];
  refreshing: boolean;
  failure: string | null;
  antigravityLocal: boolean;
  antigravityPbOnly: boolean;
}

export interface DailyUsage { date: string; tokens: number }
export interface Activity { today: string; days: DailyUsage[] }

export type SyncPhase = 'local' | 'connecting' | 'connected' | 'offline';
export interface HubProfile { id: string; name: string; url: string }
export interface HubProfileDraft { id: string | null; name: string; url: string; secret: string }
export interface SyncDevice { id: string; name: string; lastUpload: number | null; online: boolean; local: boolean }
export interface SyncDeviceUsage extends SyncDevice { summary: Summary | null }
export interface SyncState
{
  active: string | null;
  profiles: HubProfile[];
  deviceId: string;
  deviceName: string;
  intervalMs: number;
  phase: SyncPhase;
  error: string | null;
  lastUpload: number | null;
  titlesAllowed: boolean;
  shareTitles: boolean;
  cleanupPending: boolean;
  devices: SyncDevice[];
}
export interface RemoteQuota extends ToolQuota { deviceId: string; deviceName: string }
export interface SyncView
{
  summary: Summary | null;
  activity: Activity | null;
  devices: SyncDeviceUsage[];
  remoteQuotas: RemoteQuota[];
  localTools: ToolId[];
}

export interface QuotaWindow
{
  group: string;
  minutes: number | null;
  remaining: number;
  resetsAt: number | null;
  forecastResetAt?: number;
  forecast?: QuotaForecast;
}

export interface QuotaForecast
{
  basis: 'current' | 'history' | 'insufficient';
  weighting: { requests: number; perModel: boolean; shares: [model: string, fraction: number][] } | null;
  observedAt: number;
  usedTokens: number | null;
  usedUsd: number | null;
  missingPrice: boolean;
  missingPriceModels: string[];
  partial: boolean;
  totalTokens: number | null;
  totalUsd: number | null;
  remainingTokens: number | null;
  remainingUsd: number | null;
}

export interface QuotaBalance { currency: 'USD' | 'CNY'; amount: number }

export interface ToolQuota
{
  tool: ToolId;
  plan: string | null;
  source?: 'online';
  observedAt: number;
  windows: QuotaWindow[];
  balances: QuotaBalance[];
  bankedReset: { availableCount: number; expirations: number[] } | null;
}

export interface Quotas { checkedAt: number | null; observedAt: number; tools: ToolQuota[] }

export interface CodexResetForecast
{
  status: 'scheduled' | 'active' | 'inactive' | 'unavailable';
  chancePercent: number | null;
  predictedAt: string;
  expiresAt: string;
  observedAt: string;
  sourceAuthor: string;
  scheduledFor?: string;
  scheduledAnnouncedAt?: string;
  scheduledResetType?: 'banked' | 'regular' | '';
  latestResetAt: string;
  latestResetType: 'banked' | 'regular' | '';
  checkedAt: string;
  pageUrl: string;
  stale?: boolean;
  error?: string;
  errorKind?: 'request' | 'invalid-response';
  retryAfterMs?: number;
}

export type QuotaKey =
  | { kind: 'window'; tool: ToolId; group: string; minutes: number | null }
  | { kind: 'balance'; tool: ToolId; currency: QuotaBalance['currency'] };

export interface QuotaHistory
{
  start: number;
  end: number;
  cycle: boolean;
  observedAt: number | null;
  trend: { at: number; value: number; split: boolean }[];
  days: { date: string; used: number | null }[];
  unallocated: number;
}

export interface SessionKey { tool: string; id: string }

export interface SessionMetrics
{
  startedAt: number | null;
  workspace: string | null;
  calls: number | null;
  tokensPerSecond: number | null;
  subagents: number;
  reviews: number;
  backgroundReview: boolean;
}

export interface Session extends SessionKey
{
  deviceId?: string;
  deviceName?: string;
  title: string;
  models: string[];
  modelUsage: { model: string; tokens: number }[];
  lastUsedAt: number | null;
  usage: Usage;
  metrics: SessionMetrics;
  nativeId: string | null;
  reasoningEffort: string | null;
  latestModel: string | null;
  archived: boolean;
  activity: { state: 'running' | 'waiting' | 'ended'; at: number } | null;
  context: { tokens: number; window: number; at: number } | null;
}

export interface SessionPage
{
  omitted?: number;
  rows: Session[];
  total: number;
  tools: string[];
}

export interface Turn
{
  at: number | null;
  model: string | null;
  tools: string[];
  counts: Counts;
  tokens: number;
  kind: 'reply' | 'attempt' | 'compaction';
  reasoningEffort: string | null;
  performance: RequestPerformance | null;
}

export interface RequestPerformance
{
  source: 'routed' | 'transcript';
  tokensPerSecond: number | null;
  firstTokenMs: number | null;
  hiddenReasoning: boolean;
}

export interface Exchange
{
  id: number;
  memberId?: string;
  backgroundReview: boolean;
  prompt: string | null;
  promptAt: number | null;
  lastUsedAt: number | null;
  tokens: number;
  turns: Turn[];
}

export interface Detail
{
  session: Session;
  exchanges: Exchange[];
  total: number;
  status: 'missing' | 'unreadable' | 'partial' | 'ready';
  observedTokens: number;
}

export interface ViewState
{
  period: Period;
  view: View;
  fromHome: boolean;
  tool: string | null;
  query: string;
  searchOpen: boolean;
  page: number;
  scroll: number;
  selection: SessionKey | null;
  sort: Sort;
  detailPage: number;
  detailScroll: number;
  openExchanges: number[];
  expanded: string | null;
  toolMode: ToolMode;
}

export interface Appearance
{
  opacity: number;
  fontScale: number;
}

export const pageSize = 100;
export const emptySessions: SessionPage = { rows: [], total: 0, tools: [] };

export const backend = {
  detailsReady: () => invoke<void>('details_ready'),
  view: () => invoke<{
    view: ViewState | null; backdrop: Backdrop; appearance: Appearance; preferences: Preferences; cachedQuotas: Quotas | null;
    cachedCodexResetForecast: CodexResetForecast | null; cachedActivity: Activity | null; systemLanguage: UiLanguage;
  }>('get_view_state'),
  remember: (view: ViewState) => invoke<void>('remember_view', { view }),
  rememberSize: () => invoke<void>('remember_size'),
  appearance: (appearance: Appearance) => invoke<void>('set_appearance', { appearance }),
  preferences: (preferences: Preferences, period: Period) => invoke<void>('set_preferences', { preferences, period }),
  collection: () => invoke<CollectionStatus>('get_collection_status'),
  proxySettings: () => invoke<ProxyStatus>('get_proxy_settings'),
  saveProxySettings: (settings: ProxySettings) => invoke<ProxyStatus>('set_proxy_settings', { settings }),
  syncState: () => invoke<SyncState>('get_sync_state'),
  syncUpdated: (callback: () => void) => listen('sync-updated', callback),
  testSyncProfile: (draft: HubProfileDraft) => invoke<{ titlesAllowed: boolean }>('test_sync_profile', { draft }),
  saveSyncProfile: (draft: HubProfileDraft) => invoke<SyncState>('save_sync_profile', { draft }),
  activateSyncProfile: (id: string | null) => invoke<SyncState>('activate_sync_profile', { id }),
  removeSyncProfile: (id: string) => invoke<SyncState>('remove_sync_profile', { id }),
  setSyncDevice: (name: string, intervalMs: number) => invoke<SyncState>('set_sync_device', { name, intervalMs }),
  setSyncTitles: (enabled: boolean) => invoke<SyncState>('set_sync_titles', { enabled }),
  syncNow: () => invoke<void>('sync_immediately'),
  syncView: (period: Period, scope: string) => invoke<SyncView>('get_sync_view', { period, scope }),
  syncSessions: (period: Period, scope: string, tool: string | null, query: string, page: number, preview: boolean) =>
    invoke<SessionPage>('list_sync_sessions', { period, scope, tool, query, page, preview }),
  removeSyncDevice: (profileId: string, id: string) => invoke<void>('remove_sync_device', { profileId, id }),
  updateStatus: () => invoke<UpdateStatus>('update_status'),
  checkUpdates: () => invoke<void>('check_updates'),
  downloadUpdate: () => invoke<void>('download_update'),
  installUpdate: () => invoke<void>('install_update'),
  openUpdateReleases: () => invoke<void>('open_update_releases'),
  updateStatusChanged: (callback: (status: UpdateStatus) => void) =>
    listen<UpdateStatus>('update-status-changed', event => callback(event.payload)),
  dismiss: () => invoke<void>('dismiss_window'),
  summary: (period: Period) => invoke<Summary>('get_summary', { period }),
  activity: (force: boolean) => invoke<Activity>('get_activity', { force }),
  quotas: (mode: QuotaRefresh) => invoke<Quotas>('get_quotas', { mode }),
  codexResetForecast: (force = false) => invoke<CodexResetForecast | null>('get_codex_reset_forecast', { force }),
  openCodexResetForecastPage: () => invoke<void>('open_codex_reset_forecast_page'),
  bankedResetPanel: (limitsView: boolean, codexEnabled: boolean, readFailed: boolean, count: number | null, rendered: boolean,
    observedAt: [number | null, number | null]) =>
    invoke<void>('record_banked_reset_panel', { limitsView, codexEnabled, readFailed, count, rendered, observedAt }),
  quotaHistory: (key: QuotaKey) => invoke<QuotaHistory>('get_quota_history', { key }),
  refreshPrices: () => invoke<Quotas>('refresh_prices'),
  resetQuotaForecast: (key: QuotaKey) => invoke<Quotas>('reset_quota_forecast', { key }),
  forecastUpdated: (callback: (snapshot: Quotas) => void) =>
    listen<Quotas>('quota-forecast-updated', event => callback(event.payload)),
  sessions: (period: Period, tool: string | null, query: string, page: number, preview: boolean) =>
    invoke<SessionPage>('list_sessions', { period, tool, query, page, preview }),
  detail: (period: Period, selection: SessionKey, sort: Sort, page: number) =>
    invoke<Detail | null>('get_session_detail', { period, tool: selection.tool, sessionId: selection.id, sort, page }),
  refresh: (period: Period) => invoke<void>('refresh', { period }),
  updated: (callback: (period: Period) => void) =>
    listen<{ period: Period; revision: number }>('usage-updated', event => callback(event.payload.period))
};
