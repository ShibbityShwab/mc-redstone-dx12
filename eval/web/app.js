/* ==========================================================================
   REDSTONE // MISSION CONTROL — evaluation command center
   Static, dependency-free ES module. Talks only to the local eval backend.
   ========================================================================== */

const APP_VERSION = '1.0.0';
const POLL_MS = 1000;
const STORAGE_KEY = 'redstone.eval.center.layout.v1';
const TILE_IDS = ['live', 'performance', 'quality', 'benchmarks', 'agents', 'artifacts', 'events', 'suite'];
const SIZE_ORDER = ['compact', 'wide', 'tall'];
const SIZE_META = {
  compact: { cols: 3, rows: 3, label: 'Compact' },
  wide: { cols: 6, rows: 3, label: 'Wide' },
  tall: { cols: 4, rows: 6, label: 'Tall' },
};

const TILE_DEFS = {
  live: { num: '01', eyebrow: 'CLIENT TELEMETRY', title: 'LIVE CLIENT' },
  performance: { num: '02', eyebrow: 'EXCLUSIVE COMPUTE', title: 'PERFORMANCE LANE' },
  quality: { num: '03', eyebrow: 'PARALLEL VERIFICATION', title: 'QUALITY LANE' },
  benchmarks: { num: '04', eyebrow: 'FACTORY EVIDENCE', title: 'BENCHMARK RUNS' },
  agents: { num: '05', eyebrow: 'WORKER TOPOLOGY', title: 'AGENTS / WORKSTREAMS' },
  artifacts: { num: '06', eyebrow: 'VISUAL EVIDENCE', title: 'ARTIFACTS' },
  events: { num: '07', eyebrow: 'SYSTEM TELEMETRY', title: 'EVENT STREAM' },
  suite: { num: '08', eyebrow: 'EXECUTION QUEUE', title: 'SUITE / JOBS' },
};

const PRESETS = {
  overview: {
    label: 'Overview',
    order: ['live', 'performance', 'quality', 'artifacts', 'events', 'suite', 'benchmarks', 'agents'],
    sizes: { live: 'tall', performance: 'tall', quality: 'tall', artifacts: 'wide', events: 'wide', suite: 'wide', benchmarks: 'compact', agents: 'compact' },
    hidden: [],
  },
  performance: {
    label: 'Performance',
    order: ['performance', 'live', 'quality', 'suite', 'benchmarks', 'events', 'artifacts', 'agents'],
    sizes: { live: 'tall', performance: 'tall', quality: 'tall', artifacts: 'wide', events: 'wide', suite: 'wide', benchmarks: 'wide' },
    hidden: ['agents'],
  },
  quality: {
    label: 'Quality',
    order: ['quality', 'live', 'benchmarks', 'artifacts', 'suite', 'performance', 'agents', 'events'],
    sizes: { live: 'tall', performance: 'wide', quality: 'tall', artifacts: 'wide', events: 'wide', suite: 'wide', benchmarks: 'tall', agents: 'wide' },
    hidden: ['events'],
  },
  ops: {
    label: 'Ops',
    order: ['suite', 'events', 'agents', 'live', 'performance', 'quality', 'benchmarks', 'artifacts'],
    sizes: { live: 'wide', performance: 'wide', quality: 'wide', artifacts: 'wide', events: 'tall', suite: 'tall', benchmarks: 'wide', agents: 'tall' },
    hidden: ['artifacts'],
  },
};

const JOB_STATUSES = ['queued', 'running', 'passed', 'failed', 'cancelled'];
const JOB_KINDS = ['performance', 'quality', 'parity', 'correctness'];
const LANE_KEYS = ['performance', 'quality', 'correctness'];
const WORKER_STATES = ['idle', 'building', 'active'];
const LEVEL_LABELS = { info: 'INFO', ok: 'OK', warn: 'WARN', error: 'ERROR' };
const DEMO_AREA_LABELS = {
  jobs: 'job queue', clients: 'client telemetry', runs: 'factory runs', workers: 'workstreams', media: 'artifacts',
  events: 'event feed', 'metrics.fps': 'FPS series', 'metrics.gpuFrameMs': 'frame-time series',
};

const ICONS = {
  lock: '<rect x="5" y="10.5" width="14" height="10.5" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3"/>',
  unlock: '<rect x="5" y="10.5" width="14" height="10.5" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 7.4-2.1"/>',
  fullscreen: '<path d="M8 3H3v5M16 3h5v5M8 21H3v-5M16 21h5v-5"/>',
  fullscreenExit: '<path d="M3 9h6V3M21 9h-6V3M3 15h6v6M21 15h-6v6"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  resize: '<path d="M14 4h6v6M20 4l-7 7M10 20H4v-6M4 20l7-7"/>',
  maximize: '<path d="M8 3H3v5M16 3h5v5M8 21H3v-5M16 21h5v-5"/>',
  restore: '<path d="M9 3v6H3M15 3v6h6M9 21v-6H3M15 21v-6h6"/>',
  pause: '<path d="M8.5 5v14M15.5 5v14"/>',
  play: '<path d="m8 5 11 7-11 7Z"/>',
  close: '<path d="m6 6 12 12M18 6 6 18"/>',
  branch: '<circle cx="6" cy="5" r="2"/><circle cx="6" cy="19" r="2"/><circle cx="18" cy="8" r="2"/><path d="M6 7v10M18 10c0 4-5 3-9 5"/>',
  shield: '<path d="M12 3 5 6v5c0 4.4 2.8 7.9 7 10 4.2-2.1 7-5.6 7-10V6Z"/><path d="m9 12 2.2 2.2L15.5 10"/>',
  quality: '<rect x="4" y="4" width="7" height="7" rx="1"/><rect x="13" y="4" width="7" height="7" rx="1"/><rect x="4" y="13" width="7" height="7" rx="1"/><path d="m14 17 2 2 4-5"/>',
  slack: '<circle cx="12" cy="12" r="9"/><path d="M8 12h8M12 8v8"/>',
};

const GRIP_ICON = '<svg viewBox="0 0 12 18" width="12" height="18" aria-hidden="true" focusable="false" fill="currentColor"><circle cx="3" cy="3" r="1.25"/><circle cx="9" cy="3" r="1.25"/><circle cx="3" cy="9" r="1.25"/><circle cx="9" cy="9" r="1.25"/><circle cx="3" cy="15" r="1.25"/><circle cx="9" cy="15" r="1.25"/></svg>';

window.__EVAL_CENTER__ = Object.freeze({ version: APP_VERSION });

/* --------------------------------------------------------------------------
   Small utilities
   -------------------------------------------------------------------------- */

const $ = (selector, root = document) => root.querySelector(selector);
const asObject = (value) => (value && typeof value === 'object' && !Array.isArray(value) ? value : {});
const asArray = (value) => (Array.isArray(value) ? value : []);
const str = (value, fallback = '') => (value === null || value === undefined ? fallback : String(value));
const strOrNull = (value) => (value === null || value === undefined || value === '' ? null : String(value));
const num = (value, fallback = null) => {
  if (value === null || value === undefined || value === '') return fallback;
  const n = Number(value);
  return Number.isFinite(n) ? n : fallback;
};
const clamp = (value, min, max) => Math.min(max, Math.max(min, value));
const pad2 = (n) => String(n).padStart(2, '0');

