/**
 * IPC 数据契约。
 *
 * 这些类型是前端与 Rust 采集内核之间的边界：M2 接入真实命令后，字段名与含义保持不变。
 * 命名统一 camelCase；时间戳 ts 为本地时间的 epoch 毫秒。
 */

export type RangeKey = 'session' | 'today' | '24h' | 'week' | 'month';

export interface Summary {
  actions: number;
  keys: number;
  clicks: number;
  moveKm: number;
  activeSeconds: number;
}

export interface KeyStat {
  keyId: number;
  label: string;
  count: number;
  ratio: number;
  holdAvgMs: number;
  holdMaxMs: number;
  firstTs: number;
  lastTs: number;
}

export interface Bucket {
  ts: number;
  actions: number;
  keys: number;
  clicks: number;
  movePx: number;
}

export interface Histogram {
  dim: 'key' | 'hour' | 'gap';
  items: Array<{ label: string; value: number }>;
}

export interface Heatmap {
  type: 'week_hour' | 'calendar';
  cells: Array<{ x: number; y: number; v: number }>;
  max: number;
}

export interface DetailRow {
  ts: number;
  actions: number;
  keys: number;
  clicks: number;
  moveCm: number;
}

/**
 * 实时帧。M2 通过 `tauri::ipc::Channel` 推送，seq 单调递增用于去重/丢弃晚到帧。
 * keys 为 [keyId, delta]，keyId 与 KeyStat.keyId 一致。
 */
export interface LiveAppUsage {
  ms: number;
  keys: number;
  clicks: number;
  wheel: number;
  wheelUp: number;
  wheelDown: number;
  px: number;
  peakSpeed: number;
  buttons: number[];
  holdSum: Array<[number, number]>;
  holdMax: Array<[number, number]>;
  keyCounts: Array<[number, number]>;
  padButtons: Array<[number, number]>;
  pair: Array<[number, number]>;
  pairGap: Array<[number, number]>;
  clickGrid: Array<[number, number]>;
  /** 单格鼠标分键增量：[cell, [左键, 右键, 中键, 侧1, 侧2]]。 */
  clickButtonGrid: Array<[number, number[]]>;
  moveGrid: Array<[number, number]>;
}

export interface LiveFrame {
  seq: number;
  ts: number;
  keys: Array<[number, number]>;
  clicks: [number, number, number, number, number];
  wheel: [number, number];
  dx: number;
  dy: number;
  grid: Array<[number, number]>;
  moveGrid?: Array<[number, number]>;
  pairs: Array<[number, number]>;
  pairGap: Array<[number, number]>;
  apps: Array<[string, LiveAppUsage]>;
  currentApp: string | null;
  /** 实时鼠标轨迹采样点批：[ts, x, y]（虚拟桌面屏幕坐标）。 */
  trace?: Array<[number, number, number]>;
}

/** M2 采集层状态（camelCase 与 Rust CaptureStats 对齐）。 */
export interface CaptureStats {
  running: boolean;
  paused: boolean;
  events: number;
  keyEvents: number;
  mouseEvents: number;
  dropped: number;
  unmapped: number;
  absoluteSkipped: number;
  latencyP50Ms: number;
  latencyP95Ms: number;
  latencyP99Ms: number;
  uptimeMs: number;
  lastEventMs: number;
  foregroundElevated: boolean;
  appElevated: boolean;
  uipiSuspected: boolean;
  error: string | null;
  storageError: string | null;
}

/** 采集组件权限模式：full = 管理员采集，standard = 普通采集。 */
export type CaptureMode = 'full' | 'standard';

/** `get_capture_mode_status` 的返回结构（camelCase，与 Rust CaptureModeStatus 对齐）。 */
export interface CaptureModeStatus {
  captureMode: CaptureMode;
  effectiveMode: CaptureMode;
  helperConnected: boolean;
  helperElevated: boolean | null;
  taskRegistered: boolean;
  taskLogonEnabled: boolean;
  autostartEnabled: boolean;
  starting: boolean;
  needsConsent: boolean;
  corrupt: boolean;
  foregroundElevated: boolean;
  uipiSuspected: boolean;
  error: string | null;
}