function esc(value) {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function icon(name, size = 16) {
  return `<svg viewBox="0 0 24 24" width="${size}" height="${size}" aria-hidden="true" focusable="false">${ICONS[name] || ICONS.slack}</svg>`;
}

function cloneJob(job) {
  return { ...job, tags: [...job.tags], metrics: { ...job.metrics } };
}

function parseTime(value) {
  if (typeof value === 'number' && Number.isFinite(value)) return value < 1e12 ? value * 1000 : value;
  if (typeof value === 'string' && value.trim()) {
    const parsed = Date.parse(value);
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

const CLOCK_TZ_FORMATTER = new Intl.DateTimeFormat('en-US', { timeZoneName: 'short' });
const TZ_LABEL = (() => {
  try {
    return (CLOCK_TZ_FORMATTER.formatToParts(new Date()).find((part) => part.type === 'timeZoneName')?.value || '').toUpperCase();
  } catch {
    return '';
  }
})();

function formatClock(date = new Date()) {
  return `${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`;
}

function formatClockDate(date = new Date()) {
  const weekday = date.toLocaleDateString('en-GB', { weekday: 'short' });
  const day = pad2(date.getDate());
  const month = date.toLocaleDateString('en-GB', { month: 'short' });
  const year = date.getFullYear();
  return `${weekday} ${day} ${month} ${year}${TZ_LABEL ? ` · ${TZ_LABEL}` : ''}`.toUpperCase();
}

function formatEventTime(value) {
  const t = parseTime(value);
  return t === null ? '--:--:--' : formatClock(new Date(t));
}

function relTime(value) {
  const t = parseTime(value);
  if (t === null) return '—';
  const delta = Math.max(0, Date.now() - t);
  if (delta < 1500) return 'just now';
  if (delta < 60000) return `${Math.floor(delta / 1000)}s ago`;
  if (delta < 3600000) return `${Math.floor(delta / 60000)}m ago`;
  if (delta < 86400000) return `${Math.floor(delta / 3600000)}h ago`;
  return `${Math.floor(delta / 86400000)}d ago`;
}

function fmtNumber(value, digits = 1) {
  const n = num(value, null);
  if (n === null) return '—';
  return n.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits });
}

function fmtDuration(seconds) {
  const s = num(seconds, null);
  if (s === null) return '—';
  const safe = Math.max(0, s);
  if (safe < 60) return `${safe.toFixed(1)}s`;
  if (safe < 3600) return `${Math.floor(safe / 60)}m ${pad2(Math.floor(safe % 60))}s`;
  return `${Math.floor(safe / 3600)}h ${pad2(Math.floor((safe % 3600) / 60))}m`;
}

function formatUptime(seconds) {
  const s = Math.max(0, Math.floor(num(seconds, 0)));
  const days = Math.floor(s / 86400);
  const hh = pad2(Math.floor((s % 86400) / 3600));
  const mm = pad2(Math.floor((s % 3600) / 60));
  const ss = pad2(s % 60);
  return days > 0 ? `${days}d ${hh}:${mm}:${ss}` : `${hh}:${mm}:${ss}`;
}

function elapsedSince(value) {
  const t = parseTime(value);
  return t === null ? null : Math.max(0, (Date.now() - t) / 1000);
}

function localDayStamp(ms) {
  const d = new Date(ms);
  return `${d.getFullYear()}${pad2(d.getMonth() + 1)}${pad2(d.getDate())}`;
}

/* --------------------------------------------------------------------------
   Normalization — tolerant of partial or evolving snapshots
   -------------------------------------------------------------------------- */

function normalizeLevel(level) {
  const value = String(level || 'info').toLowerCase();
  if (value === 'ok' || value === 'success' || value === 'pass') return 'ok';
  if (value === 'warn' || value === 'warning') return 'warn';
  if (value === 'error' || value === 'err' || value === 'fail' || value === 'failed') return 'error';
  return 'info';
}

function normalizeProgress(value) {
  if (value === null || value === undefined || value === '') return null;
  const n = Number(value);
  if (!Number.isFinite(n)) return null;
  if (n > 0 && n < 1) return clamp(n * 100, 0, 100);
  return clamp(n, 0, 100);
}

function normalizeSeries(list, keys) {
  const out = [];
  for (const item of asArray(list)) {
    let value = null;
    if (typeof item === 'number') value = item;
    else {
      const obj = asObject(item);
      for (const key of keys) {
        const n = Number(obj[key]);
        if (Number.isFinite(n)) { value = n; break; }
      }
    }
    if (Number.isFinite(value)) out.push(value);
  }
  return out.slice(-240);
}

function normalizeEvent(raw) {
  const r = asObject(raw);
  const seq = num(r.seq, null);
  return {
    seq: seq === null ? null : Math.round(seq),
    ts: str(r.ts ?? r.timestamp ?? r.time, ''),
    level: normalizeLevel(r.level),
    source: str(r.source, 'system') || 'system',
    message: str(r.message ?? r.msg, ''),
    _demo: r._demo === true,
  };
}

function normalizeJob(raw) {
  const r = asObject(raw);
  const statusRaw = str(r.status, 'queued').toLowerCase();
  const status = JOB_STATUSES.includes(statusRaw) ? statusRaw : 'queued';
  const kindRaw = str(r.kind, '').toLowerCase();
  const kind = JOB_KINDS.includes(kindRaw) ? kindRaw : (status === 'running' ? 'quality' : 'quality');
  const laneRaw = str(r.lane, '').toLowerCase();
  const lane = LANE_KEYS.includes(laneRaw) ? laneRaw : (kind === 'performance' ? 'performance' : kind === 'correctness' ? 'correctness' : 'quality');
  const exitRaw = r.exitCode;
  return {
    id: str(r.id, ''),
    title: str(r.title ?? r.name ?? r.id, 'Untitled job'),
    kind,
    lane,
    status,
    progress: normalizeProgress(r.progress),
    createdAt: str(r.createdAt, ''),
    startedAt: strOrNull(r.startedAt),
    finishedAt: strOrNull(r.finishedAt),
    durationSec: num(r.durationSec, null),
    exitCode: exitRaw === null || exitRaw === undefined || exitRaw === '' ? null : num(exitRaw, null),
    logPath: str(r.logPath, ''),
    artifact: str(r.artifact, ''),
    worker: str(r.worker, ''),
    metrics: asObject(r.metrics),
    tags: asArray(r.tags).map((tag) => str(tag)).filter(Boolean).slice(0, 10),
    error: strOrNull(r.error),
    _demo: r._demo === true,
  };
}

function normalizeClient(raw) {
  const r = asObject(raw);
  return {
    id: str(r.id, ''),
    name: str(r.name ?? r.id, 'Client'),
    pid: num(r.pid, null),
    running: r.running === undefined ? true : Boolean(r.running),
    tag: str(r.tag, ''),
    fps: num(r.fps ?? r.renderedFps, null),
    presentedFps: num(r.presentedFps ?? r.presented_fps ?? r.presented, null),
    uplift: num(r.uplift, null),
    guard: str(r.guard ?? r.fgGuard, ''),
    updatedAt: str(r.updatedAt, ''),
    _demo: r._demo === true,
  };
}

function normalizeRun(raw) {
  const r = asObject(raw);
  return {
    runId: str(r.runId ?? r.id, ''),
    tier: str(r.tier, 'run'),
    status: str(r.status, '').toLowerCase(),
    verdict: str(r.verdict, '').toLowerCase(),
    durationSec: num(r.durationSec, null),
    finishedAt: str(r.finishedAt, ''),
    reportPath: str(r.reportPath, ''),
  };
}

function normalizeWorker(raw) {
  const r = asObject(raw);
  const statusRaw = str(r.status, 'idle').toLowerCase();
  return {
    id: str(r.id, 'worker'),
    branch: str(r.branch, ''),
    path: str(r.path, ''),
    dirty: Math.max(0, Math.round(num(r.dirty, 0))),
    lastCommit: str(r.lastCommit ?? r.commit, ''),
    status: WORKER_STATES.includes(statusRaw) ? statusRaw : 'idle',
  };
}

function normalizeMedia(raw, index = 0) {
  const r = asObject(raw);
  const url = str(r.url ?? r.path, '');
  return {
    id: str(r.id, url || `media-${index}`),
    label: str(r.label ?? r.name ?? r.id, 'Untitled frame'),
    url,
    capturedAt: str(r.capturedAt ?? r.ts, ''),
    source: str(r.source, ''),
  };
}

function normalizeCenter(raw) {
  const r = asObject(raw);
  return {
    version: str(r.version, ''),
    uptimeSec: Math.max(0, num(r.uptimeSec ?? r.uptime_sec, 0) ?? 0),
    repoRoot: str(r.repoRoot ?? r.repo_root, ''),
    branch: str(r.branch, ''),
    perfHold: r.perfHold === true,
  };
}

function normalizeSnapshot(raw) {
  const r = asObject(raw);
  const lanesIn = asObject(r.lanes);
  const makeLane = (key, fallbackCapacity) => {
    const lane = asObject(lanesIn[key]);
    return { capacity: clamp(Math.round(num(lane.capacity, fallbackCapacity) ?? fallbackCapacity), 1, 6), running: asArray(lane.running) };
  };
  const lanes = {
    performance: makeLane('performance', 1),
    quality: makeLane('quality', 2),
    correctness: makeLane('correctness', 2),
  };
  const summaryIn = asObject(r.summary);
  const qualitySlots = clamp(Math.round(num(summaryIn.qualitySlots, lanes.quality.capacity) ?? lanes.quality.capacity), 1, 6);
  const metricsIn = asObject(r.metrics);
  return {
    schema: str(r.schema, ''),
    now: str(r.now, ''),
    generatedAt: str(r.generatedAt, ''),
    center: normalizeCenter(r.center),
    summary: {
      running: Math.max(0, Math.round(num(summaryIn.running, 0) ?? 0)),
      queued: Math.max(0, Math.round(num(summaryIn.queued, 0) ?? 0)),
      passed: Math.max(0, Math.round(num(summaryIn.passed, 0) ?? 0)),
      failed: Math.max(0, Math.round(num(summaryIn.failed, 0) ?? 0)),
      activeClients: Math.max(0, Math.round(num(summaryIn.activeClients, 0) ?? 0)),
      qualitySlots,
    },
    lanes,
    jobs: asArray(r.jobs).map(normalizeJob),
    clients: asArray(r.clients).map(normalizeClient),
    runs: asArray(r.runs).map(normalizeRun),
    workers: asArray(r.workers).map(normalizeWorker),
    media: asArray(r.media).map(normalizeMedia),
    events: asArray(r.events).map(normalizeEvent).filter((event) => event.message || event.ts),
    metrics: {
      fps: normalizeSeries(metricsIn.fps, ['fps', 'value', 'renderedFps', 'rendered']),
      gpuFrameMs: normalizeSeries(metricsIn.gpuFrameMs ?? metricsIn.gpu_frame_ms, ['gpuFrameMs', 'gpu_frame_ms', 'value', 'ms']),
    },
  };
}

/* --------------------------------------------------------------------------
   Demo preview — clearly labelled, fills only empty areas; never mutates server data
   -------------------------------------------------------------------------- */

const BOOT_TIME = Date.now();
const DEMO_DATE_STAMP = localDayStamp(BOOT_TIME);
const isoAgo = (seconds) => new Date(BOOT_TIME - seconds * 1000).toISOString();

function makeDemoSeries(base, count, amplitude, phase, drift = 0) {
  const values = [];
  for (let i = 0; i < count; i += 1) {
    const v = base + Math.sin((i + phase) * 0.31) * amplitude + Math.sin((i + phase) * 0.83) * amplitude * 0.38 + drift * i;
    values.push(Number(v.toFixed(2)));
  }
  return values;
}

function createDemoRaw() {
  const d = DEMO_DATE_STAMP;
  const fpsSeries = makeDemoSeries(65.8, 48, 2.7, 0.4, 0.035);
  fpsSeries[fpsSeries.length - 1] = 67.4;
  const gpuSeries = makeDemoSeries(13.5, 48, 0.75, 2.1, -0.012);
  gpuSeries[gpuSeries.length - 1] = 12.8;

  const jobs = [
    { id: 'perf-garden-01', title: 'Garden matrix · steady state', kind: 'performance', lane: 'performance', status: 'running', progress: 62, createdAt: isoAgo(260), startedAt: isoAgo(150), finishedAt: null, durationSec: 150.4, exitCode: null, logPath: '.eval/jobs/perf-garden-01.log', artifact: '/web/assets/demo-garden.svg', worker: 'center', metrics: { fps: 67.4, gpuFrameMs: 12.8, maskRaw: 0.951, maskResolved: 0.992 }, tags: ['garden', 'matrix', 'gpu'], error: null, _demo: true },
    { id: 'quality-ab-01', title: 'Quality A/B · vegetation pass', kind: 'quality', lane: 'quality', status: 'running', progress: 43, createdAt: isoAgo(152), startedAt: isoAgo(96), finishedAt: null, durationSec: 96.2, exitCode: null, logPath: '.eval/jobs/quality-ab-01.log', artifact: '/web/assets/demo-canyon.svg', worker: 'center', metrics: { fps: 68.1 }, tags: ['quality', 'ab'], error: null, _demo: true },
    { id: 'quality-stability-01', title: 'Temporal stability · frame pairs', kind: 'quality', lane: 'quality', status: 'running', progress: 71, createdAt: isoAgo(136), startedAt: isoAgo(61), finishedAt: null, durationSec: 61.7, exitCode: null, logPath: '.eval/jobs/quality-stability-01.log', artifact: '/web/assets/demo-overlook.svg', worker: 'center', metrics: { fps: 66.9 }, tags: ['quality', 'temporal'], error: null, _demo: true },
    { id: 'quality-water-parity', title: 'Mask parity · water reflections', kind: 'parity', lane: 'quality', status: 'queued', progress: null, createdAt: isoAgo(48), startedAt: null, finishedAt: null, durationSec: null, exitCode: null, logPath: null, artifact: null, worker: 'center', metrics: {}, tags: ['quality', 'parity', 'water'], error: null, _demo: true },
    { id: 'shader-contracts', title: 'Shader contract audit', kind: 'correctness', lane: 'correctness', status: 'passed', progress: 100, createdAt: isoAgo(332), startedAt: isoAgo(295), finishedAt: isoAgo(256), durationSec: 38.4, exitCode: 0, logPath: '.eval/jobs/shader-contracts.log', artifact: null, worker: 'quality-sweep', metrics: {}, tags: ['shader', 'static'], error: null, _demo: true },
    { id: 'hdr-paper-white', title: 'HDR paper-white parity', kind: 'parity', lane: 'quality', status: 'passed', progress: 100, createdAt: isoAgo(960), startedAt: isoAgo(898), finishedAt: isoAgo(834), durationSec: 64.1, exitCode: 0, logPath: '.eval/jobs/hdr-paper-white.log', artifact: '/web/assets/demo-aurora.svg', worker: 'quality-sweep', metrics: { fps: 64.7 }, tags: ['hdr', 'parity'], error: null, _demo: true },
    { id: 'mask-foliage-07', title: 'Foliage mask snapshot 07', kind: 'parity', lane: 'quality', status: 'failed', progress: 100, createdAt: isoAgo(1298), startedAt: isoAgo(1258), finishedAt: isoAgo(1235), durationSec: 22.7, exitCode: 1, logPath: '.eval/jobs/mask-foliage-07.log', artifact: '/web/assets/demo-cavern.svg', worker: 'quality-sweep', metrics: { maskRaw: 0.918, maskResolved: 0.959 }, tags: ['mask', 'parity'], error: 'maskRaw drift 0.041 > 0.025', _demo: true },
    { id: 'perf-citadel-00', title: 'Citadel overlook · golden hour', kind: 'performance', lane: 'performance', status: 'passed', progress: 100, createdAt: isoAgo(442), startedAt: isoAgo(398), finishedAt: isoAgo(313), durationSec: 84.6, exitCode: 0, logPath: '.eval/jobs/perf-citadel-00.log', artifact: '/web/assets/demo-citadel.svg', worker: 'center', metrics: { fps: 71.8, gpuFrameMs: 11.7 }, tags: ['citadel', 'gpu'], error: null, _demo: true },
  ];

  const runs = [
    { runId: `RUN-${d}-041`, tier: 'gfx', status: 'pass', verdict: 'pass', durationSec: 84.6, finishedAt: isoAgo(360), reportPath: `factory/runs/RUN-${d}-041/report.json` },
    { runId: `RUN-${d}-040`, tier: 'shader', status: 'pass', verdict: 'pass', durationSec: 22.4, finishedAt: isoAgo(720), reportPath: `factory/runs/RUN-${d}-040/report.json` },
    { runId: `RUN-${d}-039`, tier: 'unit', status: 'pass', verdict: 'pass', durationSec: 14.8, finishedAt: isoAgo(1180), reportPath: `factory/runs/RUN-${d}-039/report.json` },
    { runId: `RUN-${d}-038`, tier: 'integration', status: 'pass', verdict: 'pass', durationSec: 176.2, finishedAt: isoAgo(2520), reportPath: `factory/runs/RUN-${d}-038/report.json` },
    { runId: `RUN-${d}-037`, tier: 'smoke', status: 'fail', verdict: 'fail', durationSec: 142.9, finishedAt: isoAgo(3460), reportPath: `factory/runs/RUN-${d}-037/report.json` },
    { runId: `RUN-${d}-036`, tier: 'core', status: 'pass', verdict: 'pass', durationSec: 61.3, finishedAt: isoAgo(5100), reportPath: `factory/runs/RUN-${d}-036/report.json` },
  ];

  const workers = [
    { id: 'factory-runner', branch: 'feat/rt-shadow-parity', path: '.agents/worktrees/factory-runner', dirty: 0, lastCommit: 'a4fe241', status: 'active' },
    { id: 'quality-sweep', branch: 'eval/quality-ab', path: '.agents/worktrees/quality-sweep', dirty: 2, lastCommit: 'c82d1f0', status: 'building' },
    { id: 'center', branch: 'main', path: '.', dirty: 0, lastCommit: 'a4fe241', status: 'idle' },
  ];

  const media = [
    { id: 'demo-citadel', label: 'Citadel overlook · golden hour', url: '/web/assets/demo-citadel.svg', capturedAt: isoAgo(42), source: 'client · playable profile', _demo: true },
    { id: 'demo-garden', label: 'Garden valley · RT shadows on', url: '/web/assets/demo-garden.svg', capturedAt: isoAgo(268), source: 'bench · 2560 × 1440', _demo: true },
    { id: 'demo-canyon', label: 'Redstone canyon · FG uplift active', url: '/web/assets/demo-canyon.svg', capturedAt: isoAgo(680), source: 'bench · performance profile', _demo: true },
    { id: 'demo-overlook', label: 'Highland ridge · dawn haze', url: '/web/assets/demo-overlook.svg', capturedAt: isoAgo(1440), source: 'bench · 2560 × 1440', _demo: true },
    { id: 'demo-aurora', label: 'Night basin · aurora pass', url: '/web/assets/demo-aurora.svg', capturedAt: isoAgo(2280), source: 'client · quality profile', _demo: true },
    { id: 'demo-cavern', label: 'Deep cavern · emissive probe', url: '/web/assets/demo-cavern.svg', capturedAt: isoAgo(3120), source: 'bench · quality profile', _demo: true },
  ];

  const events = [
    { seq: 1, ts: isoAgo(420), level: 'info', source: 'runner', message: "Evaluation suite 'nightly' planned — 8 jobs across 3 lanes.", _demo: true },
    { seq: 2, ts: isoAgo(360), level: 'ok', source: 'factory', message: `RUN-${d}-041 verdict PASS · gfx tier · 84.6s · report archived.`, _demo: true },
    { seq: 3, ts: isoAgo(312), level: 'info', source: 'worker', message: 'Workstream quality-sweep attached on eval/quality-ab (2 dirty files).', _demo: true },
    { seq: 4, ts: isoAgo(264), level: 'ok', source: 'runner', message: 'Performance lock acquired — exclusive GPU lane held by garden matrix.', _demo: true },
    { seq: 5, ts: isoAgo(231), level: 'info', source: 'client', message: 'Client telemetry attached · garden-rt · PID 48216 · profile playable.', _demo: true },
    { seq: 6, ts: isoAgo(180), level: 'ok', source: 'client', message: 'Frame generation nominal · rendered 67.4 fps · presented 134.8 fps · uplift 2.00x.', _demo: true },
    { seq: 7, ts: isoAgo(150), level: 'info', source: 'runner', message: 'Quality lane opened · 2 parallel slots available · capacity 2.', _demo: true },
    { seq: 8, ts: isoAgo(142), level: 'info', source: 'runner', message: 'quality-ab-01 dispatched to quality slot 01 · smoke-fps · 2 instances.', _demo: true },
    { seq: 9, ts: isoAgo(128), level: 'info', source: 'runner', message: 'quality-stability-01 dispatched to quality slot 02 · frame-pair replay.', _demo: true },
    { seq: 10, ts: isoAgo(96), level: 'ok', source: 'worker', message: 'Shader contract audit finished PASS · 38.4s · 0 violations.', _demo: true },
    { seq: 11, ts: isoAgo(90), level: 'warn', source: 'runner', message: 'maskRaw drift 0.041 exceeds 0.025 on foliage snapshot 07 — review requested.', _demo: true },
    { seq: 12, ts: isoAgo(48), level: 'info', source: 'runner', message: 'Mask parity · water reflections queued — waiting for a quality slot.', _demo: true },
    { seq: 13, ts: isoAgo(22), level: 'info', source: 'client', message: 'Frame 004812 captured · 2560 × 1440 · artifact published to gallery.', _demo: true },
  ];

  return {
    schema: 'redstone.eval.snapshot/1',
    now: new Date(BOOT_TIME).toISOString(),
    generatedAt: new Date(BOOT_TIME).toISOString(),
    center: { version: '1.0.0-preview', uptimeSec: 4 * 3600 + 22 * 60 + 17, repoRoot: 'mc-redstone-dx12', branch: 'main', perfHold: false },
    summary: { running: 3, queued: 1, passed: 2, failed: 1, activeClients: 1, qualitySlots: 2 },
    lanes: { performance: { capacity: 1, running: ['perf-garden-01'] }, quality: { capacity: 2, running: ['quality-ab-01', 'quality-stability-01'] }, correctness: { capacity: 2, running: [] } },
    jobs,
    clients: [{ id: 'garden-rt', name: 'garden-rt', pid: 48216, running: true, tag: 'playable · 2560 × 1440', fps: 67.4, presentedFps: 134.8, uplift: 2.0, guard: 'released', updatedAt: new Date(BOOT_TIME).toISOString(), _demo: true }],
    runs,
    workers,
    media,
    events,
    metrics: { fps: fpsSeries, gpuFrameMs: gpuSeries },
  };
}

const DEMO_STATE = normalizeSnapshot(createDemoRaw());

/* --------------------------------------------------------------------------
   Runtime state
   -------------------------------------------------------------------------- */

const query = new URLSearchParams(window.location.search);
const demoRequested = query.get('demo') === '1';

let realState = null;
let effectiveState = null;
let serverEvents = [];
let lastSeq = 0;
let attempted = false;
let online = false;
let eventsDegraded = false;
let everOnline = false;
let polling = false;
let lastError = '';
let lastStateReceivedAt = 0;
let lastSyncAt = 0;
let benchmarkDialogMode = null;

let localPerfHold = null;
let localDemoJobs = [];
let localDemoEvents = [];
let localDemoSeq = 9000;
let localCancelIds = new Set();
const localDemoFinishedAt = new Map();

let eventsPaused = false;
let pausedSnapshot = null;
let pausedAt = 0;
let pausedSeenSeq = 0;
let lastFeedSignature = '';

let maximizedId = null;
let lightboxMediaId = null;
let lastFocusedBeforeMax = null;

let launching = null;
let perfHoldPending = false;
let cancelArmed = null;
let cancelArmTimer = null;
let cancelPending = new Set();

let fpsChartData = [];
let fpsChartAria = 'Frame rate chart. No samples yet.';

const dragState = { id: null, overId: null, after: false };
const tileEls = {};

let layout = loadLayout();

/* --------------------------------------------------------------------------
   Layout persistence
   -------------------------------------------------------------------------- */

function freshLayout(name = 'overview') {
  const preset = PRESETS[name] || PRESETS.overview;
  const baseSizes = { ...PRESETS.overview.sizes };
  return {
    version: 1,
    preset: PRESETS[name] ? name : 'overview',
    order: [...(preset.order || PRESETS.overview.order)],
    sizes: { ...baseSizes, ...(preset.sizes || {}) },
    hidden: [...(preset.hidden || [])],
  };
}

function normalizeLayout(raw) {
  const r = asObject(raw);
  const fallback = freshLayout('overview');
  const order = Array.isArray(r.order) ? r.order.filter((id) => TILE_IDS.includes(id)) : [];
  for (const id of fallback.order) if (!order.includes(id)) order.push(id);
  const sizes = {};
  for (const id of TILE_IDS) {
    const size = str(asObject(r.sizes)[id], fallback.sizes[id]);
    sizes[id] = SIZE_META[size] ? size : fallback.sizes[id];
  }
  const hidden = Array.from(new Set(asArray(r.hidden).filter((id) => TILE_IDS.includes(id))));
  return {
    version: 1,
    preset: PRESETS[str(r.preset, '')] ? r.preset : 'custom',
    order,
    sizes,
    hidden,
  };
}

function loadLayout() {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return freshLayout('overview');
    return normalizeLayout(JSON.parse(raw));
  } catch {
    return freshLayout('overview');
  }
}

function saveLayout() {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(layout));
  } catch {
    /* Private browsing or disabled storage: the session layout still works. */
  }
}

function markLayoutCustom() {
  layout.preset = 'custom';
}

/* --------------------------------------------------------------------------
   DOM references
   -------------------------------------------------------------------------- */

const els = {};

function cacheElements() {
  els.app = $('#app');
  els.board = $('#board');
  els.boardEmpty = $('#board-empty');
  els.presetTabs = Array.from(document.querySelectorAll('.preset-tab'));
  els.clockTime = $('#clock-time');
  els.clockDate = $('#clock-date');
  els.connPill = $('#conn-pill');
  els.connText = $('#conn-text');
  els.demoBadge = $('#demo-badge');
  els.perfHoldBtn = $('#perf-hold-btn');
  els.perfHoldIcon = $('#perf-hold-icon');
  els.perfHoldState = $('#perf-hold-state');
  els.layoutBtn = $('#layout-btn');
  els.fullscreenBtn = $('#fullscreen-btn');
  els.fullscreenIcon = $('#fullscreen-icon');
  els.fullscreenLabel = $('#fullscreen-label');
  els.newBenchmarkBtn = $('#new-benchmark-btn');
  els.brief = $('.brief');
  els.briefCode = $('#brief-code');
  els.briefTitle = $('#brief-title');
  els.briefSub = $('#brief-sub');
  els.vitalRunning = $('#vital-running');
  els.vitalQueued = $('#vital-queued');
  els.vitalPassed = $('#vital-passed');
  els.vitalFailed = $('#vital-failed');
  els.vitalClients = $('#vital-clients');
  els.vitalFailedWrap = els.vitalFailed ? els.vitalFailed.closest('.vital') : null;
  els.repoBranch = $('#repo-branch');
  els.centerVersion = $('#center-version');
  els.uptime = $('#uptime');
  els.maxBackdrop = $('#max-backdrop');
  els.layoutDialog = $('#layout-dialog');
  els.layoutList = $('#layout-list');
  els.benchmarkDialog = $('#benchmark-dialog');
  els.benchmarkOptions = $('#benchmark-options');
  els.benchmarkNote = $('#benchmark-note');
  els.lightboxDialog = $('#lightbox-dialog');
  els.lightboxTitle = $('#lightbox-title');
  els.lightboxCounter = $('#lightbox-counter');
  els.lightboxImage = $('#lightbox-image');
  els.lightboxImageWrap = $('#lightbox-image-wrap');
  els.lightboxSource = $('#lightbox-source');
  els.lightboxMeta = $('#lightbox-meta');
  els.lightboxOpen = $('#lightbox-open');
  els.lightboxPrev = $('[data-action="lightbox-prev"]');
  els.lightboxNext = $('[data-action="lightbox-next"]');
  els.toasts = $('#toasts');
  els.srLive = $('#sr-live');
}

/* --------------------------------------------------------------------------
   Accessibility helpers
   -------------------------------------------------------------------------- */

function announce(message) {
  if (!els.srLive) return;
  els.srLive.textContent = '';
  window.setTimeout(() => {
    if (els.srLive) els.srLive.textContent = message;
  }, 30);
}

function toast(message, tone = 'info', duration = 4200) {
  if (!els.toasts) return;
  const node = document.createElement('div');
  node.className = `toast toast--${tone}`;
  node.setAttribute('role', tone === 'error' ? 'alert' : 'status');
  node.textContent = message;
  els.toasts.appendChild(node);
  while (els.toasts.children.length > 4) els.toasts.firstElementChild.remove();
  window.setTimeout(() => {
    node.classList.add('is-leaving');
    window.setTimeout(() => node.remove(), 230);
  }, duration);
}

function syncDialogOpenClass() {
  const anyOpen = [els.layoutDialog, els.benchmarkDialog, els.lightboxDialog].some((dialog) => dialog && dialog.open);
  document.body.classList.toggle('is-dialog-open', anyOpen);
}

/* --------------------------------------------------------------------------
   Data access helpers
   -------------------------------------------------------------------------- */

function connectionMode() {
  if (!attempted) return 'connecting';
  if (!online) return 'offline';
  return eventsDegraded ? 'partial' : 'live';
}

function jobLane(job) {
  if (job.lane === 'performance' || job.kind === 'performance') return 'performance';
  if (job.lane === 'correctness' || job.kind === 'correctness') return 'correctness';
  return 'quality';
}

function jobProgress(job) {
  if (job.status === 'passed') return 100;
  if (job.status === 'queued') return 0;
  if (job.progress !== null && job.progress !== undefined) return clamp(job.progress, 0, 100);
  if (job.status === 'failed' || job.status === 'cancelled') return 100;
  return null;
}

function jobElapsedSeconds(job) {
  if (job.status === 'running') {
    const start = parseTime(job.startedAt);
    if (start !== null) return Math.max(0, (Date.now() - start) / 1000);
    return num(job.durationSec, null);
  }
  const duration = num(job.durationSec, null);
  if (duration !== null) return Math.max(0, duration);
  const start = parseTime(job.startedAt);
  const finish = parseTime(job.finishedAt);
  if (start !== null && finish !== null) return Math.max(0, (finish - start) / 1000);
  return null;
}

function jobTimingLabel(job) {
  if (job.status === 'queued') {
    const wait = elapsedSince(job.createdAt);
    return wait === null ? 'queued' : `queued ${fmtDuration(wait)}`;
  }
  const elapsed = jobElapsedSeconds(job);
  if (job.status === 'running') {
    const pct = jobProgress(job);
    const time = fmtDuration(elapsed);
    if (pct !== null && pct > 0 && pct < 100) return pct >= 1 ? `${Math.round(pct)}% · ${time}` : time;
    return time;
  }
  return fmtDuration(elapsed);
}

function sortJobsForSuite(jobs) {
  const activeRank = { running: 0, queued: 1 };
  const doneRank = { failed: 2, passed: 3, cancelled: 4 };
  return [...jobs].sort((a, b) => {
    const ar = activeRank[a.status] ?? doneRank[a.status] ?? 5;
    const br = activeRank[b.status] ?? doneRank[b.status] ?? 5;
    if (ar !== br) return ar - br;
    if (a.status === 'running' || a.status === 'queued') {
      return (parseTime(a.createdAt) ?? 0) - (parseTime(b.createdAt) ?? 0);
    }
    return (parseTime(b.finishedAt) ?? parseTime(b.createdAt) ?? 0) - (parseTime(a.finishedAt) ?? parseTime(a.createdAt) ?? 0);
  });
}

function sortJobsForQuality(jobs) {
  const rank = { running: 0, queued: 1, failed: 2, passed: 3, cancelled: 4 };
  return [...jobs].sort((a, b) => {
    const ar = rank[a.status] ?? 5;
    const br = rank[b.status] ?? 5;
    if (ar !== br) return ar - br;
    if (a.status === 'running') return (parseTime(a.startedAt) ?? 0) - (parseTime(b.startedAt) ?? 0);
    if (a.status === 'queued') return (parseTime(a.createdAt) ?? 0) - (parseTime(b.createdAt) ?? 0);
    return (parseTime(b.finishedAt) ?? 0) - (parseTime(a.finishedAt) ?? 0);
  });
}

function safeMediaUrl(raw) {
  if (typeof raw !== 'string' || !raw.trim()) return '';
  try {
    const parsed = new URL(raw.trim(), window.location.origin);
    if (parsed.origin !== window.location.origin) return '';
    if (!/^\/(?:api\/artifact|web\/|assets\/)/.test(parsed.pathname)) return '';
    return `${parsed.pathname}${parsed.search}${parsed.hash}`;
  } catch {
    return '';
  }
}

function sortedMedia(media) {
  return [...asArray(media)]
    .filter((item) => safeMediaUrl(item.url))
    .sort((a, b) => (parseTime(b.capturedAt) ?? 0) - (parseTime(a.capturedAt) ?? 0));
}

function runVerdict(run) {
  const value = (run.verdict || run.status || '').toLowerCase();
  if (['pass', 'passed', 'ok', 'success', 'succeeded'].includes(value)) return 'pass';
  if (['fail', 'failed', 'error', 'errored', 'reject', 'rejected'].includes(value)) return 'fail';
  return 'other';
}

function guardTone(guard) {
  const value = String(guard || '').toLowerCase();
  if (!value) return 'none';
  if (/(trip|error|fail|block|bad|violat)/.test(value)) return 'bad';
  if (/(hold|held|arm|pause|lock|warn|throttle)/.test(value)) return 'warn';
  if (/(release|open|clear|healthy|nominal|normal|pass|ok)/.test(value)) return 'ok';
  return 'neutral';
}

function statusToneForJob(status) {
  if (status === 'passed') return 'ok';
  if (status === 'failed') return 'bad';
  if (status === 'running') return 'teal';
  return '';
}

/* --------------------------------------------------------------------------
   Build effective view from real snapshot + demo fallback + local overlay
   -------------------------------------------------------------------------- */

function buildEffectiveState() {
  const demo = DEMO_STATE;
  const areas = [];
  let jobs = [];
  let clients = [];
  let runs = [];
  let workers = [];
  let media = [];
  let events = [];
  let fps = [];
  let gpu = [];
  let center;
  let laneCapacityQuality = 2;
  let laneCapacityCorrectness = 2;
  const usingDemo = demoRequested;

  if (usingDemo) {
    const pick = (key) => {
      const realValue = realState && Array.isArray(realState[key]) ? realState[key] : [];
      if (realValue.length > 0) return realValue;
      areas.push(key);
      return demo[key];
    };
    jobs = pick('jobs');
    clients = pick('clients');
    runs = pick('runs');
    workers = pick('workers');
    media = pick('media');
    const realEvents = serverEvents.length > 0 ? serverEvents : (realState && realState.events.length > 0 ? realState.events : []);
    if (realEvents.length > 0) {
      events = realEvents;
    } else {
      areas.push('events');
      events = demo.events;
    }
    const realFps = realState && realState.metrics.fps.length ? realState.metrics.fps : [];
    if (realFps.length) fps = realFps;
    else { areas.push('metrics.fps'); fps = demo.metrics.fps; }
    const realGpu = realState && realState.metrics.gpuFrameMs.length ? realState.metrics.gpuFrameMs : [];
    if (realGpu.length) gpu = realGpu;
    else { areas.push('metrics.gpuFrameMs'); gpu = demo.metrics.gpuFrameMs; }
    const rc = realState ? realState.center : null;
    center = {
      version: rc && rc.version ? rc.version : demo.center.version,
      uptimeSec: rc && Number.isFinite(rc.uptimeSec) ? rc.uptimeSec : demo.center.uptimeSec,
      repoRoot: rc && rc.repoRoot ? rc.repoRoot : demo.center.repoRoot,
      branch: rc && rc.branch ? rc.branch : demo.center.branch,
      perfHold: rc && typeof rc.perfHold === 'boolean' ? rc.perfHold : demo.center.perfHold,
    };
    if (realState && realState.lanes && realState.lanes.quality) laneCapacityQuality = realState.lanes.quality.capacity;
    else laneCapacityQuality = demo.lanes.quality.capacity;
    if (realState && realState.lanes && realState.lanes.correctness) laneCapacityCorrectness = realState.lanes.correctness.capacity;
    else laneCapacityCorrectness = demo.lanes.correctness.capacity;
  } else {
    jobs = realState ? realState.jobs : [];
    clients = realState ? realState.clients : [];
    runs = realState ? realState.runs : [];
    workers = realState ? realState.workers : [];
    media = realState ? realState.media : [];
    events = serverEvents.slice();
    fps = realState ? realState.metrics.fps : [];
    gpu = realState ? realState.metrics.gpuFrameMs : [];
    center = realState ? { ...realState.center } : { version: '', uptimeSec: 0, repoRoot: '', branch: '', perfHold: false };
    laneCapacityQuality = realState ? realState.lanes.quality.capacity : 2;
    laneCapacityCorrectness = realState ? realState.lanes.correctness.capacity : 2;
  }

  const demoJobs = usingDemo && areas.includes('jobs');
  const demoClients = usingDemo && areas.includes('clients');
  const demoRuns = usingDemo && areas.includes('runs');
  const demoWorkers = usingDemo && areas.includes('workers');
  const demoMedia = usingDemo && areas.includes('media');
  const demoEvents = usingDemo && areas.includes('events');

  const cancelledAtIso = new Date().toISOString();
  const allJobs = [];
  for (const item of jobs) {
    const job = cloneJob(item);
    if (demoJobs) job._demo = true;
    if (usingDemo && demoJobs && job._demo && localDemoFinishedAt.has(job.id) && job.status === 'running') {
      job.status = 'passed';
      job.progress = 100;
      job.finishedAt = localDemoFinishedAt.get(job.id);
      if (job.durationSec === null) job.durationSec = elapsedSince(job.startedAt || job.createdAt);
    }
    if (job._demo && localCancelIds.has(job.id)) {
      job.status = 'cancelled';
      job.progress = 100;
      job.finishedAt = job.finishedAt || cancelledAtIso;
      if (job.durationSec === null) job.durationSec = elapsedSince(job.startedAt || job.createdAt);
    }
    allJobs.push(job);
  }
  for (const localJob of localDemoJobs) allJobs.push(cloneJob(localJob));

  const allClients = clients.map((item) => {
    const client = { ...item };
    if (demoClients) {
      client._demo = true;
      if (client.running) client.updatedAt = new Date().toISOString();
    }
    return client;
  });
  const allRuns = runs.map((run) => ({ ...run }));
  const allWorkers = workers.map((worker) => ({ ...worker }));
  const allMedia = media.map((item, index) => ({ ...item, _demo: demoMedia ? true : item._demo === true, _index: index }));
  allMedia.sort((a, b) => (parseTime(b.capturedAt) ?? 0) - (parseTime(a.capturedAt) ?? 0));

  const baseEvents = events.map((event) => ({ ...event, _demo: demoEvents ? true : event._demo === true }));
  const allEvents = baseEvents.concat(localDemoEvents.map((event) => ({ ...event })));
  allEvents.sort((a, b) => {
    const delta = (parseTime(a.ts) ?? 0) - (parseTime(b.ts) ?? 0);
    if (delta !== 0) return delta;
    const as = Number.isFinite(a.seq) ? a.seq : 0;
    const bs = Number.isFinite(b.seq) ? b.seq : 0;
    return as - bs;
  });

  if (localPerfHold !== null) center.perfHold = localPerfHold;

  const running = allJobs.filter((job) => job.status === 'running').length;
  const queued = allJobs.filter((job) => job.status === 'queued').length;
  const passed = allJobs.filter((job) => job.status === 'passed').length;
  const failed = allJobs.filter((job) => job.status === 'failed').length;
  const activeClients = allClients.filter((client) => client.running).length;
  const qualityCapacity = clamp(laneCapacityQuality, 1, 6);
  const lanes = {
    performance: { capacity: 1, running: allJobs.filter((job) => jobLane(job) === 'performance' && job.status === 'running').map((job) => job.id) },
    quality: { capacity: qualityCapacity, running: allJobs.filter((job) => jobLane(job) === 'quality' && job.status === 'running').map((job) => job.id) },
    correctness: { capacity: laneCapacityCorrectness, running: allJobs.filter((job) => jobLane(job) === 'correctness' && job.status === 'running').map((job) => job.id) },
  };

  return {
    schema: 'redstone.eval.snapshot/1',
    now: new Date().toISOString(),
    generatedAt: new Date().toISOString(),
    center,
    summary: { running, queued, passed, failed, activeClients, qualitySlots: qualityCapacity },
    lanes,
    jobs: allJobs,
    clients: allClients,
    runs: allRuns,
    workers: allWorkers,
    media: allMedia,
    events: allEvents,
    metrics: { fps: [...fps], gpuFrameMs: [...gpu] },
    _demoAreas: areas,
  };
}

/* --------------------------------------------------------------------------
   Rendering helpers
   -------------------------------------------------------------------------- */

function captureScrolls(tile) {
  const state = {};
  tile.querySelectorAll('[data-scroll-key]').forEach((node) => {
    state[node.dataset.scrollKey] = { top: node.scrollTop, left: node.scrollLeft };
  });
  return state;
}

function restoreScrolls(tile, state) {
  if (!state) return;
  tile.querySelectorAll('[data-scroll-key]').forEach((node) => {
    const saved = state[node.dataset.scrollKey];
    if (!saved) return;
    node.scrollTop = saved.top;
    node.scrollLeft = saved.left;
  });
}

function setTileBody(id, html) {
  const tile = tileEls[id];
  if (!tile) return null;
  const body = tile.querySelector('[data-role="body"]');
  if (!body) return null;
  const active = document.activeElement;
  const focusKey = active instanceof HTMLElement && tile.contains(active) ? active.getAttribute('data-focus-key') : null;
  const saved = captureScrolls(tile);
  body.innerHTML = html;
  restoreScrolls(tile, saved);
  if (focusKey) {
    const next = Array.from(body.querySelectorAll('[data-focus-key]')).find((node) => node.getAttribute('data-focus-key') === focusKey);
    if (next) next.focus({ preventScroll: true });
  }
  return body;
}

function setTileStatus(id, text, tone = 'muted') {
  const tile = tileEls[id];
  if (!tile) return;
  const status = tile.querySelector('[data-role="status"]');
  const label = tile.querySelector('[data-role="status-text"]');
  if (status) status.dataset.tone = tone;
  if (label) label.textContent = text;
}

function emptyNote(title, copy) {
  return `<div class="empty-note"><span class="empty-note__glyph" aria-hidden="true"></span><strong>${esc(title)}</strong><span>${esc(copy)}</span></div>`;
}

function progressMarkup(job, { teal = false, label = '' } = {}) {
  const pct = jobProgress(job);
  const indeterminate = job.status === 'running' && pct === null;
  const width = indeterminate ? 36 : Math.round(clamp(pct ?? 0, 0, 100));
  const aria = indeterminate ? 'In progress' : `${width}% complete`;
  const ariaLabel = label || `Progress for ${job.title}`;
  return `<div class="progress-track" role="progressbar" aria-label="${esc(ariaLabel)}" aria-valuemin="0" aria-valuemax="100" ${indeterminate ? '' : `aria-valuenow="${width}"`} aria-valuetext="${esc(aria)}" title="${esc(aria)}"><span class="progress-fill ${teal ? 'progress-fill--teal' : ''} ${indeterminate ? 'progress-fill--indeterminate' : ''}" style="width:${width}%"></span></div>`;
}

function eyebrowSlash() {
  return '<span class="slash" aria-hidden="true">//</span>';
}

/* --------------------------------------------------------------------------
   Header, brief, connection
   -------------------------------------------------------------------------- */

function uptimeSeconds() {
  if (!effectiveState) return 0;
  const base = Math.max(0, num(effectiveState.center.uptimeSec, 0) ?? 0);
  if (demoRequested && !online) return base + Math.max(0, (Date.now() - BOOT_TIME) / 1000);
  if (!online) return base;
  const anchor = lastStateReceivedAt || Date.now();
  return base + Math.max(0, (Date.now() - anchor) / 1000);
}

function updateClock() {
  const now = new Date();
  if (els.clockTime) els.clockTime.textContent = formatClock(now);
  if (els.clockDate) els.clockDate.textContent = formatClockDate(now);
  if (els.uptime) els.uptime.textContent = `UPTIME ${formatUptime(uptimeSeconds())}`;
}

function updateConnectionPill() {
  if (!els.connPill) return;
  const mode = connectionMode();
  const labels = { connecting: 'SYNCING', live: 'LIVE · 1s', partial: 'PARTIAL', offline: 'OFFLINE · RETRY' };
  els.connPill.className = `conn conn--${mode}`;
  if (els.connText) els.connText.textContent = labels[mode];
  let aria = `Connection status: ${labels[mode].toLowerCase()}`;
  let title = 'Polling the evaluation center every 1000 ms. Activate to retry now.';
  if (mode === 'live') {
    aria = 'Connection status: live. Polling every 1 second. Activate to refresh now.';
    title = `State link live · last sync ${relTime(new Date(lastSyncAt || Date.now()).toISOString())} · poll interval 1000 ms.`;
  } else if (mode === 'partial') {
    aria = 'Connection status: partial. State is live; the event tail is retrying. Activate to retry now.';
    title = lastError ? `State link live; event tail issue: ${lastError}` : 'State link live; event tail temporarily unavailable.';
  } else if (mode === 'offline') {
    aria = `Connection status: offline. Showing last-known data and retrying every second.${lastError ? ` Last error: ${lastError}.` : ''} Activate to retry now.`;
    title = lastError ? `Center offline: ${lastError} — showing last-known data. Retrying every 1000 ms.` : 'Center offline — showing last-known data. Retrying every 1000 ms.';
  } else if (mode === 'connecting') {
    aria = 'Connection status: connecting to the evaluation center.';
  }
  els.connPill.setAttribute('aria-label', aria);
  els.connPill.title = title;
}

function updateDemoBadge() {
  if (!els.demoBadge) return;
  els.demoBadge.hidden = !demoRequested;
  if (!demoRequested) return;
  const areas = effectiveState && effectiveState._demoAreas ? effectiveState._demoAreas : [];
  if (areas.length) {
    const labels = areas.map((area) => DEMO_AREA_LABELS[area] || area);
    els.demoBadge.title = `DEMO PREVIEW active. Synthetic fallback is shown only where live data is missing: ${labels.join(', ')}. Real snapshot data is preserved.`;
  } else {
    els.demoBadge.title = 'DEMO PREVIEW active. All panels currently contain live snapshot data; no synthetic fallback is in use.';
  }
}

function perfHoldIcon(held) {
  return icon(held ? 'lock' : 'unlock', 15);
}

function updatePerfHoldButton(eff) {
  if (!els.perfHoldBtn) return;
  const held = Boolean(eff.center.perfHold);
  els.perfHoldBtn.setAttribute('aria-pressed', held ? 'true' : 'false');
  els.perfHoldBtn.disabled = perfHoldPending;
  if (els.perfHoldState) els.perfHoldState.textContent = perfHoldPending ? '…' : (held ? 'HELD' : 'OPEN');
  if (els.perfHoldIcon) els.perfHoldIcon.innerHTML = perfHoldIcon(held);
  els.perfHoldBtn.setAttribute('aria-label', held ? 'Performance lock: held. Activate to release new performance jobs.' : 'Performance lock: open. Activate to hold new performance jobs.');
  els.perfHoldBtn.title = held ? 'Performance lock is held — performance jobs wait at the gate. Activate to release (POST /api/settings).' : 'Hold new performance jobs at the gate (POST /api/settings)';
}