/** `get_capture_prefs` 的返回结构：原始提取后的采集偏好视图。 */
export interface CapturePrefsView {
  captureMode: CaptureMode | null;
  consentSchema: number;
  needsConsent: boolean;
  corrupt: boolean;
}

export interface TopKey {
  label: string;
  count: number;
}

export interface SessionSummary {
  keys: number;
  clicks: number;
  wheel: [number, number];
  movePx: number;
  chords: number;
  topKeys: TopKey[];
  holdAvgAMs: number;
  holdMaxAMs: number;
}

/* ------------------------------------------------------------------ */
/* 页面视图模型：M1 由 mock 派生；M2 后可以换成 Rust 返回的同构结构。      */
/* ------------------------------------------------------------------ */

export interface ClickBreakdown {
  left: number;
  right: number;
  middle: number;
  side1: number;
  side2: number;
  total: number;
}

export interface GridCell {
  x: number;
  y: number;
  v: number;
}

export interface GridButtonCell {
  x: number;
  y: number;
  /** [左键, 右键, 中键, 侧键1, 侧键2] */
  counts: number[];
}

export interface MouseExtra {
  clicks: ClickBreakdown;
  wheel: [number, number];
  peakSpeed: number;
  moveKm: number;
}

/** Rust get_mouse_stats 的返回结构（与 MouseExtra 同构）。 */
export type MouseStats = MouseExtra;

/** Rust get_settings 的返回结构。 */
export interface Settings {
  bucketSeconds: number;
  retentionDays: number;
  dbPath: string;
  schemaVersion: number;
  dataVersion: number;
}

export interface KeyboardData {
  summary: Summary;
  keyStats: KeyStat[];
  rangeLabel: string;
  total: number;
}

export interface MouseData {
  summary: Summary;
  rangeLabel: string;
  factor: number;
  grid: GridCell[];
  moveGrid: GridCell[];
  gridMax: number;
  extra: MouseExtra;
}

export interface LineSeries {
  unit: string;
  values: number[];
  xMode: 'time' | 'index';
  xMax: number;
  xTicks: Array<{ label: string; pos: number }>;
  peak: { idx: number; val: number };
  peakText: string;
  note: string;
  aria: string;
  tip: (i: number) => string;
}

export type HistDim = 'top20' | 'hours' | 'gaps';

export interface HistogramChart {
  dim: HistDim;
  items: Array<{ label: string; value: number }>;
  log: boolean;
  max: number;
  readout: string;
  aria: string;
}

export type HeatType = 'week' | 'cal' | 'month';

export interface HeatmapChart {
  type: HeatType;
  cells: Array<{ x: number; y: number; v: number; iso?: string }>;
  max: number;
  readout: string;
  aria: string;
  weekLabels?: string[];
  months?: Array<{ label: string; col: number }>;
  footnote?: string;
  legendMin?: string;
  legendMax?: string;
  todayLabel?: string;
}

export interface StatsData {
  summary: Summary;
  line: LineSeries;
  histograms: Record<HistDim, HistogramChart>;
  heatmaps: Record<HeatType, HeatmapChart>;
}

export interface AppStat {
  name: string;
  exePath: string | null;
  seconds: number;
  keys: number;
  clicks: number;
  wheel: number;
  wheelUp: number;
  wheelDown: number;
  peakSpeed: number;
  movePx: number;
}

export interface AppSession {
  id: number;
  startTs: number;
  endTs: number;
  activeMs: number;
  keys: number;
  clicks: number;
  movePx: number;
  peakSpeed: number;
}

export interface AppDetail {
  name: string;
  exePath: string | null;
  seconds: number;
  keys: number;
  clicks: number;
  wheel: number;
  wheelUp: number;
  wheelDown: number;
  movePx: number;
  peakSpeed: number;
  holdAvgMs: number;
  holdMaxMs: number;
  buttons: number[];
  keyStats: KeyStat[];
  pairs: PairStat[];
  directedPairs: PairStat[];
  padButtons: Array<[number, number]>;
  gapHist: number[];
  adFast: number;
  adTotal: number;
  clickGrid: GridCell[];
  clickButtonGrid: GridButtonCell[];
  moveGrid: GridCell[];
  sessions: AppSession[];
}