function updateBrief(eff) {
  const mode = connectionMode();
  const jobs = eff.jobs;
  const runningPerf = jobs.filter((job) => jobLane(job) === 'performance' && job.status === 'running');
  const queuedPerf = jobs.filter((job) => jobLane(job) === 'performance' && job.status === 'queued');
  const qualityJobs = jobs.filter((job) => jobLane(job) === 'quality');
  const runningQuality = qualityJobs.filter((job) => job.status === 'running');
  const queuedQuality = qualityJobs.filter((job) => job.status === 'queued');
  const running = eff.summary.running;
  const queued = eff.summary.queued;
  const passed = eff.summary.passed;
  const failed = eff.summary.failed;
  const clients = eff.summary.activeClients;
  const held = Boolean(eff.center.perfHold);

  if (mode === 'offline' || (mode === 'connecting' && !realState && !demoRequested)) {
    if (mode === 'connecting') {
      if (els.briefCode) els.briefCode.textContent = 'ACQUIRING SIGNAL';
      if (els.briefTitle) els.briefTitle.textContent = 'Bringing mission control online.';
      if (els.briefSub) els.briefSub.textContent = 'Waiting for the first state snapshot from the evaluation center.';
    } else if (!everOnline && demoRequested && !realState) {
      if (els.briefCode) els.briefCode.textContent = 'DEMO PREVIEW // NO CENTER LINK';
      if (els.briefTitle) els.briefTitle.textContent = 'Previewing the validation window.';
      if (els.briefSub) els.briefSub.textContent = 'Preview data only · center link offline · retrying every second.';
    } else if (!everOnline && !realState) {
      if (els.briefCode) els.briefCode.textContent = 'DEGRADED LINK';
      if (els.briefTitle) els.briefTitle.textContent = 'Center link not established.';
      if (els.briefSub) els.briefSub.textContent = 'The board stays ready and retries every second. Start the evaluation server to begin.';
    } else {
      if (els.briefCode) els.briefCode.textContent = 'DEGRADED LINK // LAST KNOWN';
      if (els.briefTitle) els.briefTitle.textContent = 'Operating on last-known telemetry.';
      if (els.briefSub) els.briefSub.textContent = 'Center link offline · retrying every second · the board keeps its last verified snapshot.';
    }
    els.brief.classList.toggle('is-offline', mode === 'offline' && (everOnline || demoRequested || Boolean(realState)));
    return;
  }

  els.brief.classList.remove('is-offline');
  let code = 'VALIDATION WINDOW';
  let title = 'Validation window is quiet.';
  let sub = 'Queue is clear. Launch a safe demo or quality profile to begin.';

  if (held && runningPerf.length === 0) {
    code = 'PERF LOCK ENGAGED';
    title = 'Validation is holding at the gate.';
    sub = `Performance lock is engaged · ${queuedPerf.length} perf job${queuedPerf.length === 1 ? '' : 's'} waiting · parallel lanes remain available.`;
  } else if (runningPerf.length > 0) {
    const active = runningPerf[0];
    code = 'EXCLUSIVE COMPUTE';
    title = 'Performance lane has the floor.';
    sub = `${active.title} · exclusive GPU lock · ${queuedPerf.length} waiting at the gate${clients ? ` · ${clients} client link${clients === 1 ? '' : 's'} live` : ''}${held ? ' · perf hold engaged' : ''}.`;
  } else if (runningQuality.length > 0) {
    code = 'PARALLEL VERIFICATION';
    title = 'Verification is in flight.';
    sub = `${runningQuality.length} of ${eff.lanes.quality.capacity} quality slots engaged · ${queued} job${queued === 1 ? '' : 's'} waiting · ${clients} client link${clients === 1 ? '' : 's'} live.`;
  } else if (queued > 0) {
    code = 'QUEUE ARMED';
    title = 'Work is waiting for the lane.';
    sub = `${queued} job${queued === 1 ? '' : 's'} queued across the suite · performance lock ${held ? 'held' : 'open'}.`;
  } else if (clients > 0) {
    code = 'TELEMETRY NOMINAL';
    title = 'Client link is live and streaming.';
    sub = `${clients} client${clients === 1 ? '' : 's'} reporting · lanes quiet · awaiting the next benchmark.`;
  } else if (passed > 0 || failed > 0) {
    code = 'VALIDATION WINDOW';
    title = failed > 0 ? 'Evidence is in. One exception needs review.' : 'System nominal. Evidence is accumulating.';
    sub = `${passed} check${passed === 1 ? '' : 's'} cleared · ${failed} exception${failed === 1 ? '' : 's'} · performance lane ${held ? 'held' : 'open'}.`;
  } else if (failed > 0) {
    code = 'ATTENTION REQUIRED';
    title = 'An exception needs review.';
    sub = `${failed} failed job${failed === 1 ? '' : 's'} in the current window · open Suite / Jobs for details.`;
  }

  if (!realState && demoRequested) {
    sub = `Preview data only · ${sub}`;
  }
  if (els.briefCode) els.briefCode.textContent = code;
  if (els.briefTitle) els.briefTitle.textContent = title;
  if (els.briefSub) els.briefSub.textContent = sub;
}

function updateVitals(eff) {
  const s = eff.summary;
  if (els.vitalRunning) els.vitalRunning.textContent = String(s.running);
  if (els.vitalQueued) els.vitalQueued.textContent = String(s.queued);
  if (els.vitalPassed) els.vitalPassed.textContent = String(s.passed);
  if (els.vitalFailed) els.vitalFailed.textContent = String(s.failed);
  if (els.vitalClients) els.vitalClients.textContent = String(s.activeClients);
  if (els.vitalFailedWrap) els.vitalFailedWrap.classList.toggle('is-alert', s.failed > 0);
}

function updateHeaderMeta(eff) {
  if (els.app) {
    els.app.classList.toggle('is-offline', connectionMode() === 'offline');
    els.app.classList.toggle('is-demo', demoRequested);
  }
  updateConnectionPill();
  updateDemoBadge();
  updatePerfHoldButton(eff);
  const repo = String(eff.center.repoRoot || '').replace(/[\\/]+$/, '').split(/[\\/]/).pop() || 'EVAL-CENTER';
  const branch = eff.center.branch || '';
  if (els.repoBranch) els.repoBranch.textContent = branch ? `${repo} / ${branch}` : repo;
  if (els.centerVersion) els.centerVersion.textContent = eff.center.version ? `· CENTER v${eff.center.version}` : '';
  updateFullscreenButton();
}

/* --------------------------------------------------------------------------
   Tile construction
   -------------------------------------------------------------------------- */

function buildTiles() {
  els.board.innerHTML = '';
  for (const id of TILE_IDS) {
    const def = TILE_DEFS[id];
    const section = document.createElement('section');
    section.className = 'tile';
    section.id = `tile-${id}`;
    section.dataset.tile = id;
    section.dataset.size = layout.sizes[id] || 'compact';
    section.setAttribute('aria-labelledby', `tile-title-${id}`);

    const pauseButton = id === 'events'
      ? `<button class="tile__action" type="button" data-action="toggle-events" data-role="pause-btn" aria-pressed="false" aria-label="Pause event stream (Space)" title="Pause event stream (Space)">${icon('pause', 14)}</button>`
      : '';

    section.innerHTML = [
      '<header class="tile__head">',
      `<button class="drag-handle" type="button" draggable="true" data-drag-handle="${id}" aria-label="Reorder ${esc(def.title)}. Drag, or press arrow keys to move." title="Drag to reorder · arrow keys move">${GRIP_ICON}</button>`,
      `<span class="tile__index" aria-hidden="true">${def.num}</span>`,
      `<div class="tile__heading"><div class="tile__eyebrow">${esc(def.eyebrow)}</div><h2 class="tile__title" id="tile-title-${id}">${esc(def.title)}</h2></div>`,
      '<span class="tile__status" data-role="status" data-tone="muted"><span class="status-dot" aria-hidden="true"></span><span data-role="status-text">STANDBY</span></span>',
      '<div class="tile__actions">',
      pauseButton,
      `<button class="tile__action" type="button" data-action="resize" aria-label="Resize ${esc(def.title)}" title="Cycle tile size">${icon('resize', 14)}</button>`,
      `<button class="tile__action" type="button" data-action="maximize" aria-label="Maximize ${esc(def.title)}" aria-pressed="false" title="Maximize tile">${icon('maximize', 14)}</button>`,
      '</div>',
      '</header>',
      '<div class="tile__body" data-role="body"></div>',
    ].join('');

    tileEls[id] = section;
    els.board.appendChild(section);
  }
}

function updateTileControls(id) {
  const tile = tileEls[id];
  if (!tile) return;
  const def = TILE_DEFS[id];
  const sizeKey = layout.sizes[id] || 'compact';
  const size = SIZE_META[sizeKey];
  const nextKey = SIZE_ORDER[(SIZE_ORDER.indexOf(sizeKey) + 1) % SIZE_ORDER.length];
  const nextSize = SIZE_META[nextKey];
  const resizeBtn = tile.querySelector('[data-action="resize"]');
  if (resizeBtn) {
    resizeBtn.setAttribute('aria-label', `Resize ${def.title}. Current size ${size.label}, ${size.cols} by ${size.rows}. Activate for ${nextSize.label}, ${nextSize.cols} by ${nextSize.rows}.`);
    resizeBtn.title = `Size: ${size.label} (${size.cols}×${size.rows}) → ${nextSize.label} (${nextSize.cols}×${nextSize.rows})`;
  }
  const maxBtn = tile.querySelector('[data-action="maximize"]');
  if (maxBtn) {
    const isMax = maximizedId === id;
    maxBtn.setAttribute('aria-pressed', isMax ? 'true' : 'false');
    maxBtn.setAttribute('aria-label', isMax ? `Restore ${def.title}` : `Maximize ${def.title}`);
    maxBtn.title = isMax ? 'Restore tile (Esc)' : 'Maximize tile';
    maxBtn.innerHTML = icon(isMax ? 'restore' : 'maximize', 14);
  }
  const handle = tile.querySelector('[data-drag-handle]');
  if (handle) {
    handle.setAttribute('aria-label', `Reorder ${def.title}. Drag, or press arrow keys to move.`);
    handle.title = `Drag to reorder · arrow keys move · ${size.label} ${size.cols}×${size.rows}`;
  }
}

/* --------------------------------------------------------------------------
   Layout application, presets, resize, hide/show
   -------------------------------------------------------------------------- */

function applyLayout() {
  if (maximizedId && layout.hidden.includes(maximizedId)) restoreMaximized(false);
  const visible = layout.order.filter((id) => !layout.hidden.includes(id));
  const noTiles = visible.length === 0;
  if (noTiles && maximizedId) restoreMaximized(false);

  for (const id of layout.order) {
    const tile = tileEls[id];
    if (!tile) continue;
    tile.dataset.size = layout.sizes[id] || 'compact';
    tile.hidden = layout.hidden.includes(id);
    tile.setAttribute('aria-hidden', 'false');
    els.board.appendChild(tile);
    updateTileControls(id);
  }

  els.board.hidden = noTiles;
  els.boardEmpty.hidden = !noTiles;
  for (const tab of els.presetTabs) {
    tab.setAttribute('aria-pressed', tab.dataset.preset === layout.preset ? 'true' : 'false');
  }
  window.requestAnimationFrame(drawFpsChart);
}

function setPreset(name, { focus = false } = {}) {
  if (!PRESETS[name]) return;
  restoreMaximized(false);
  layout = freshLayout(name);
  saveLayout();
  applyLayout();
  announce(`${PRESETS[name].label} layout applied.`);
  if (focus) {
    const tab = els.presetTabs.find((item) => item.dataset.preset === name);
    if (tab) tab.focus({ preventScroll: true });
  }
}

function cycleTileSize(id) {
  if (!tileEls[id]) return;
  const current = layout.sizes[id] || 'compact';
  const next = SIZE_ORDER[(SIZE_ORDER.indexOf(current) + 1) % SIZE_ORDER.length];
  layout.sizes[id] = next;
  markLayoutCustom();
  saveLayout();
  applyLayout();
  const size = SIZE_META[next];
  announce(`${TILE_DEFS[id].title} resized to ${size.label}, ${size.cols} columns by ${size.rows} rows.`);
  const btn = tileEls[id].querySelector('[data-action="resize"]');
  if (btn) btn.focus({ preventScroll: true });
  window.requestAnimationFrame(drawFpsChart);
}

function setTileHidden(id, hidden) {
  if (!TILE_IDS.includes(id)) return;
  const set = new Set(layout.hidden);
  if (hidden) set.add(id);
  else set.delete(id);
  layout.hidden = TILE_IDS.filter((tileId) => set.has(tileId));
  markLayoutCustom();
  saveLayout();
  applyLayout();
  announce(`${TILE_DEFS[id].title} ${hidden ? 'hidden' : 'shown'}.`);
}

function renderLayoutDialog() {
  if (!els.layoutList) return;
  els.layoutList.innerHTML = layout.order.map((id) => {
    const def = TILE_DEFS[id];
    const isVisible = !layout.hidden.includes(id);
    const size = SIZE_META[layout.sizes[id] || 'compact'];
    return [
      `<label class="layout-row" for="layout-toggle-${id}">`,
      `<span class="layout-row__num" aria-hidden="true">${def.num}</span>`,
      `<span class="layout-row__copy"><span class="layout-row__title">${esc(def.title)}</span><span class="layout-row__meta">${esc(def.eyebrow)} · ${size.label} ${size.cols}×${size.rows}</span></span>`,
      `<input type="checkbox" id="layout-toggle-${id}" data-layout-toggle="${id}" ${isVisible ? 'checked' : ''}>`,
      '<span class="switch" aria-hidden="true"></span>',
      '</label>',
    ].join('');
  }).join('');
}

function openLayoutDialog() {
  if (!els.layoutDialog || els.layoutDialog.open) return;
  renderLayoutDialog();
  els.layoutDialog.showModal();
  syncDialogOpenClass();
}

function showAllTiles() {
  layout.hidden = [];
  markLayoutCustom();
  saveLayout();
  applyLayout();
  renderLayoutDialog();
  announce('All instrument tiles are visible.');
}

function resetLayout() {
  restoreMaximized(false);
  layout = freshLayout('overview');
  saveLayout();
  applyLayout();
  renderLayoutDialog();
  announce('Layout reset to Overview.');
}

/* --------------------------------------------------------------------------
   Maximize / restore
   -------------------------------------------------------------------------- */

function toggleMaximize(id) {
  if (maximizedId === id) {
    restoreMaximized(true);
    return;
  }
  if (maximizedId) restoreMaximized(false);
  if (!tileEls[id] || layout.hidden.includes(id)) return;
  lastFocusedBeforeMax = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  maximizedId = id;
  const tile = tileEls[id];
  tile.classList.add('tile--maximized');
  tile.dataset.max = 'true';
  for (const otherId of TILE_IDS) {
    if (otherId !== id && tileEls[otherId]) tileEls[otherId].inert = true;
  }
  if (els.maxBackdrop) els.maxBackdrop.hidden = false;
  document.body.classList.add('has-maximized');
  updateTileControls(id);
  window.requestAnimationFrame(() => {
    drawFpsChart();
    const btn = tile.querySelector('[data-action="maximize"]');
    if (btn) btn.focus({ preventScroll: true });
  });
  announce(`${TILE_DEFS[id].title} maximized. Press Escape to restore.`);
}

function restoreMaximized(restoreFocus = true) {
  if (!maximizedId) return;
  const id = maximizedId;
  const tile = tileEls[id];
  if (tile) {
    tile.classList.remove('tile--maximized');
    delete tile.dataset.max;
    updateTileControls(id);
  }
  for (const tileId of TILE_IDS) {
    if (tileEls[tileId]) tileEls[tileId].inert = false;
  }
  if (els.maxBackdrop) els.maxBackdrop.hidden = true;
  document.body.classList.remove('has-maximized');
  maximizedId = null;
  window.requestAnimationFrame(drawFpsChart);
  if (restoreFocus) {
    const target = (tile && tile.querySelector('[data-action="maximize"]')) || lastFocusedBeforeMax;
    if (target && typeof target.focus === 'function') target.focus({ preventScroll: true });
    announce(`${TILE_DEFS[id].title} restored.`);
  }
  lastFocusedBeforeMax = null;
}

/* --------------------------------------------------------------------------
   01 · Live client
   -------------------------------------------------------------------------- */

function renderLive(eff) {
  const tile = tileEls.live;
  if (!tile) return;
  const media = sortedMedia(eff.media);
  const clients = [...eff.clients].sort((a, b) => (Number(b.running) - Number(a.running)) || ((parseTime(b.updatedAt) ?? 0) - (parseTime(a.updatedAt) ?? 0)));
  const lead = clients.find((client) => client.running) || clients[0] || null;
  const hero = media[0] || null;
  const stale = !online && !demoRequested && Boolean(lead || hero);

  let visual = '';
  if (hero) {
    const pillLabel = lead && lead.running
      ? (stale ? `LAST KNOWN · ${lead.tag || lead.name}` : `CLIENT LIVE · ${lead.tag || lead.name}`)
      : 'LAST CAPTURE ON RECORD';
    const pillClass = stale ? 'live-pill live-pill--stale' : (lead && lead.running ? 'live-pill' : 'live-pill live-pill--muted');
    const pillDot = lead && lead.running && !stale ? ' live-pill__dot' : ' live-pill__dot live-pill__dot--static';
    visual = [
      `<button class="live-visual" type="button" data-action="open-lightbox" data-media-id="${esc(hero.id)}" aria-label="Open the latest client capture in the frame inspector: ${esc(hero.label)}" title="Open frame in the inspector">`,
      `<img src="${esc(safeMediaUrl(hero.url))}" alt="${esc(hero.label || 'Latest client capture')}" draggable="false">`,
      '<span class="live-visual__top">',
      `<span class="${pillClass}"><span class="${pillDot}" aria-hidden="true"></span><span>${esc(pillLabel)}</span></span>`,
      `<span class="live-visual__expand" aria-hidden="true">${icon('resize', 13)}</span>`,
      '</span>',
      '<span class="live-visual__bottom">',
      `<span class="live-visual__label">${esc(hero.label)}</span>`,
      `<span class="live-visual__time">${esc(relTime(hero.capturedAt))} · ${esc(hero.source || 'artifact')}</span>`,
      '</span>',
      '</button>',
    ].join('');
  } else {
    const hasClient = Boolean(lead && lead.running);
    visual = [
      '<div class="live-visual live-visual--empty" role="img" aria-label="No live client frame available">',
      '<span class="live-empty__reticle" aria-hidden="true"></span>',
      `<span class="live-empty__title">${hasClient ? 'Awaiting frame capture' : 'No client telemetry'}</span>`,
      `<span class="live-empty__copy">${hasClient ? 'The client link is active. The newest verified frame will land here automatically.' : 'Launch a playable or performance profile to arm the telemetry link. The first captured frame will appear here.'}</span>`,
      '</div>',
    ].join('');
  }

  const rawFps = lead ? num(lead.fps, null) : null;
  const rawPresented = lead ? num(lead.presentedFps, null) : null;
  const uplift = rawFps !== null && rawFps > 0 && rawPresented !== null
    ? rawPresented / rawFps
    : (lead ? num(lead.uplift, null) : null);
  const guard = lead ? (lead.guard || 'unknown') : 'no link';
  const guardClass = lead ? guardTone(lead.guard) : 'none';
  const guardExtra = guardClass === 'warn' ? ' is-warn' : guardClass === 'bad' ? ' is-bad' : guardClass === 'neutral' ? ' is-neutral' : '';
  const upliftText = uplift === null ? '—' : `${uplift.toFixed(2)}×`;
  const upliftWarn = uplift !== null && uplift < 1.25 && lead && lead.running;

  const metaLeft = lead
    ? `<b>${esc(lead.name)}</b><span class="sep">·</span><span>PID ${lead.pid !== null ? esc(lead.pid) : '—'}</span><span class="sep">·</span><span>${esc(lead.tag || 'untagged')}</span>`
    : 'NO CLIENT ATTACHED';
  const metaRight = lead
    ? `UPDATED ${esc(relTime(lead.updatedAt))}${clients.length > 1 ? ` · ${clients.length} LINKS` : ''}`
    : 'TELEMETRY STANDBY';

  const html = [
    '<div class="live">',
    '<div class="live-main">',
    visual,
    '<div class="live-metrics">',
    `<div class="live-metric"><span class="live-metric__label">Rendered</span><div class="live-metric__value"><span>${fmtNumber(rawFps, 1)}</span><small>FPS</small></div></div>`,
    `<div class="live-metric live-metric--presented"><span class="live-metric__label">Presented</span><div class="live-metric__value"><span>${fmtNumber(rawPresented, 1)}</span><small>FPS</small></div></div>`,
    `<div class="live-metric live-metric--uplift"><span class="live-metric__label">FG uplift</span><div class="live-metric__value${upliftWarn ? ' is-warn' : ''}"><span>${esc(upliftText)}</span></div></div>`,
    `<div class="live-metric"><span class="live-metric__label">Guard</span><span class="guard-pill${guardExtra}" title="Frame generation guard state"><span class="guard-pill__dot" aria-hidden="true"></span>${esc(guard)}</span></div>`,
    '</div>',
    '</div>',
    `<div class="live-meta"><span class="live-meta__id">${metaLeft}</span><span class="live-meta__age">${esc(metaRight)}</span></div>`,
    '</div>',
  ].join('');
  setTileBody('live', html);

  if (stale) setTileStatus('live', 'STALE', 'warn');
  else if (lead && lead.running) setTileStatus('live', 'STREAMING', 'ok');
  else if (hero) setTileStatus('live', 'LAST CAPTURE', 'muted');
  else setTileStatus('live', 'NO SIGNAL', 'muted');
}

/* --------------------------------------------------------------------------
   02 · Performance lane + canvas sparkline
   -------------------------------------------------------------------------- */

function drawFpsChart() {
  const canvas = document.getElementById('fps-chart');
  if (!canvas) return;
  const rect = canvas.getBoundingClientRect();
  if (rect.width < 20 || rect.height < 12) return;
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const pixelWidth = Math.max(1, Math.round(rect.width * dpr));
  const pixelHeight = Math.max(1, Math.round(rect.height * dpr));
  if (canvas.width !== pixelWidth) canvas.width = pixelWidth;
  if (canvas.height !== pixelHeight) canvas.height = pixelHeight;

  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, rect.width, rect.height);

  const w = rect.width;
  const h = rect.height;
  const pad = { left: 3, right: 5, top: 7, bottom: 15 };
  const plotW = Math.max(1, w - pad.left - pad.right);
  const plotH = Math.max(1, h - pad.top - pad.bottom);
  const baseline = pad.top + plotH;
  const data = fpsChartData.filter((value) => Number.isFinite(value));

  ctx.save();
  ctx.lineWidth = 1;
  ctx.strokeStyle = 'rgba(151, 178, 204, 0.10)';
  ctx.beginPath();
  for (let i = 0; i <= 3; i += 1) {
    const y = Math.round(pad.top + (plotH * i) / 3) + 0.5;
    ctx.moveTo(pad.left, y);
    ctx.lineTo(pad.left + plotW, y);
  }
  ctx.stroke();
  ctx.strokeStyle = 'rgba(151, 178, 204, 0.2)';
  ctx.beginPath();
  ctx.moveTo(pad.left, Math.round(baseline) + 0.5);
  ctx.lineTo(pad.left + plotW, Math.round(baseline) + 0.5);
  ctx.stroke();

  if (data.length === 0) {
    ctx.fillStyle = 'rgba(123, 147, 170, 0.55)';
    ctx.font = '9px "Cascadia Mono", Consolas, monospace';
    ctx.textAlign = 'left';
    ctx.fillText('NO SAMPLES', pad.left + 2, pad.top + 12);
    ctx.restore();
    return;
  }

  const minRaw = Math.min(...data);
  const maxRaw = Math.max(...data);
  const span = Math.max(1, maxRaw - minRaw);
  const padValue = span * 0.14;
  const minVal = minRaw - padValue;
  const maxVal = maxRaw + padValue;
  const xFor = (index) => pad.left + (data.length === 1 ? plotW / 2 : (index / (data.length - 1)) * plotW);
  const yFor = (value) => pad.top + plotH - ((value - minVal) / Math.max(0.0001, maxVal - minVal)) * plotH;

  const points = data.map((value, index) => ({ x: xFor(index), y: yFor(value) }));
  const tracePath = () => {
    ctx.beginPath();
    ctx.moveTo(points[0].x, points[0].y);
    for (let i = 1; i < points.length; i += 1) {
      const prev = points[i - 1];
      const current = points[i];
      const midX = (prev.x + current.x) / 2;
      ctx.bezierCurveTo(midX, prev.y, midX, current.y, current.x, current.y);
    }
  };

  const fill = ctx.createLinearGradient(0, pad.top, 0, baseline);
  fill.addColorStop(0, 'rgba(255, 106, 53, 0.30)');
  fill.addColorStop(0.6, 'rgba(255, 106, 53, 0.07)');
  fill.addColorStop(1, 'rgba(255, 106, 53, 0)');
  tracePath();
  ctx.lineTo(points[points.length - 1].x, baseline);
  ctx.lineTo(points[0].x, baseline);
  ctx.closePath();
  ctx.fillStyle = fill;
  ctx.fill();

  const line = ctx.createLinearGradient(pad.left, 0, pad.left + plotW, 0);
  line.addColorStop(0, '#ff955d');
  line.addColorStop(0.55, '#ff7a43');
  line.addColorStop(1, '#ffb06f');
  tracePath();
  ctx.strokeStyle = line;
  ctx.lineWidth = 1.8;
  ctx.lineJoin = 'round';
  ctx.lineCap = 'round';
  ctx.shadowColor = 'rgba(255, 106, 53, 0.38)';
  ctx.shadowBlur = 7;
  ctx.stroke();
  ctx.shadowBlur = 0;

  const last = points[points.length - 1];
  ctx.beginPath();
  ctx.arc(last.x, last.y, 2.6, 0, Math.PI * 2);
  ctx.fillStyle = '#ffd0ad';
  ctx.fill();
  ctx.beginPath();
  ctx.arc(last.x, last.y, 5.2, 0, Math.PI * 2);
  ctx.strokeStyle = 'rgba(255, 144, 93, 0.36)';
  ctx.lineWidth = 1;
  ctx.stroke();

  ctx.fillStyle = 'rgba(128, 150, 173, 0.72)';
  ctx.font = '8px "Cascadia Mono", Consolas, monospace';
  ctx.textBaseline = 'alphabetic';
  ctx.textAlign = 'left';
  ctx.fillText(`${minRaw.toFixed(1)}`, pad.left + 2, h - 3);
  ctx.textAlign = 'right';
  ctx.fillText(`${maxRaw.toFixed(1)} FPS`, pad.left + plotW, h - 3);
  ctx.restore();
}

function renderPerformance(eff) {
  const tile = tileEls.performance;
  if (!tile) return;
  const perfJobs = eff.jobs.filter((job) => jobLane(job) === 'performance');
  const running = perfJobs.filter((job) => job.status === 'running').sort((a, b) => (parseTime(a.startedAt) ?? 0) - (parseTime(b.startedAt) ?? 0));
  const queued = perfJobs.filter((job) => job.status === 'queued').sort((a, b) => (parseTime(a.createdAt) ?? 0) - (parseTime(b.createdAt) ?? 0));
  const finished = perfJobs.filter((job) => ['passed', 'failed', 'cancelled'].includes(job.status)).sort((a, b) => (parseTime(b.finishedAt) ?? 0) - (parseTime(a.finishedAt) ?? 0));
  const last = finished[0] || null;
  const active = running[0] || null;
  const held = Boolean(eff.center.perfHold);
  const mode = active ? 'active' : (held ? 'held' : 'open');
  const banner = mode === 'active'
    ? { cls: 'lane-banner lane-banner--active', icon: 'lock', eyebrow: held ? 'EXCLUSIVE COMPUTE · HOLD ON NEW WORK' : 'EXCLUSIVE COMPUTE · GPU LANE', title: 'LOCK HELD — EXECUTION IN FLIGHT' }
    : mode === 'held'
      ? { cls: 'lane-banner lane-banner--held', icon: 'lock', eyebrow: 'EXCLUSIVE COMPUTE · GATE CLOSED', title: 'PERF HOLD — INGRESS WAITING' }
      : { cls: 'lane-banner lane-banner--open', icon: 'unlock', eyebrow: 'EXCLUSIVE COMPUTE · GPU LANE', title: 'LOCK OPEN — LANE AVAILABLE' };

  const fps = eff.metrics.fps.filter((value) => Number.isFinite(value));
  fpsChartData = fps;
  const latestFps = fps.length ? fps[fps.length - 1] : null;
  const meanFps = fps.length ? fps.reduce((total, value) => total + value, 0) / fps.length : null;
  const peakFps = fps.length ? Math.max(...fps) : null;
  const gpuSeries = eff.metrics.gpuFrameMs.filter((value) => Number.isFinite(value));
  const latestGpu = gpuSeries.length ? gpuSeries[gpuSeries.length - 1] : null;
  fpsChartAria = fps.length
    ? `Rendered frame rate chart for the performance lane. ${fps.length} samples. Latest ${latestFps.toFixed(1)} frames per second, mean ${meanFps.toFixed(1)}, peak ${peakFps.toFixed(1)}.`
    : 'Rendered frame rate chart for the performance lane. No samples yet.';

  let footer = '';
  if (active) {
    const pct = jobProgress(active);
    const elapsed = jobElapsedSeconds(active);
    const footLeft = `${esc(active.id || 'performance')}${active.tags && active.tags.length ? ` · ${esc(active.tags.slice(0, 3).join(' · '))}` : ''}`;
    footer = [
      '<div class="perf-active">',
      '<div class="perf-active__top">',
      `<div class="perf-active__name"><span class="status-dot" style="color:var(--accent)" aria-hidden="true"></span><span title="${esc(active.title)}">${esc(active.title)}</span></div>`,
      `<span class="perf-active__meta">${pct === null ? 'RUNNING' : `${Math.round(pct)}%`} · ${esc(fmtDuration(elapsed))}</span>`,
      '</div>',
      progressMarkup(active, { label: `Performance lane progress for ${active.title}` }),
      `<div class="perf-active__foot"><span title="${esc(footLeft)}">${footLeft}</span>${queued.length ? `<span class="is-queued">+${queued.length} QUEUED${held ? ' · HOLD' : ''}</span>` : (held ? '<span class="is-queued">HOLD ON</span>' : '<span>EXCLUSIVE</span>')}</div>`,
      '</div>',
    ].join('');
  } else if (held) {
    footer = [
      '<div class="perf-active perf-active--idle">',
      '<div class="perf-active__top">',
      '<div class="perf-active__name perf-active__name--idle"><span class="status-dot" style="color:var(--amber)" aria-hidden="true"></span><span>Gate held — new performance jobs wait</span></div>',
      `<span class="perf-active__meta">${queued.length} WAITING</span>`,
      '</div>',
      `<div class="perf-active__foot"><span>${last ? `LAST: ${esc(last.title)}` : 'NO RECENT PERFORMANCE RUN'}</span><span class="is-queued">HOLD ON</span></div>`,
      '</div>',
    ].join('');
  } else if (queued.length > 0) {
    footer = [
      '<div class="perf-active perf-active--idle">',
      '<div class="perf-active__top">',
      `<div class="perf-active__name perf-active__name--idle"><span class="status-dot" style="color:#93a9be" aria-hidden="true"></span><span title="${esc(queued[0].title)}">Next: ${esc(queued[0].title)}</span></div>`,
      `<span class="perf-active__meta">${queued.length} QUEUED</span>`,
      '</div>',
      '<div class="perf-active__foot"><span>Waiting for the scheduler to grant the exclusive lock.</span><span class="is-queued">PENDING</span></div>',
      '</div>',
    ].join('');
  } else {
    footer = [
      '<div class="perf-active perf-active--idle">',
      '<div class="perf-active__top">',
      '<div class="perf-active__name perf-active__name--idle"><span class="status-dot" style="color:var(--teal)" aria-hidden="true"></span><span>Lane clear — no performance job in flight</span></div>',
      '<span class="perf-active__meta">OPEN</span>',
      '</div>',
      `<div class="perf-active__foot"><span>${last ? `LAST: ${esc(last.title)}` : 'NO RECENT PERFORMANCE RUN'}</span><span class="is-open">READY</span></div>`,
      '</div>',
    ].join('');
  }

  const html = [
    '<div class="perf">',
    `<div class="${banner.cls}" role="status" aria-label="Performance lane ${mode === 'active' ? 'locked by a running job' : mode === 'held' ? 'held by the performance lock' : 'open'}">`,
    `<span class="lane-banner__icon" aria-hidden="true">${icon(banner.icon, 15)}</span>`,
    `<div class="lane-banner__copy"><span class="lane-banner__eyebrow">${banner.eyebrow}</span><span class="lane-banner__title">${banner.title}</span></div>`,
    `<div class="lane-banner__occ" aria-hidden="true"><b>${running.length}/${eff.lanes.performance.capacity || 1}</b><span>LOCK OCCUPANCY</span></div>`,
    '</div>',
    '<div class="perf-chart">',
    '<div class="chart-head">',
    `<div class="chart-head__left"><span class="chart-head__eyebrow">RENDERED FRAME RATE · ROLLING SERIES</span><div class="chart-head__value"><strong>${fmtNumber(latestFps, 1)}</strong><small>FPS</small></div></div>`,
    `<div class="chart-head__stats"><div>MEAN<b>${fmtNumber(meanFps, 1)}</b></div><div>PEAK<b>${fmtNumber(peakFps, 1)}</b></div><div>GPU FRAME<b>${latestGpu === null ? '—' : `${fmtNumber(latestGpu, 1)} ms`}</b></div></div>`,
    '</div>',
    `<div class="chart-canvas-wrap" role="img" aria-label="${esc(fpsChartAria)}"><canvas id="fps-chart" aria-hidden="true"></canvas>${fps.length === 0 ? '<div class="chart-empty">Awaiting frame samples · the trace arms on the first metric</div>' : ''}</div>`,
    '</div>',
    footer,
    '</div>',
  ].join('');
  setTileBody('performance', html);

  if (mode === 'active') setTileStatus('performance', 'LOCKED', 'active');
  else if (mode === 'held') setTileStatus('performance', 'HELD', 'warn');
  else setTileStatus('performance', 'OPEN', 'ok');

  window.requestAnimationFrame(drawFpsChart);
}

/* --------------------------------------------------------------------------
   03 · Quality lane
   -------------------------------------------------------------------------- */