export interface PairStat {
  a: string;
  b: string;
  count: number;
  fastCount: number;
}

export interface PatternStats {
  pairs: PairStat[];
  total: number;
  adFast: number;
  adTotal: number;
  gapHist: number[];
}

export interface DetailRowView extends DetailRow {
  label: string;
}

export interface DetailPage {
  rows: DetailRowView[];
  total: number;
  page: number;
  pageSize: number;
  granLabel: string;
}

export interface PadButtonStat {
  index: number;
  label: string;
  count: number;
}

export interface PadStats {
  total: number;
  buttons: PadButtonStat[];
}

/* ------------------------------------------------------------------ */
/* 鼠标轨迹（0.9.30 POC，默认关闭，仅本机）                              */
/* ------------------------------------------------------------------ */

/** 轨迹采样点：虚拟桌面屏幕坐标（可能为负）+ epoch 毫秒。 */
export interface TracePoint {
  ts: number;
  x: number;
  y: number;
}

/** `get_trajectory` 的返回结构（camelCase，与 Rust TrajectoryView 对齐）。 */
export interface TrajectoryView {
  /** 已按 ts 升序 */
  points: TracePoint[];
  /** 因 max_points 降采样 */
  truncated: boolean;
  startTs: number | null;
  endTs: number | null;
}

/** 单个显示器在虚拟桌面中的矩形（物理像素，可能为负）。 */
export interface MonitorRect {
  x: number;
  y: number;
  width: number;
  height: number;
  primary: boolean;
}

/** `get_monitor_layout` 的返回结构（camelCase，与 Rust MonitorLayout 对齐）。 */
export interface MonitorLayout {
  virtualX: number;
  virtualY: number;
  virtualWidth: number;
  virtualHeight: number;
  monitors: MonitorRect[];
}

/* ------------------------------------------------------------------ */
/* Phase 2：游戏键位配置                                                */
/* ------------------------------------------------------------------ */

export type ActionCategory =
  | 'move_forward'
  | 'move_back'
  | 'move_left'
  | 'move_right'
  | 'jump'
  | 'crouch'
  | 'sprint'
  | 'primary_fire'
  | 'secondary_aim'
  | 'reload'
  | 'weapon_switch'
  | 'skill1'
  | 'skill2'
  | 'skill3'
  | 'ultimate'
  | 'item'
  | 'interact'
  | 'inventory'
  | 'comms'
  | 'camera'
  | 'system'
  | 'other';

/** 与 handpulse-game-profile 的 ActionBinding 对齐（camelCase）。 */
export interface ActionBinding {
  actionId: string;
  label: string;
  category: ActionCategory;
  tokens: number[];
  modifiers: number[];
  scope: string | null;
  isDefault: boolean;
}

export type ProfileSourceType = 'auto_parsed' | 'preset' | 'manual_override' | 'unparsed';

export interface GameProfileSnapshot {
  id: number;
  appKey: string;
  gameId: string;
  displayName: string;
  genre: string;
  sourceType: ProfileSourceType;
  instanceLabel: string;
  configHash: string;
  configPath: string;
  fileMtimeTs: number | null;
  bindings: ActionBinding[];
  warnings: string[];
  capturedAt: number;
}

export interface GameProfileCandidate {
  instanceLabel: string;
  gameId: string;
  displayName: string;
  genre: string;
  sourceType: ProfileSourceType;
  configPath: string;
  configHash: string;
  fileMtimeTs: number | null;
  warnings: string[];
}

export interface AppGameProfileView {
  appKey: string;
  profile: GameProfileSnapshot | null;
  candidates: GameProfileCandidate[];
}

export interface GameListItem {
  appKey: string;
  exeName: string;
  displayName: string;
  gameId: string;
  genre: string;
  sourceType: ProfileSourceType;
  warningCount: number;
}