function renderQuality(eff) {
  const tile = tileEls.quality;
  if (!tile) return;
  const capacity = clamp(eff.lanes.quality.capacity || eff.summary.qualitySlots || 2, 1, 6);
  const qJobs = eff.jobs.filter((job) => jobLane(job) === 'quality');
  const running = qJobs.filter((job) => job.status === 'running').sort((a, b) => (parseTime(a.startedAt) ?? 0) - (parseTime(b.startedAt) ?? 0));
  const queued = qJobs.filter((job) => job.status === 'queued');
  const finished = qJobs.filter((job) => ['passed', 'failed', 'cancelled'].includes(job.status));
  const cards = sortJobsForQuality(qJobs);

  const slots = [];
  for (let i = 0; i < capacity; i += 1) {
    const job = running[i];
    if (job) {
      const pct = jobProgress(job);
      const label = pct === null ? 'ACTIVE' : `${Math.round(pct)}%`;
      slots.push([
        '<div class="slot slot--busy" role="listitem">',
        `<div class="slot__top"><span class="slot__label"><span class="slot__pulse" aria-hidden="true"></span>SLOT ${pad2(i + 1)}</span><span>${label}</span></div>`,
        `<div class="slot__name" title="${esc(job.title)}">${esc(job.title)}</div>`,
        progressMarkup(job, { teal: true, label: `Quality slot ${i + 1} progress for ${job.title}` }),
        '</div>',
      ].join(''));
    } else {
      slots.push([
        '<div class="slot slot--empty" role="listitem">',
        `<div class="slot__top"><span class="slot__label">SLOT ${pad2(i + 1)}</span><span>STANDBY</span></div>`,
        '<div class="slot__empty-copy"><span class="slot__empty-dot" aria-hidden="true"></span>Awaiting assignment</div>',
        '</div>',
      ].join(''));
    }
  }

  const cardsHtml = cards.length === 0
    ? emptyNote('No quality jobs in view', 'Quality and parity work will appear here as it enters the parallel lane.')
    : cards.map((job) => {
      const pct = jobProgress(job);
      const status = job.status;
      return [
        `<article class="qcard qcard--${status}" aria-label="${esc(job.title)}, ${esc(status)}">`,
        '<div class="qcard__top">',
        `<span class="qcard__name" title="${esc(job.title)}">${esc(job.title)}</span>`,
        `<span class="qcard__state qcard__state--${status}"><span class="status-dot" aria-hidden="true"></span>${esc(status)}</span>`,
        '</div>',
        '<div class="qcard__meta">',
        `<div class="qcard__left"><span class="kind-chip kind-chip--${esc(job.kind)}">${esc(job.kind)}</span><span class="qcard__id" title="${esc(job.id)}">${esc(job.id || 'unassigned')}</span></div>`,
        `<span class="qcard__time">${esc(jobTimingLabel(job))}</span>`,
        '</div>',
        status === 'running' ? progressMarkup(job, { teal: true, label: `Progress for ${job.title}` }) : '',
        '</article>',
      ].join('');
    }).join('');

  const summary = [
    '<div class="quality-summary">',
    `<span>RUNNING <b>${running.length}</b></span>`,
    `<span>CAPACITY <b>${capacity}</b></span>`,
    `<span>QUEUED <b>${queued.length}</b></span>`,
    `<span>FINISHED <b>${finished.length}</b></span>`,
    `<span class="quality-summary__idle">${running.length === 0 ? 'LANE ON STANDBY' : (running.length >= capacity ? 'ALL SLOTS ENGAGED' : `${capacity - running.length} SLOT${capacity - running.length === 1 ? '' : 'S'} IDLE`)}</span>`,
    '</div>',
  ].join('');

  const html = [
    '<div class="quality">',
    `<div class="slot-rack" style="--slots:${capacity}" role="list" aria-label="Quality lane slots">${slots.join('')}</div>`,
    summary,
    `<div class="quality-jobs" data-scroll-key="quality-jobs">${cardsHtml}</div>`,
    '</div>',
  ].join('');
  setTileBody('quality', html);

  setTileStatus('quality', `${running.length}/${capacity} OCCUPIED`, running.length > 0 ? 'ok' : 'muted');
}

/* --------------------------------------------------------------------------
   04 · Benchmark runs
   -------------------------------------------------------------------------- */

function renderBenchmarks(eff) {
  const tile = tileEls.benchmarks;
  if (!tile) return;
  const runs = [...eff.runs].sort((a, b) => (parseTime(b.finishedAt) ?? 0) - (parseTime(a.finishedAt) ?? 0));
  let passCount = 0;
  let failCount = 0;
  for (const run of runs) {
    const verdict = runVerdict(run);
    if (verdict === 'pass') passCount += 1;
    else if (verdict === 'fail') failCount += 1;
  }

  let html = '';
  if (runs.length === 0) {
    html = `<div class="runs">${emptyNote('No factory runs on record', 'Completed benchmark and verification reports will be listed here automatically.')}</div>`;
  } else {
    const rows = runs.map((run) => {
      const verdict = runVerdict(run);
      const age = relTime(run.finishedAt);
      const aria = `${run.runId}, ${run.tier} tier, ${verdict === 'pass' ? 'passed' : verdict === 'fail' ? 'failed' : 'completed'}, duration ${fmtDuration(run.durationSec)}, finished ${age}`;
      return [
        `<div class="run-row ${verdict === 'fail' ? 'run-row--fail' : ''}" role="row" aria-label="${esc(aria)}" title="${esc(`${run.runId} · ${run.tier} · ${verdict.toUpperCase()}${run.reportPath ? ` · ${run.reportPath}` : ''}`)}">`,
        '<span class="run-row__dot" aria-hidden="true"></span>',
        `<span class="run-row__id" role="cell">${esc(run.runId || 'RUN')}</span>`,
        `<span class="run-row__tier" role="cell">${esc(run.tier || 'run')}</span>`,
        `<span class="run-row__dur" role="cell">${esc(fmtDuration(run.durationSec))}</span>`,
        `<span class="run-row__age" role="cell">${esc(age)}</span>`,
        '</div>',
      ].join('');
    }).join('');
    html = [
      '<div class="runs">',
      '<div class="runs-summary">',
      `<span class="runs-summary__count"><b>${passCount}</b> PASS</span>`,
      `<span class="runs-summary__fail ${failCount === 0 ? 'is-zero' : ''}"><b>${failCount}</b> FAIL</span>`,
      '<span class="runs-summary__spacer"></span>',
      `<span class="runs-summary__latest">${runs.length} ON RECORD</span>`,
      '</div>',
      '<div class="runs-table" role="table" aria-label="Factory benchmark runs" data-scroll-key="runs-table">',
      '<div class="runs-head" role="row"><span role="columnheader">ST</span><span role="columnheader">Run ID</span><span role="columnheader">Tier</span><span role="columnheader">Dur</span><span role="columnheader">Age</span></div>',
      rows,
      '</div>',
      '</div>',
    ].join('');
  }
  setTileBody('benchmarks', html);

  if (runs.length === 0) setTileStatus('benchmarks', 'NO RUNS', 'muted');
  else if (failCount > 0) setTileStatus('benchmarks', `${runs.length} RUNS`, 'warn');
  else setTileStatus('benchmarks', `${runs.length} RUNS`, 'ok');
}

/* --------------------------------------------------------------------------
   05 · Agents / workstreams
   -------------------------------------------------------------------------- */

function renderAgents(eff) {
  const tile = tileEls.agents;
  if (!tile) return;
  const stateRank = { active: 0, building: 1, idle: 2 };
  const workers = [...eff.workers].sort((a, b) => (stateRank[a.status] ?? 3) - (stateRank[b.status] ?? 3));

  let html = '';
  if (workers.length === 0) {
    html = `<div class="workers">${emptyNote('No workstream telemetry', 'Parallel worktrees and worker envelopes will show up here once they are advertised to the center.')}</div>`;
  } else {
    const cards = workers.map((worker) => {
      const label = `${worker.id}, ${worker.status}, branch ${worker.branch || 'detached'}, ${worker.dirty > 0 ? `${worker.dirty} uncommitted changes` : 'working tree clean'}`;
      return [
        `<article class="worker worker--${esc(worker.status)}" aria-label="${esc(label)}" title="${esc(worker.path || worker.id)}">`,
        '<div class="worker__top">',
        `<span class="worker__id"><span class="worker__dot" aria-hidden="true"></span><span>${esc(worker.id)}</span></span>`,
        `<span class="worker__state">${esc(worker.status)}</span>`,
        '</div>',
        `<div class="worker__branch">${icon('branch', 10)}<span title="${esc(worker.branch || 'detached HEAD')}">${esc(worker.branch || 'detached HEAD')}</span></div>`,
        '<div class="worker__bottom">',
        `<span class="dirty-chip ${worker.dirty > 0 ? 'dirty-chip--dirty' : ''}">${worker.dirty > 0 ? `${esc(worker.dirty)} dirty` : 'clean'}</span>`,
        `<span class="worker__hash">${esc(worker.lastCommit || '—')}</span>`,
        '</div>',
        '</article>',
      ].join('');
    }).join('');
    html = `<div class="workers"><div class="workers-grid" data-scroll-key="workers-grid">${cards}</div></div>`;
  }
  setTileBody('agents', html);

  const active = workers.filter((worker) => worker.status !== 'idle').length;
  setTileStatus('agents', `${workers.length} ATTACHED`, active > 0 ? 'ok' : (workers.length ? 'muted' : 'muted'));
}

/* --------------------------------------------------------------------------
   06 · Artifacts
   -------------------------------------------------------------------------- */

function renderArtifacts(eff) {
  const tile = tileEls.artifacts;
  if (!tile) return;
  const media = sortedMedia(eff.media);
  let html = '';
  if (media.length === 0) {
    html = `<div class="artifacts">${emptyNote('No captures on disk yet', 'Verified client frames and benchmark artifacts will appear here as they are published.')}</div>`;
  } else {
    const items = media.map((item, index) => [
      `<button class="artifact" type="button" data-action="open-lightbox" data-media-id="${esc(item.id)}" aria-label="Open artifact ${index + 1} of ${media.length}: ${esc(item.label)}, captured ${esc(relTime(item.capturedAt))}" title="Open ${esc(item.label)} in the frame inspector">`,
      `<img src="${esc(safeMediaUrl(item.url))}" alt="" loading="lazy" draggable="false">`,
      `<span class="artifact__index" aria-hidden="true">F${pad2(index + 1)}</span>`,
      '<span class="artifact__copy">',
      `<span class="artifact__label">${esc(item.label)}</span>`,
      `<span class="artifact__age">${esc(relTime(item.capturedAt))}</span>`,
      '</span>',
      '</button>',
    ].join('')).join('');
    html = `<div class="artifacts"><div class="artifact-strip" data-scroll-key="artifacts-strip" aria-label="Artifact gallery">${items}</div></div>`;
  }
  setTileBody('artifacts', html);
  setTileStatus('artifacts', media.length ? `${media.length} FILES` : 'NO FILES', media.length ? 'ok' : 'muted');
}

/* --------------------------------------------------------------------------
   07 · Event stream
   -------------------------------------------------------------------------- */

function feedSignature(events) {
  if (!events.length) return '0';
  const first = events[0];
  const last = events[events.length - 1];
  return `${events.length}:${first.seq ?? ''}:${first.ts}:${last.seq ?? ''}:${last.ts}:${last.message.length}`;
}

function pendingEventCount(events) {
  if (!eventsPaused || !pausedSnapshot) return 0;
  return events.filter((event) => {
    if (event._local) return (parseTime(event.ts) ?? 0) > pausedAt;
    return Number.isFinite(event.seq) ? event.seq > pausedSeenSeq : false;
  }).length;
}

function feedToolbarMarkup(events, displayCount, pending) {
  return [
    '<div class="feed-toolbar">',
    '<div class="feed-toolbar__left">',
    `<span class="feed-status ${eventsPaused ? 'feed-status--paused' : ''}"><span class="feed-status__dot" aria-hidden="true"></span>${eventsPaused ? 'PAUSED' : 'LIVE FEED'}</span>`,
    `<button class="feed-pause-inline" type="button" data-action="toggle-events" aria-pressed="${eventsPaused ? 'true' : 'false'}" aria-label="${eventsPaused ? 'Resume event stream' : 'Pause event stream'} (Space)" title="${eventsPaused ? 'Resume the event feed (Space)' : 'Pause event intake and hold the feed in place (Space)'}">${icon(eventsPaused ? 'play' : 'pause', 11)}<span>${eventsPaused ? 'Resume' : 'Pause'}</span><kbd>Space</kbd></button>`,
    `<span class="feed-new ${pending > 0 ? 'is-visible' : ''}" data-role="feed-new">+${pending} NEW</span>`,
    '</div>',
    `<div class="feed-toolbar__right">${displayCount} / ${events.length} EVENTS · AUTO-SCROLL ${eventsPaused ? 'OFF' : 'ON'}</div>`,
    '</div>',
  ].join('');
}

function eventRowsMarkup(events) {
  return events.map((event) => {
    const level = normalizeLevel(event.level);
    const levelLabel = LEVEL_LABELS[level] || 'INFO';
    return [
      `<div class="event-row event-row--${level}" role="listitem">`,
      `<span class="ev-time" title="${esc(event.ts)}">${esc(formatEventTime(event.ts))}</span>`,
      `<span class="ev-level ev-level--${level}">${levelLabel}</span>`,
      `<span class="ev-source" title="${esc(event.source)}">${esc(event.source || 'system')}</span>`,
      `<span class="ev-msg" title="${esc(event.message)}"><span class="ev-msg__marker" aria-hidden="true">›</span>${esc(event.message)}</span>`,
      '</div>',
    ].join('');
  }).join('');
}

function updatePauseButtons() {
  const tile = tileEls.events;
  if (!tile) return;
  const btn = tile.querySelector('[data-role="pause-btn"]');
  if (!btn) return;
  btn.setAttribute('aria-pressed', eventsPaused ? 'true' : 'false');
  btn.setAttribute('aria-label', eventsPaused ? 'Resume event stream (Space)' : 'Pause event stream (Space)');
  btn.title = eventsPaused ? 'Resume event stream (Space)' : 'Pause event stream (Space)';
  btn.innerHTML = icon(eventsPaused ? 'play' : 'pause', 14);
}

function renderEvents(eff) {
  const tile = tileEls.events;
  if (!tile) return;
  const body = tile.querySelector('[data-role="body"]');
  if (!body) return;
  const allEvents = eff.events;
  const pending = pendingEventCount(allEvents);
  const existingFeed = body.querySelector('.feed');
  const hasFeed = Boolean(existingFeed);

  // While paused, keep the frozen log rows and scroll position untouched; only update the toolbar.
  if (eventsPaused && pausedSnapshot !== null && hasFeed) {
    const displayCount = pausedSnapshot.length;
    existingFeed.classList.add('is-frozen');
    const toolbar = body.querySelector('.feed-toolbar');
    if (toolbar) toolbar.outerHTML = feedToolbarMarkup(allEvents, displayCount, pending);
    setTileStatus('events', 'PAUSED', 'warn');
    updatePauseButtons();
    return;
  }

  const displayEvents = eventsPaused && pausedSnapshot !== null ? pausedSnapshot : allEvents.slice(-160);
  const signature = feedSignature(displayEvents);
  const isInitial = body.dataset.feedSignature === undefined;
  const changed = body.dataset.feedSignature !== signature;
  const refocusFeed = Boolean(existingFeed && document.activeElement === existingFeed);
  const toolbarHtml = feedToolbarMarkup(allEvents, displayEvents.length, pending);
  const feedHtml = displayEvents.length > 0
    ? `<div class="feed ${eventsPaused ? 'is-frozen' : ''}" data-role="feed" data-scroll-key="feed" data-focus-key="event-feed" role="log" aria-label="Evaluation event stream" aria-live="off" tabindex="0">${eventRowsMarkup(displayEvents)}</div>`
    : emptyNote('Event stream standing by', 'Runner, client, factory and worker events will land here as the center reports them.');

  const saved = captureScrolls(tile);
  body.innerHTML = `<div class="events">${toolbarHtml}${feedHtml}</div>`;
  restoreScrolls(tile, saved);
  body.dataset.feedSignature = signature;

  const feed = body.querySelector('.feed');
  if (feed) {
    if (eventsPaused && pausedSnapshot !== null) {
      const savedFeed = saved.feed;
      if (savedFeed) feed.scrollTop = savedFeed.top;
    } else if (changed || isInitial) {
      feed.scrollTop = feed.scrollHeight;
    }
    if (refocusFeed) feed.focus({ preventScroll: true });
  }
  lastFeedSignature = signature;

  setTileStatus('events', eventsPaused ? 'PAUSED' : (allEvents.length ? 'LIVE' : 'STANDBY'), eventsPaused ? 'warn' : (allEvents.length ? 'ok' : 'muted'));
  updatePauseButtons();
}

function toggleEventsPaused() {
  if (eventsPaused) {
    eventsPaused = false;
    pausedSnapshot = null;
    pausedAt = 0;
    pausedSeenSeq = 0;
    announce('Event stream resumed. New events are flowing.');
  } else {
    const events = effectiveState ? effectiveState.events : [];
    eventsPaused = true;
    pausedSnapshot = events.slice(-160).map((event) => ({ ...event }));
    pausedAt = Date.now();
    pausedSeenSeq = pausedSnapshot.reduce((maxSeq, event) => (Number.isFinite(event.seq) ? Math.max(maxSeq, event.seq) : maxSeq), 0);
    announce(`Event stream paused at ${pausedSnapshot.length} visible events.`);
  }
  renderAll();
}

/* --------------------------------------------------------------------------
   08 · Suite / jobs + cancel confirmation
   -------------------------------------------------------------------------- */

function canCancelJob(job) {
  if (!job || !['queued', 'running'].includes(job.status)) return false;
  return Boolean(job._demo || job._local || online);
}

function cancelButtonDisabledReason(job) {
  if (job._demo || job._local) return '';
  if (!online) return 'Center offline — reconnect to cancel this job';
  return '';
}

function renderSuite(eff) {
  const tile = tileEls.suite;
  if (!tile) return;
  const jobs = sortJobsForSuite(eff.jobs);
  const active = jobs.filter((job) => job.status === 'running' || job.status === 'queued').length;
  const completed = jobs.filter((job) => job.status === 'passed' || job.status === 'failed').length;

  let html = '';
  if (jobs.length === 0) {
    html = `<div class="jobs">${emptyNote('The execution queue is clear', 'Launch a benchmark to populate the suite. Queued and running jobs appear here with live timing and progress.')}</div>`;
  } else {
    const rows = jobs.map((job) => {
      const cancellable = ['queued', 'running'].includes(job.status);
      const allowed = canCancelJob(job);
      const armed = cancelArmed && cancelArmed.id === job.id;
      const pending = cancelPending.has(job.id) || (launching === 'cancel' && cancelArmed && cancelArmed.id === job.id);
      let action = '<span class="cancel-spacer" aria-hidden="true"></span>';
      if (cancellable) {
        const disabled = !allowed || pending;
        const reason = cancelButtonDisabledReason(job);
        const aria = disabled
          ? `Cancel ${job.title} — ${reason || 'request in progress'}`
          : armed ? `Confirm cancellation of ${job.title}` : `Cancel ${job.title}`;
        action = `<button class="cancel-btn ${armed ? 'cancel-btn--armed' : ''}" type="button" data-action="cancel-job" data-job-id="${esc(job.id)}" data-focus-key="cancel:${esc(job.id)}" aria-label="${esc(aria)}" title="${esc(disabled ? (reason || 'Request in progress') : armed ? 'Activate again to confirm cancellation' : 'Cancel job')}" ${disabled ? 'disabled' : ''}>${pending ? '…' : armed ? 'CONFIRM' : icon('close', 11)}</button>`;
      }
      const progress = job.status === 'running'
        ? progressMarkup(job, { teal: jobLane(job) === 'quality', label: `Progress for ${job.title}` })
        : '';
      return [
        `<div class="job-row" role="row" aria-label="${esc(`${job.title}, ${job.kind} job, ${job.status}`)}">`,
        `<div class="job-row__main" role="cell"><span class="job-row__title" title="${esc(job.title)}">${esc(job.title)}</span><span class="job-row__id" title="${esc(job.id)}">${esc(job.id || 'unassigned')}</span></div>`,
        `<span class="job-row__kind col-kind" role="cell"><span class="kind-chip kind-chip--${esc(job.kind)}">${esc(job.kind)}</span></span>`,
        `<div class="job-row__status" role="cell"><span class="job-status job-status--${job.status}"><span class="job-status__dot" aria-hidden="true"></span>${esc(job.status)}</span>${progress}</div>`,
        `<span class="job-row__time" role="cell" title="${esc(job.status === 'queued' ? 'Time waiting for a slot' : job.status === 'running' ? 'Elapsed runtime' : 'Job duration')}">${esc(jobTimingLabel(job))}</span>`,
        `<div class="job-row__action" role="cell">${action}</div>`,
        '</div>',
      ].join('');
    }).join('');

    html = [
      '<div class="jobs">',
      '<div class="jobs-summary">',
      `<span>ACTIVE <b>${active}</b></span>`,
      `<span>COMPLETED <b>${completed}</b></span>`,
      `<span>TOTAL <b>${jobs.length}</b></span>`,
      '<span class="jobs-summary__spacer"></span>',
      '<span class="jobs-summary__hint">Cancel asks for a second click</span>',
      '</div>',
      '<div class="jobs-table" role="table" aria-label="All evaluation jobs" data-scroll-key="jobs-table">',
      '<div class="jobs-head" role="row"><span role="columnheader">Job</span><span class="col-kind" role="columnheader">Kind</span><span role="columnheader">Status</span><span role="columnheader">Time</span><span role="columnheader"><span class="sr-only">Action</span></span></div>',
      rows,
      '</div>',
      '</div>',
    ].join('');
  }
  setTileBody('suite', html);

  setTileStatus('suite', active > 0 ? `${active} ACTIVE` : `${jobs.length} TRACKED`, active > 0 ? 'active' : (jobs.length ? 'muted' : 'muted'));
}

function findCancelButton(jobId) {
  const tile = tileEls.suite;
  if (!tile) return null;
  return Array.from(tile.querySelectorAll('[data-action="cancel-job"]')).find((button) => button.dataset.jobId === jobId) || null;
}

function armCancel(jobId) {
  if (cancelArmed && cancelArmed.id === jobId) {
    const job = effectiveState ? effectiveState.jobs.find((item) => item.id === jobId) : null;
    cancelArmed = null;
    if (cancelArmTimer) { window.clearTimeout(cancelArmTimer); cancelArmTimer = null; }
    if (job) performCancel(job);
    return;
  }
  cancelArmed = { id: jobId };
  if (cancelArmTimer) window.clearTimeout(cancelArmTimer);
  cancelArmTimer = window.setTimeout(() => {
    if (cancelArmed && cancelArmed.id === jobId) {
      cancelArmed = null;
      cancelArmTimer = null;
      renderAll();
    }
  }, 4000);
  renderAll();
  const btn = findCancelButton(jobId);
  if (btn) btn.focus({ preventScroll: true });
}

async function performCancel(job) {
  if (!job || cancelPending.has(job.id) || !canCancelJob(job)) return;
  if (job._demo || job._local) {
    if (job._local) {
      const master = localDemoJobs.find((item) => item.id === job.id);
      const target = master || job;
      target.status = 'cancelled';
      target.progress = 100;
      target.finishedAt = new Date().toISOString();
      target.error = 'Cancelled from mission control';
      if (master) {
        job.status = 'cancelled';
        job.progress = 100;
        job.finishedAt = target.finishedAt;
        job.error = target.error;
      }
      addLocalEvent('warn', 'center', `Preview job ${job.id} cancelled from mission control.`);
    } else {
      localCancelIds.add(job.id);
      addLocalEvent('warn', 'center', `Preview job ${job.id} cancelled locally.`);
    }
    cancelArmed = null;
    toast(`Job “${job.title}” cancelled in preview.`, 'warn');
    announce(`Job ${job.title} cancelled.`);
    renderAll();
    return;
  }
  if (!online) {
    toast('Center link is offline — the cancellation was not sent.', 'error');
    return;
  }
  cancelPending.add(job.id);
  renderAll();
  try {
    const res = await fetch(`/api/jobs/${encodeURIComponent(job.id)}/cancel`, {
      method: 'POST',
      headers: { 'Accept': 'application/json', 'Content-Type': 'application/json' },
      body: '{}',
      signal: getTimeoutSignal(),
    });
    const data = await safeReadJson(res);
    if (!res.ok || data?.ok === false) throw new Error(data?.error || `HTTP ${res.status}`);
    if (realState) {
      const realJob = realState.jobs.find((item) => item.id === job.id);
      if (realJob) realJob.status = 'cancelled';
    }
    toast(`Cancel request accepted for “${job.title}”.`, 'ok');
    announce(`Cancel request accepted for ${job.title}.`);
    cancelArmed = null;
    await pollOnce();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    toast(`Could not cancel “${job.title}”: ${msg}`, 'error');
  } finally {
    cancelPending.delete(job.id);
    renderAll();
  }
}

/* --------------------------------------------------------------------------
   Master render
   -------------------------------------------------------------------------- */

function renderAll() {
  const eff = buildEffectiveState();
  effectiveState = eff;
  try {
    updateHeaderMeta(eff);
    updateVitals(eff);
    updateBrief(eff);
    renderLive(eff);
    renderPerformance(eff);
    renderQuality(eff);
    renderBenchmarks(eff);
    renderAgents(eff);
    renderArtifacts(eff);
    renderSuite(eff);
    renderEvents(eff);
    updatePauseButtons();
    updateClock();
    if (lightboxMediaId && els.lightboxDialog && els.lightboxDialog.open) {
      const media = sortedMedia(eff.media);
      if (!media.some((item) => item.id === lightboxMediaId)) {
        lightboxMediaId = null;
        els.lightboxDialog.close();
      }
    }
  } catch (error) {
    console.error('[eval-center] render error', error);
  }
  window.requestAnimationFrame(drawFpsChart);
}

/* --------------------------------------------------------------------------
   Local preview job simulation (only when ?demo=1 and no backend is reachable)
   -------------------------------------------------------------------------- */

function addLocalEvent(level, source, message) {
  const event = { seq: localDemoSeq, ts: new Date().toISOString(), level: normalizeLevel(level), source, message, _local: true };
  localDemoSeq += 1;
  localDemoEvents.push(event);
  if (localDemoEvents.length > 80) localDemoEvents = localDemoEvents.slice(-80);
}

function startLocalDemo() {
  const now = Date.now();
  const capacity = clamp(effectiveState && effectiveState.lanes.quality ? effectiveState.lanes.quality.capacity : 2, 1, 6);
  const runningQuality = effectiveState ? effectiveState.jobs.filter((job) => jobLane(job) === 'quality' && job.status === 'running') : [];
  if (runningQuality.length >= capacity) {
    const synthetic = runningQuality
      .filter((job) => job._demo && !job._local)
      .sort((a, b) => (parseTime(a.startedAt) ?? 0) - (parseTime(b.startedAt) ?? 0))[0];
    if (synthetic) {
      localDemoFinishedAt.set(synthetic.id, new Date(now).toISOString());
      addLocalEvent('ok', 'runner', `Preview slot released · ${synthetic.title} recorded PASS.`);
    }
  }
  const id = `DEMO-${Math.floor(1000 + Math.random() * 9000)}`;
  const job = {
    id,
    title: 'Render loop self-check',
    kind: 'quality',
    lane: 'quality',
    status: 'queued',
    progress: 0,
    createdAt: new Date(now).toISOString(),
    startedAt: null,
    finishedAt: null,
    durationSec: null,
    exitCode: null,
    logPath: '',
    artifact: '',
    worker: 'preview',
    metrics: {},
    tags: ['demo', 'preview', 'gpu-free'],
    error: null,
    _local: true,
    _demo: false,
    _createdAt: now,
    _simStart: now,
  };
  localDemoJobs.push(job);
  addLocalEvent('ok', 'center', `Safe demo ${id} queued in preview mode — scripted, GPU-free.`);
  toast('Preview demo started — a local scripted job is now in the quality lane.', 'ok');
  announce('Preview demo started in local preview mode.');
  renderAll();
}

function updateLocalDemo() {
  const now = Date.now();
  const capacity = clamp(effectiveState && effectiveState.lanes.quality ? effectiveState.lanes.quality.capacity : 2, 1, 6);
  const baseRunning = effectiveState
    ? effectiveState.jobs.filter((job) => jobLane(job) === 'quality' && job.status === 'running' && !job._local).length
    : 0;
  let runningCount = baseRunning + localDemoJobs.filter((job) => job.status === 'running').length;

  for (const job of localDemoJobs) {
    if (!job._local || job.status !== 'running') continue;
    const elapsed = (now - job._simStart) / 1000;
    if (elapsed >= 11) {
      job.status = 'passed';
      job.progress = 100;
      job.finishedAt = new Date(job._simStart + 11000).toISOString();
      job.durationSec = 11;
      job.exitCode = 0;
      job.metrics = { fps: 67.8, gpuFrameMs: 12.1 };
      runningCount = Math.max(0, runningCount - 1);
      addLocalEvent('ok', 'runner', `Preview demo ${job.id} passed · 11.0s · scripted run, no GPU used.`);
    } else {
      job.progress = Math.round(clamp(elapsed / 11, 0, 0.985) * 100);
    }
  }

  for (const job of localDemoJobs) {
    if (!job._local || job.status !== 'queued') continue;
    if ((now - job._createdAt) / 1000 < 0.4) continue;
    if (runningCount >= capacity) continue;
    job.status = 'running';
    job._simStart = now;
    job.startedAt = new Date(now).toISOString();
    job.progress = 1;
    runningCount += 1;
    addLocalEvent('info', 'runner', `Preview demo ${job.id} acquired a quality slot.`);
  }
}

/* --------------------------------------------------------------------------
   Polling
   -------------------------------------------------------------------------- */

function getTimeoutSignal() {
  if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function') {
    return AbortSignal.timeout(4000);
  }
  return undefined;
}

async function safeReadJson(response) {
  try {
    return await response.json();
  } catch {
    return null;
  }
}

function mergeServerEvents(list) {
  let changed = false;
  let maxSeq = lastSeq;
  const known = new Set(serverEvents.map((event) => event.seq).filter(Number.isFinite));
  for (const raw of asArray(list)) {
    const event = normalizeEvent(raw);
    if (!event.message && !event.ts) continue;
    if (!Number.isFinite(event.seq)) {
      event.seq = maxSeq + 1;
      maxSeq = event.seq;
    }
    if (event.seq > maxSeq) maxSeq = event.seq;
    if (!known.has(event.seq)) {
      serverEvents.push(event);
      known.add(event.seq);
      changed = true;
    }
  }
  if (maxSeq > lastSeq) lastSeq = maxSeq;
  if (changed) {
    serverEvents.sort((a, b) => (a.seq - b.seq) || ((parseTime(a.ts) ?? 0) - (parseTime(b.ts) ?? 0)));
    if (serverEvents.length > 240) serverEvents = serverEvents.slice(-240);
  }
  return changed;
}

async function pollOnce() {
  if (polling) return;
  polling = true;
  const wasOnline = everOnline && online;
  const priorMode = connectionMode();
  let newState = null;
  let stateError = null;

  try {
    const res = await fetch(`/api/state?after=${lastSeq}`, {
      cache: 'no-store',
      headers: { 'Accept': 'application/json' },
      signal: getTimeoutSignal(),
    });
    if (!res.ok) throw new Error(`State endpoint returned HTTP ${res.status}`);
    const raw = await res.json();
    newState = normalizeSnapshot(raw);
  } catch (error) {
    stateError = error instanceof Error ? error.message : String(error);
  }

  if (newState) {
    realState = newState;
    attempted = true;
    online = true;
    eventsDegraded = false;
    lastError = '';
    lastStateReceivedAt = Date.now();
    lastSyncAt = Date.now();
    localPerfHold = null;
    mergeServerEvents(newState.events);

    try {
      const evRes = await fetch(`/api/events?after=${lastSeq}`, {
        cache: 'no-store',
        headers: { 'Accept': 'application/json' },
        signal: getTimeoutSignal(),
      });
      if (!evRes.ok) throw new Error(`Events endpoint returned HTTP ${evRes.status}`);
      const data = await evRes.json();
      const list = asArray(data && data.events);
      mergeServerEvents(list);
      const endpointLast = Number(data && data.lastSeq);
      if (list.length === 0 && Number.isFinite(endpointLast) && endpointLast > lastSeq) lastSeq = endpointLast;
    } catch (error) {
      eventsDegraded = true;
      lastError = error instanceof Error ? error.message : String(error);
    }

    const mode = connectionMode();
    if (mode === 'live' && priorMode === 'offline' && everOnline) {
      toast('Center link restored — telemetry is live again.', 'ok');
    } else if (mode === 'partial' && priorMode === 'live') {
      toast('Event tail is temporarily unavailable — state telemetry remains live.', 'warn');
    }
    everOnline = true;
  } else {
    attempted = true;
    online = false;
    lastError = stateError || 'Center unreachable';
    if (wasOnline) {
      toast('Center link lost — showing last-known telemetry. Retrying every second.', 'warn', 5200);
    }
  }

  polling = false;
  updateLocalDemo();
  renderAll();
  if (els.benchmarkDialog && els.benchmarkDialog.open && !launching && benchmarkDialogMode !== connectionMode()) {
    renderBenchmarkDialog();
  }
}

/* --------------------------------------------------------------------------
   Perf lock, fullscreen, benchmark launch
   -------------------------------------------------------------------------- */

async function togglePerfHold() {
  if (perfHoldPending) return;
  const current = Boolean(effectiveState && effectiveState.center && effectiveState.center.perfHold);
  const next = !current;

  if (!online) {
    if (demoRequested) {
      localPerfHold = next;
      if (realState) realState.center.perfHold = next;
      toast(next ? 'Preview only: performance lock engaged locally. New performance jobs wait.' : 'Preview only: performance lock released locally.', 'warn');
      announce(next ? 'Preview performance lock engaged.' : 'Preview performance lock released.');
      renderAll();
    } else {
      toast('Center link is offline — performance lock was not changed.', 'error');
    }
    return;
  }

  perfHoldPending = true;
  updatePerfHoldButton(effectiveState);
  try {
    const res = await fetch('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'Accept': 'application/json' },
      body: JSON.stringify({ perfHold: next }),
      signal: getTimeoutSignal(),
    });
    const data = await safeReadJson(res);
    if (!res.ok || data?.ok === false) throw new Error(data?.error || `HTTP ${res.status}`);
    localPerfHold = null;
    if (realState) realState.center.perfHold = next;
    if (effectiveState) effectiveState.center.perfHold = next;
    toast(next ? 'Performance lock engaged — new performance jobs wait at the gate.' : 'Performance lock released — the gate is open again.', next ? 'warn' : 'ok');
    announce(next ? 'Performance lock engaged.' : 'Performance lock released.');
    renderAll();
    pollOnce();
  } catch (error) {
    const msg = error instanceof Error ? error.message : String(error);
    toast(`Could not update performance lock: ${msg}`, 'error');
  } finally {
    perfHoldPending = false;
    updatePerfHoldButton(effectiveState || buildEffectiveState());
  }
}

function updateFullscreenButton() {
  const isFs = Boolean(document.fullscreenElement);
  if (els.fullscreenIcon) els.fullscreenIcon.innerHTML = icon(isFs ? 'fullscreenExit' : 'fullscreen', 15);
  if (els.fullscreenLabel) els.fullscreenLabel.textContent = isFs ? 'Exit full screen' : 'Fullscreen';
  if (els.fullscreenBtn) {
    els.fullscreenBtn.setAttribute('aria-label', isFs ? 'Exit fullscreen (F)' : 'Enter fullscreen (F)');
    els.fullscreenBtn.title = isFs ? 'Exit fullscreen (F)' : 'Enter fullscreen (F)';
  }
}

async function toggleFullscreen() {
  try {
    if (document.fullscreenElement) {
      await document.exitFullscreen();
    } else if (document.documentElement.requestFullscreen) {
      await document.documentElement.requestFullscreen();
    } else {
      throw new Error('Fullscreen API is not available in this browser');
    }
  } catch (error) {
    const msg = error instanceof Error ? error.message : String(error);
    toast(`Fullscreen unavailable: ${msg}`, 'warn');
  }
  updateFullscreenButton();
}

function renderBenchmarkDialog() {
  if (!els.benchmarkOptions) return;
  benchmarkDialogMode = connectionMode();
  const demoReady = online || demoRequested;
  const qualityReady = online;
  const demoLabel = launching === 'demo'
    ? 'Launching…'
    : online ? 'Launch safe demo' : demoRequested ? 'Run preview demo' : 'Link offline';
  const qualityLabel = launching === 'quality'
    ? 'Queuing…'
    : qualityReady ? 'Queue quality run' : 'Link offline';
  const disabledAny = Boolean(launching);

  els.benchmarkOptions.innerHTML = [
    '<section class="launch-card launch-card--demo" aria-labelledby="launch-demo-title">',
    '<div class="launch-card__top"><span class="launch-card__glyph" aria-hidden="true">' + icon('shield', 16) + '</span><span class="launch-card__tag">SAFE · NO GPU</span></div>',
    '<h3 id="launch-demo-title">Safe demo run</h3>',
    '<p>Exercise the queue with a scripted, GPU-free validation workload. Demonstrates lane scheduling and live progress without touching the client or renderer.</p>',
    '<div class="launch-card__meta"><span class="meta-chip">POST /api/demo</span><span class="meta-chip">~12 sec</span><span class="meta-chip">No client</span></div>',
    `<button class="btn btn--primary" type="button" data-action="launch-demo" ${(!demoReady || disabledAny) ? 'disabled' : ''}>${icon('play', 14)}<span>${demoLabel}</span></button>`,
    '</section>',
    '<section class="launch-card launch-card--quality" aria-labelledby="launch-quality-title">',
    '<div class="launch-card__top"><span class="launch-card__glyph" aria-hidden="true">' + icon('quality', 16) + '</span><span class="launch-card__tag">QUALITY PROFILE</span></div>',
    '<h3 id="launch-quality-title">Quality A/B pack</h3>',
    '<p>Queue a real parallel quality benchmark using the smoke-fps scenario on two instances. It joins the quality lane and shares the evidence trail with the suite.</p>',
    '<div class="launch-card__meta"><span class="meta-chip">POST /api/jobs</span><span class="meta-chip">2 instances</span><span class="meta-chip">Parallel lane</span></div>',
    `<button class="btn btn--primary" type="button" data-action="launch-quality" ${(!qualityReady || disabledAny) ? 'disabled' : ''}>${icon('plus', 14)}<span>${qualityLabel}</span></button>`,
    '</section>',
  ].join('');

  if (!els.benchmarkNote) return;
  let note = '';
  let warn = false;
  if (!online && !demoRequested) {
    warn = true;
    note = '<b>Center offline.</b> Reconnect to launch a run. This dialog will update as soon as the link returns; the board keeps retrying every second.';
  } else if (!online && demoRequested) {
    warn = true;
    note = '<b>Preview mode · center offline.</b> The safe demo runs as a local scripted simulation on this page and is badged as preview data. Queueing a real quality run resumes when the center link returns.';
  } else if (online && demoRequested) {
    note = '<b>DEMO PREVIEW is active.</b> Safe demo posts to <b>/api/demo</b>; the quality profile posts a real job spec to <b>/api/jobs</b>. Live snapshot data always takes precedence over synthetic tiles.';
  } else {
    note = '<b>Safe demo</b> posts to <b>/api/demo</b> and requires no GPU or client. <b>Quality A/B</b> posts a preset job to <b>/api/jobs</b>; watch the parallel lane for slots, timing and verdicts.';
  }
  els.benchmarkNote.className = `launch-note${warn ? ' launch-note--warn' : ''}`;
  els.benchmarkNote.innerHTML = note;
}

function openBenchmarkDialog() {
  if (!els.benchmarkDialog || els.benchmarkDialog.open) return;
  benchmarkDialogMode = null;
  renderBenchmarkDialog();
  els.benchmarkDialog.showModal();
  syncDialogOpenClass();
}

async function launchBenchmark(kind) {
  if (launching) return;
  if (kind === 'demo' && !online && demoRequested) {
    if (els.benchmarkDialog.open) els.benchmarkDialog.close();
    syncDialogOpenClass();
    startLocalDemo();
    return;
  }
  if (!online) {
    toast('Center link is offline — reconnect before launching a run.', 'warn');
    renderBenchmarkDialog();
    return;
  }
  launching = kind;
  if (els.benchmarkDialog.open) renderBenchmarkDialog();

  try {
    let endpoint = '/api/demo';
    let body = { scenario: 'demo' };
    let successMessage = 'Safe demo launched — watch the suite and lanes for progress.';
    if (kind === 'quality') {
      endpoint = '/api/jobs';
      body = {
        id: `ui-quality-${Date.now().toString(36)}`,
        kind: 'quality',
        title: 'Quality A/B · UI launch',
        type: 'bench',
        mode: 'parallel',
        instances: 2,
        scenarios: 'bench/scenarios/smoke-fps.json',
        tag: 'eval-quality',
        overrides: '',
      };
      successMessage = 'Quality A/B queued — it joins the parallel quality lane.';
    }
    const res = await fetch(endpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'Accept': 'application/json' },
      body: JSON.stringify(body),
      signal: getTimeoutSignal(),
    });
    const data = await safeReadJson(res);
    if (!res.ok || data?.ok === false) throw new Error(data?.error || `HTTP ${res.status}`);
    launching = null;
    if (els.benchmarkDialog.open) els.benchmarkDialog.close();
    syncDialogOpenClass();
    toast(successMessage, 'ok');
    announce(successMessage);
    await pollOnce();
  } catch (error) {
    launching = null;
    if (kind === 'demo' && demoRequested) {
      if (els.benchmarkDialog.open) els.benchmarkDialog.close();
      syncDialogOpenClass();
      toast('Demo endpoint unavailable — starting a local preview simulation instead.', 'warn');
      startLocalDemo();
      return;
    }
    const msg = error instanceof Error ? error.message : String(error);
    if (els.benchmarkDialog.open) renderBenchmarkDialog();
    toast(`Launch failed: ${msg}`, 'error');
  }
}

/* --------------------------------------------------------------------------
   Lightbox / frame inspector
   -------------------------------------------------------------------------- */

function currentLightboxMedia() {
  return sortedMedia(effectiveState ? effectiveState.media : []);
}

function renderLightbox() {
  if (!els.lightboxDialog) return;
  const media = currentLightboxMedia();
  if (!media.length) {
    lightboxMediaId = null;
    if (els.lightboxDialog.open) els.lightboxDialog.close();
    return;
  }
  let index = media.findIndex((item) => item.id === lightboxMediaId);
  if (index < 0) index = 0;
  lightboxMediaId = media[index].id;
  const item = media[index];
  const url = safeMediaUrl(item.url);

  els.lightboxTitle.textContent = item.label || 'Artifact preview';
  els.lightboxCounter.textContent = `${pad2(index + 1)} / ${pad2(media.length)}`;
  els.lightboxSource.textContent = item.source || 'ARTIFACT';
  els.lightboxMeta.textContent = `Captured ${relTime(item.capturedAt)}${item.capturedAt ? ` · ${item.capturedAt}` : ''} · ${item.id}`;
  els.lightboxImageWrap.classList.remove('img-broken');
  els.lightboxImage.src = url;
  els.lightboxImage.alt = item.label || 'Artifact frame';
  if (els.lightboxOpen) {
    els.lightboxOpen.href = url || '#';
    els.lightboxOpen.setAttribute('aria-label', `Open the original artifact in a new tab: ${item.label || 'artifact'}`);
    els.lightboxOpen.hidden = !url;
  }
  if (els.lightboxPrev) els.lightboxPrev.disabled = media.length < 2;
  if (els.lightboxNext) els.lightboxNext.disabled = media.length < 2;
}

function openLightbox(mediaId) {
  if (!els.lightboxDialog) return;
  const media = currentLightboxMedia();
  if (!media.length) return;
  lightboxMediaId = media.some((item) => item.id === mediaId) ? mediaId : media[0].id;
  renderLightbox();
  if (!els.lightboxDialog.open) els.lightboxDialog.showModal();
  syncDialogOpenClass();
}

function stepLightbox(direction) {
  if (!els.lightboxDialog || !els.lightboxDialog.open) return;
  const media = currentLightboxMedia();
  if (media.length < 2) return;
  let index = media.findIndex((item) => item.id === lightboxMediaId);
  if (index < 0) index = 0;
  index = (index + direction + media.length) % media.length;
  lightboxMediaId = media[index].id;
  renderLightbox();
}

/* --------------------------------------------------------------------------
   Drag + drop and keyboard reorder
   -------------------------------------------------------------------------- */

function clearDropIndicators() {
  for (const id of TILE_IDS) {
    if (tileEls[id]) tileEls[id].classList.remove('is-drop-before', 'is-drop-after');
  }
  dragState.overId = null;
}

function endDrag() {
  if (dragState.id && tileEls[dragState.id]) tileEls[dragState.id].classList.remove('is-dragging');
  clearDropIndicators();
  dragState.id = null;
  dragState.after = false;
}

function onDragStart(event) {
  const handle = event.target instanceof Element ? event.target.closest('.drag-handle') : null;
  if (!handle) return;
  const tile = handle.closest('.tile');
  if (!tile || tile.classList.contains('tile--maximized')) {
    event.preventDefault();
    return;
  }
  const id = tile.dataset.tile;
  if (!TILE_IDS.includes(id)) return;
  dragState.id = id;
  dragState.overId = null;
  dragState.after = false;
  tile.classList.add('is-dragging');
  if (event.dataTransfer) {
    event.dataTransfer.effectAllowed = 'move';
    try { event.dataTransfer.setData('text/plain', id); } catch { /* Some browsers restrict custom drag payloads. */ }
  }
}

function onDragOver(event) {
  if (!dragState.id) return;
  const tile = event.target instanceof Element ? event.target.closest('.tile') : null;
  if (!tile || !TILE_IDS.includes(tile.dataset.tile) || tile.dataset.tile === dragState.id) {
    return;
  }
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
  const rect = tile.getBoundingClientRect();
  const after = event.clientX > rect.left + rect.width / 2;
  if (dragState.overId && dragState.overId !== tile.dataset.tile) {
    const old = tileEls[dragState.overId];
    if (old) old.classList.remove('is-drop-before', 'is-drop-after');
  }
  dragState.overId = tile.dataset.tile;
  dragState.after = after;
  for (const id of TILE_IDS) {
    const node = tileEls[id];
    if (!node) continue;
    node.classList.toggle('is-drop-before', id === tile.dataset.tile && !after);
    node.classList.toggle('is-drop-after', id === tile.dataset.tile && after);
  }
}

function onDrop(event) {
  if (!dragState.id) return;
  const tile = event.target instanceof Element ? event.target.closest('.tile') : null;
  if (!tile || !TILE_IDS.includes(tile.dataset.tile) || tile.dataset.tile === dragState.id) {
    endDrag();
    return;
  }
  event.preventDefault();
  const draggedId = dragState.id;
  const targetId = tile.dataset.tile;
  const rect = tile.getBoundingClientRect();
  const after = event.clientX > rect.left + rect.width / 2;
  const order = [...layout.order];
  const fromIndex = order.indexOf(draggedId);
  if (fromIndex >= 0) {
    order.splice(fromIndex, 1);
    let targetIndex = order.indexOf(targetId);
    if (targetIndex >= 0) {
      if (after) targetIndex += 1;
      order.splice(targetIndex, 0, draggedId);
      layout.order = order;
      markLayoutCustom();
      saveLayout();
      endDrag();
      applyLayout();
      announce(`${TILE_DEFS[draggedId].title} moved ${after ? 'after' : 'before'} ${TILE_DEFS[targetId].title}.`);
      const handle = tileEls[draggedId] ? tileEls[draggedId].querySelector('.drag-handle') : null;
      if (handle) handle.focus({ preventScroll: true });
      return;
    }
  }
  endDrag();
}

function moveTileByKeyboard(id, direction) {
  const visible = layout.order.filter((tileId) => !layout.hidden.includes(tileId));
  const index = visible.indexOf(id);
  const nextIndex = index + direction;
  if (index < 0 || nextIndex < 0 || nextIndex >= visible.length) return false;
  const targetId = visible[nextIndex];
  const a = layout.order.indexOf(id);
  const b = layout.order.indexOf(targetId);
  if (a < 0 || b < 0) return false;
  [layout.order[a], layout.order[b]] = [layout.order[b], layout.order[a]];
  markLayoutCustom();
  saveLayout();
  applyLayout();
  announce(`${TILE_DEFS[id].title} moved ${direction < 0 ? 'earlier' : 'later'} in the board order.`);
  const handle = tileEls[id] ? tileEls[id].querySelector('.drag-handle') : null;
  if (handle) handle.focus({ preventScroll: true });
  return true;
}

/* --------------------------------------------------------------------------
   Event handlers
   -------------------------------------------------------------------------- */

function closeDialog(dialog) {
  if (dialog && dialog.open) dialog.close();
  syncDialogOpenClass();
}

function handleAction(actionEl, event) {
  const action = actionEl.dataset.action;
  if (!action) return;
  if (action === 'resize' || action === 'maximize' || action === 'toggle-events' || action === 'open-lightbox' || action === 'cancel-job') {
    const tile = actionEl.closest('.tile');
    if (!tile) return;
    event.preventDefault();
    if (action === 'resize') cycleTileSize(tile.dataset.tile);
    else if (action === 'maximize') toggleMaximize(tile.dataset.tile);
    else if (action === 'toggle-events') toggleEventsPaused();
    else if (action === 'open-lightbox') openLightbox(actionEl.dataset.mediaId || '');
    else if (action === 'cancel-job') armCancel(actionEl.dataset.jobId || '');
    return;
  }
  switch (action) {
    case 'open-layout':
      event.preventDefault();
      openLayoutDialog();
      break;
    case 'close-dialog':
      event.preventDefault();
      closeDialog(actionEl.closest('dialog'));
      break;
    case 'show-all-tiles':
      event.preventDefault();
      showAllTiles();
      break;
    case 'reset-layout':
      event.preventDefault();
      resetLayout();
      break;
    case 'launch-demo':
      event.preventDefault();
      launchBenchmark('demo');
      break;
    case 'launch-quality':
      event.preventDefault();
      launchBenchmark('quality');
      break;
    case 'close-lightbox':
      event.preventDefault();
      lightboxMediaId = null;
      closeDialog(els.lightboxDialog);
      break;
    case 'lightbox-prev':
      event.preventDefault();
      stepLightbox(-1);
      break;
    case 'lightbox-next':
      event.preventDefault();
      stepLightbox(1);
      break;
    default:
      break;
  }
}

function handleDocumentClick(event) {
  const target = event.target instanceof Element ? event.target : null;
  if (!target) return;

  const presetButton = target.closest('.preset-tab');
  if (presetButton) {
    setPreset(presetButton.dataset.preset, { focus: true });
    return;
  }

  const actionEl = target.closest('[data-action]');
  if (actionEl) {
    handleAction(actionEl, event);
    return;
  }

  if (target === els.layoutDialog) closeDialog(els.layoutDialog);
  else if (target === els.benchmarkDialog) closeDialog(els.benchmarkDialog);
  else if (target === els.lightboxDialog) {
    lightboxMediaId = null;
    closeDialog(els.lightboxDialog);
  } else if (target === els.maxBackdrop) {
    restoreMaximized(true);
  }
}

function handleDocumentChange(event) {
  const target = event.target;
  if (!(target instanceof HTMLInputElement) || !target.dataset.layoutToggle) return;
  setTileHidden(target.dataset.layoutToggle, !target.checked);
}

function isTypingTarget(target) {
  if (!(target instanceof Element)) return false;
  if (target.closest('input, textarea, select, [contenteditable="true"]')) return true;
  return false;
}

function isInteractiveTarget(target) {
  if (!(target instanceof Element)) return false;
  return Boolean(target.closest('button, a, input, select, textarea, [role="button"], [contenteditable="true"]'));
}

function handleGlobalKeydown(event) {
  if (els.lightboxDialog && els.lightboxDialog.open) {
    if (event.key === 'ArrowLeft') { event.preventDefault(); stepLightbox(-1); return; }
    if (event.key === 'ArrowRight') { event.preventDefault(); stepLightbox(1); return; }
    return;
  }
  const anyDialogOpen = [els.layoutDialog, els.benchmarkDialog].some((dialog) => dialog && dialog.open);
  if (event.key === 'Escape') {
    if (anyDialogOpen) return;
    if (maximizedId) {
      event.preventDefault();
      restoreMaximized(true);
    }
    return;
  }
  if (anyDialogOpen) return;
  if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey || isTypingTarget(event.target)) return;

  if (event.key === 'f' || event.key === 'F') {
    event.preventDefault();
    toggleFullscreen();
    return;
  }
  if (['1', '2', '3', '4'].includes(event.key)) {
    event.preventDefault();
    setPreset(['overview', 'performance', 'quality', 'ops'][Number(event.key) - 1], { focus: false });
    return;
  }
  if (event.code === 'Space' || event.key === ' ') {
    if (isInteractiveTarget(event.target)) return;
    event.preventDefault();
    toggleEventsPaused();
  }
}

function handleDragKeydown(event) {
  const handle = event.target instanceof Element ? event.target.closest('.drag-handle') : null;
  if (!handle) return;
  const id = handle.dataset.dragHandle;
  if (!TILE_IDS.includes(id)) return;
  let direction = 0;
  if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') direction = -1;
  else if (event.key === 'ArrowRight' || event.key === 'ArrowDown') direction = 1;
  if (!direction) return;
  event.preventDefault();
  moveTileByKeyboard(id, direction);
}

function bindEvents() {
  document.addEventListener('click', handleDocumentClick);
  document.addEventListener('change', handleDocumentChange);
  document.addEventListener('keydown', handleGlobalKeydown);
  els.board.addEventListener('keydown', handleDragKeydown);
  els.board.addEventListener('dragstart', onDragStart);
  els.board.addEventListener('dragover', onDragOver);
  els.board.addEventListener('drop', onDrop);
  els.board.addEventListener('dragend', endDrag);
  els.board.addEventListener('dragleave', (event) => {
    if (!dragState.id) return;
    const tile = event.target instanceof Element ? event.target.closest('.tile') : null;
    if (tile && event.relatedTarget instanceof Node && tile.contains(event.relatedTarget)) return;
    if (tile && tile.dataset.tile === dragState.overId) {
      tile.classList.remove('is-drop-before', 'is-drop-after');
      dragState.overId = null;
    }
  });

  // Image load failures become deliberate fallback states instead of broken icons.
  document.addEventListener('error', (event) => {
    const target = event.target;
    if (!(target instanceof HTMLImageElement)) return;
    const wrap = target.closest('.live-visual, .artifact, .lightbox__image-wrap');
    if (wrap) wrap.classList.add('img-broken');
  }, true);

  els.connPill.addEventListener('click', () => {
    if (!polling) pollOnce();
  });
  els.perfHoldBtn.addEventListener('click', togglePerfHold);
  els.layoutBtn.addEventListener('click', openLayoutDialog);
  els.fullscreenBtn.addEventListener('click', toggleFullscreen);
  els.newBenchmarkBtn.addEventListener('click', openBenchmarkDialog);

  for (const dialog of [els.layoutDialog, els.benchmarkDialog, els.lightboxDialog]) {
    if (!dialog) continue;
    dialog.addEventListener('close', () => {
      if (dialog === els.lightboxDialog) lightboxMediaId = null;
      syncDialogOpenClass();
    });
    dialog.addEventListener('cancel', () => {
      if (dialog === els.lightboxDialog) lightboxMediaId = null;
      window.setTimeout(syncDialogOpenClass, 0);
    });
  }

  document.addEventListener('fullscreenchange', updateFullscreenButton);
  window.addEventListener('resize', () => window.requestAnimationFrame(drawFpsChart));
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible' && !polling) pollOnce();
  });
  window.addEventListener('storage', (event) => {
    if (event.key !== STORAGE_KEY || !event.newValue) return;
    try {
      layout = normalizeLayout(JSON.parse(event.newValue));
      applyLayout();
    } catch { /* Ignore malformed layout updates from other tabs. */ }
  });
}

/* --------------------------------------------------------------------------
   Boot
   -------------------------------------------------------------------------- */

function init() {
  cacheElements();
  buildTiles();
  bindEvents();
  applyLayout();
  updateClock();
  renderAll();
  updateFullscreenButton();
  pollOnce();
  window.setInterval(() => pollOnce(), POLL_MS);
  window.setInterval(updateClock, 250);
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', init, { once: true });
} else {
  init();
}
