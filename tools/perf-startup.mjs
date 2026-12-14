#!/usr/bin/env node
/**
 * perf-startup.mjs — Baka Launcher 启动性能可复跑采样（release 真壳 + CDP）。
 *
 * 为什么单独一条脚本：DESIGN.md §13 有启动预算，但此前只有感觉、没有读数。
 * 本脚本复用 tools/debug.mjs 的 CDP 客户端（connect/evaluate/cdpTargets），不复制粘贴；
 * 每次启动一个 release exe，分段量：
 *   1. spawn → CDP 页面目标（进程 + WebView2 起）
 *   2. spawn → 窗口可见（Win32 MainWindowHandle + IsWindowVisible，轮询粒度 ~15–50 ms）
 *   3. spawn → 前端 first-paint（PerformancePaintTiming，浏览器时钟锚定 timeOrigin）
 *   4. spawn → 可交互（库页落地：.view 存在、骨架消失、.empty/ul.list 出现、标题栏按钮齐、窗口可见）
 * 首屏关键 IPC（launcher_snapshot / launcher_instance_list / launcher_task_list /
 * launcher_process_list / launcher_window_state）在可交互后各打 N 次，记往返 ms 与响应字节数。
 * 每项 ≥5 次采样（默认 6 次启动 × 10 次 IPC），输出 min/median/max 表格 + 原始 JSON。
 *
 * 用法：
 *   node tools/perf-startup.mjs [--exe <path>] [--runs 6] [--ipc-runs 10]
 *                              [--out .baka-debug/perf] [--cdp-port 9351]
 *                              [--fresh-profile] [--no-data-root-guard]
 *
 * 数据根隔离（红线：绝不写 D:\BakaLauncher）：
 *   debug.mjs --isolated 只隔离 WebView2 画像，不隔离数据根；数据根由
 *   %APPDATA%\dev.poboking.baka\launcher\storage.json 的 dataRoot 决定。
 *   跑本脚本前先在 PowerShell 做 APPDATA  junction 隔离（只改名链接本身，不动目标）：
 *
 *     $appdata = "$env:APPDATA\dev.poboking.baka"
 *     $backup  = "$env:APPDATA\dev.poboking.baka.w26-backup"   # 若已存在先换个名
 *     Rename-Item -LiteralPath $appdata -NewName 'dev.poboking.baka.w26-backup'
 *     $iso = 'D:\DSH\_baka-wt\w34\.baka-debug\perf\isolated'
 *     New-Item -ItemType Directory -Force "$iso\appdata\dev.poboking.baka\launcher" | Out-Null
 *     New-Item -ItemType Directory -Force "$iso\data-root" | Out-Null
 *     @{ chosenByUser=$true; schemaVersion=2; dataRoot="$iso\data-root" } |
 *       ConvertTo-Json | Set-Content -Encoding UTF8 "$iso\appdata\dev.poboking.baka\launcher\storage.json"
 *     New-Item -ItemType Junction -Path $appdata -Target "$iso\appdata\dev.poboking.baka"
 *
 *   结束精确还原（.NET 只删 junction，不碰目标目录）：
 *
 *     [System.IO.Directory]::Delete("$env:APPDATA\dev.poboking.baka", $false)
 *     Rename-Item -LiteralPath "$env:APPDATA\dev.poboking.baka.w26-backup" -NewName 'dev.poboking.baka'
 *
 *   脚本默认校验 storage.json 的 dataRoot 必须落在 --out/isolated/data-root 下，
 *   不匹配直接拒绝启动；确认要在共享数据根上跑才加 --no-data-root-guard（自负其责）。
 *
 * 清理纪律：只按 ExecutablePath 精确 kill 本脚本启动的 exe（taskkill /PID /T /F），
 * 绝不按镜像名 taskkill /IM baka-launcher.exe——并行 lane 的同名 exe 会被误杀。
 *
 * 冷/热页缓存：无管理员权限无法清空 Windows standby list。run#1 为构建后首次启动
 * （exe/dll 与 WebView2 画像均冷），run#2..#N 为热；WebView2 profile 默认复用
 * <out>/wv2（--fresh-profile 每次删画像）。报告如实标注，不声称严格冷启动。
 */
import { spawn, spawnSync } from 'node:child_process';
import net from 'node:net';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { connect, evaluate, cdpTargets, sleep, killPid, alivePid } from './debug.mjs';

const SELF = fileURLToPath(import.meta.url);
const REPO = path.resolve(path.dirname(SELF), '..');

function parseArgs(argv) {
  const out = { _: [] };
  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (!token.startsWith('--')) {
      out._.push(token);
      continue;
    }
    const body = token.slice(2);
    const eq = body.indexOf('=');
    if (eq >= 0) {
      out[body.slice(0, eq)] = body.slice(eq + 1);
    } else if (argv[i + 1] && !argv[i + 1].startsWith('--')) {
      out[body] = argv[i + 1];
      i += 1;
    } else {
      out[body] = true;
    }
  }
  return out;
}

const args = parseArgs(process.argv.slice(2));
const RUNS = Number(args.runs || 6);
const IPC_RUNS = Number(args['ipc-runs'] || 10);
const OUT_DIR = path.resolve(args.out || path.join(REPO, '.baka-debug', 'perf'));
const CDP_PORT = Number(args['cdp-port'] || 9351);
const FRESH_PROFILE = Boolean(args['fresh-profile']);
const DATA_ROOT_EXPECTED = path.resolve(
  args['expect-data-root'] || path.join(OUT_DIR, 'isolated', 'data-root'),
);
const DATA_ROOT_GUARD = !args['no-data-root-guard'];

function defaultExe() {
  const candidates = [
    process.env.BAKA_PERF_EXE,
    process.env.CARGO_TARGET_DIR && path.join(process.env.CARGO_TARGET_DIR, 'release', 'baka-launcher.exe'),
    path.join(REPO, '..', 'w34-target', 'release', 'baka-launcher.exe'),
    path.join(REPO, 'src-tauri', 'target', 'release', 'baka-launcher.exe'),
  ].filter(Boolean);
  return candidates.find((p) => fs.existsSync(p)) || candidates[candidates.length - 1];
}

const EXE = path.resolve(args.exe || defaultExe());

// 精简 PATH（如本会话）可能不含 WindowsPowerShell 目录，用绝对路径兜底。
const POWERSHELL = (() => {
  const absolute = path.join(
    process.env.SystemRoot || 'C:\\Windows',
    'System32',
    'WindowsPowerShell',
    'v1.0',
    'powershell.exe',
  );
  return fs.existsSync(absolute) ? absolute : 'powershell.exe';
})();

/* ------------------------------- 工具函数 ------------------------------- */

function median(xs) {
  const a = [...xs].sort((x, y) => x - y);
  if (!a.length) return null;
  const mid = Math.floor(a.length / 2);
  return a.length % 2 ? a[mid] : (a[mid - 1] + a[mid]) / 2;
}

function summarize(xs) {
  const values = xs.filter((x) => typeof x === 'number' && Number.isFinite(x));
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  return {
    n: values.length,
    min: sorted[0],
    median: median(values),
    max: sorted[sorted.length - 1],
    mean: values.reduce((a, b) => a + b, 0) / values.length,
  };
}

const fmt = (n, digits = 1) => (n == null ? '-' : Number(n).toFixed(digits));

function freePort(start) {
  return new Promise((resolve) => {
    const tryPort = (port) => {
      const srv = net.createServer();
      srv.once('error', () => tryPort(port + 1));
      srv.once('listening', () => srv.close(() => resolve(port)));
      srv.listen(port, '127.0.0.1');
    };
    tryPort(start);
  });
}

function psSync(command) {
  const res = spawnSync(POWERSHELL, ['-NoProfile', '-NonInteractive', '-Command', command], {
    encoding: 'utf8',
  });
  return (res.stdout || '').trim();
}

/** 只杀 ExecutablePath 精确等于本 exe 的进程；绝不按镜像名兜底。 */
function killSamePath(exe) {
  const ps = `Get-CimInstance Win32_Process -Filter "Name='baka-launcher.exe'" | Where-Object { $_.ExecutablePath -eq ${JSON.stringify(exe)} } | ForEach-Object { taskkill /PID $_.ProcessId /T /F 2>$null | Out-Null }`;
  spawnSync(POWERSHELL, ['-NoProfile', '-NonInteractive', '-Command', ps], { stdio: 'ignore' });
}

function readStoragePointer() {
  const appdata = process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
  const file = path.join(appdata, 'dev.poboking.baka', 'launcher', 'storage.json');
  try {
    return { file, config: JSON.parse(fs.readFileSync(file, 'utf8')) };
  } catch {
    return { file, config: null };
  }
}

function guardDataRoot() {
  if (!DATA_ROOT_GUARD) return;
  const { file, config } = readStoragePointer();
  if (!config || !config.dataRoot) {
    throw new Error(
      `读不到隔离指针 ${file}。请先按 tools/perf-startup.mjs 头注释做 APPDATA junction 隔离，或显式 --no-data-root-guard。`,
    );
  }
  const actual = path.resolve(config.dataRoot);
  if (actual.toLowerCase() !== DATA_ROOT_EXPECTED.toLowerCase()) {
    throw new Error(
      `数据根未隔离：storage.json dataRoot=${config.dataRoot}，期望 ${DATA_ROOT_EXPECTED}。` +
        `拒绝在非隔离数据根上启动（红线：不写 D:\\BakaLauncher）。`,
    );
  }
}

function collectConditions() {
  const git = (gitArgs) => {
    const res = spawnSync('git', gitArgs, { cwd: REPO, encoding: 'utf8' });
    return (res.stdout || '').trim() || null;
  };
  const drives = psSync(
    "Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Name -in 'C','D' } | ForEach-Object { \"$($_.Name): free=$([math]::Round($_.Free/1GB,2))GB used=$([math]::Round($_.Used/1GB,2))GB\" }",
  );
  const procs = psSync(
    "Get-CimInstance Win32_Process -Filter \"Name='baka-launcher.exe' OR Name='cargo.exe' OR Name='rustc.exe'\" | Group-Object Name | ForEach-Object { \"$($_.Name)=$($_.Count)\" }",
  );
  const bakaProcs = psSync(
    "Get-CimInstance Win32_Process -Filter \"Name='baka-launcher.exe'\" | ForEach-Object { \"$($_.ProcessId):$($_.ExecutablePath)\" }",
  );
  const exeStat = fs.existsSync(EXE) ? fs.statSync(EXE) : null;
  const storage = readStoragePointer();
  return {
    collectedAt: new Date().toISOString(),
    node: process.version,
    platform: `${process.platform} ${os.release()}`,
    cpu: os.cpus()[0]?.model || 'unknown',
    logicalCores: os.cpus().length,
    totalMemGB: +(os.totalmem() / 1024 ** 3).toFixed(1),
    freeMemGB: +(os.freemem() / 1024 ** 3).toFixed(1),
    drives,
    buildProcs: procs || '(none)',
    bakaProcs: bakaProcs || '(none)',
    exe: {
      path: EXE,
      bytes: exeStat?.size ?? null,
      mtime: exeStat?.mtime.toISOString() ?? null,
    },
    gitHead: git(['rev-parse', 'HEAD']),
    gitStatus: git(['status', '--short', '--branch']),
    storagePointer: storage.config,
    storageFile: storage.file,
    runs: RUNS,
    ipcRuns: IPC_RUNS,
    cdpPort: CDP_PORT,
    webviewProfile: FRESH_PROFILE ? '<fresh per run>' : path.join(OUT_DIR, 'wv2'),
    dataRootGuard: DATA_ROOT_GUARD ? DATA_ROOT_EXPECTED : 'disabled',
  };
}

/* ------------------------------- 采样逻辑 ------------------------------- */

/** 持久 PowerShell 轮询主窗口可见；Node 收到 VISIBLE 行的墙钟时间即窗口可见时刻。 */
function startWindowVisiblePoller(pid) {
  const ps = `
$ErrorActionPreference='SilentlyContinue'
Add-Type -Namespace W -Name U -MemberDefinition '[DllImport("user32.dll")] public static extern bool IsWindowVisible(System.IntPtr h);'
$deadline=(Get-Date).AddSeconds(30)
while((Get-Date) -lt $deadline){
  $p=Get-Process -Id ${pid} -ErrorAction SilentlyContinue
  if($p -and $p.MainWindowHandle -ne [IntPtr]::Zero -and [W.U]::IsWindowVisible($p.MainWindowHandle)){ Write-Output 'VISIBLE'; break }
  Start-Sleep -Milliseconds 15
}`;
  const child = spawn(POWERSHELL, ['-NoProfile', '-NonInteractive', '-Command', ps], {
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'ignore'],
  });
  let resolveDone;
  const done = new Promise((resolve) => {
    resolveDone = resolve;
  });
  let visible = false;
  child.stdout.on('data', (chunk) => {
    if (String(chunk).includes('VISIBLE')) {
      visible = true;
      resolveDone();
    }
  });
  child.on('exit', () => resolveDone());
  return {
    done,
    get visible() {
      return visible;
    },
    stop() {
      try {
        child.kill();
      } catch {
        /* 已退 */
      }
    },
  };
}

async function waitCdpTarget(port, timeoutMs, pid) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const list = await cdpTargets(port);
    const pages = (list || []).filter((t) => t.type === 'page');
    const target =
      pages.find((t) => /tauri|localhost|127\.0\.0\.1|baka/i.test(t.url || '')) || pages[0] || null;
    if (target) return target;
    if (!alivePid(pid)) throw new Error('exe 进程在 CDP 就绪前退出（看 run.log）');
    await sleep(40);
  }
  return null;
}

const PAINT_JS = `(() => {
  const paints = performance.getEntriesByType('paint').map((e) => ({ name: e.name, start: e.startTime }));
  const root = document.getElementById('root');
  return {
    timeOrigin: performance.timeOrigin,
    now: performance.now(),
    paints,
    readyState: document.readyState,
    rootKids: root ? root.children.length : -1,
    href: location.href,
  };
})()`;

async function waitFirstPaint(page, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  while (Date.now() < deadline) {
    last = await evaluate(page, PAINT_JS).catch(() => null);
    if (last?.paints?.some((p) => p.name === 'first-paint')) {
      const fp = last.paints.find((p) => p.name === 'first-paint');
      return { timeOrigin: last.timeOrigin, start: fp.start, readyState: last.readyState, href: last.href };
    }
    await sleep(30);
  }
  return last?.paints?.length
    ? { timeOrigin: last.timeOrigin, start: last.paints[0].start, readyState: last.readyState, href: last.href }
    : null;
}

const INTERACTIVE_JS = `(() => {
  const view = document.querySelector('.stage .view');
  const skeleton = document.querySelector('.stage .skeleton-view');
  const empty = document.querySelector('.stage .empty');
  const list = document.querySelector('.stage ul.list');
  const winBtns = document.querySelectorAll('.win-btn').length;
  const topbar = Boolean(document.querySelector('.topbar-title'));
  return {
    view: Boolean(view),
    skeleton: Boolean(skeleton),
    empty: Boolean(empty),
    list: Boolean(list),
    winBtns,
    topbar,
    settled: Boolean(view) && !skeleton && (Boolean(empty) || Boolean(list)) && winBtns >= 4,
  };
})()`;

async function waitInteractive(page, poller, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  let dom = null;
  while (Date.now() < deadline) {
    dom = await evaluate(page, INTERACTIVE_JS).catch(() => null);
    if (dom?.settled && poller.visible) return { dom, at: Date.now() };
    await sleep(50);
  }
  return { dom, at: null };
}

const IPC_COMMANDS = [
  ['launcher_snapshot', '首屏 bootstrap 实际调用（实例+进程+任务快照）'],
  ['launcher_instance_list', '实例列表'],
  ['launcher_task_list', '任务列表'],
  ['launcher_process_list', '进程列表'],
  ['launcher_window_state', '窗口形态（useWindowState 挂载即调）'],
];

function ipcExpr(command, n) {
  return `(async () => {
    const cmd = ${JSON.stringify(command)};
    const n = ${Number(n)};
    const rows = [];
    for (let i = 0; i < n; i += 1) {
      const t0 = performance.now();
      let value;
      try {
        value = await window.__TAURI_INTERNALS__.invoke(cmd, {});
      } catch (e) {
        rows.push({ ms: null, bytes: 0, error: String((e && e.message) || e) });
        continue;
      }
      const ms = performance.now() - t0;
      let bytes = 0;
      try { bytes = new TextEncoder().encode(JSON.stringify(value)).length; } catch { bytes = 0; }
      rows.push({ ms, bytes });
    }
    return rows;
  })()`;
}

async function sampleIpc(page) {
  const out = {};
  for (const [command] of IPC_COMMANDS) {
    out[command] = await evaluate(page, ipcExpr(command, IPC_RUNS)).catch((err) => [
      { ms: null, bytes: 0, error: err.message },
    ]);
  }
  return out;
}

async function runOnce(index, port) {
  const runDir = path.join(OUT_DIR, `run-${index + 1}`);
  fs.mkdirSync(runDir, { recursive: true });
  if (FRESH_PROFILE) fs.rmSync(path.join(OUT_DIR, 'wv2'), { recursive: true, force: true });

  // 并行 lane 可能在会话中途换掉共享 APPDATA junction；每次启动前复核，错了就不启动。
  guardDataRoot();

  // 起前清掉同路径残留（只认 ExecutablePath），避免 CDP 打到旧实例。
  killSamePath(EXE);
  await sleep(300);

  const t0 = Date.now();
  const logFd = fs.openSync(path.join(runDir, 'run.log'), 'w');
  const record = { run: index + 1, startedAt: new Date(t0).toISOString(), errors: [] };
  const child = spawn(EXE, [], {
    cwd: path.dirname(EXE),
    detached: true,
    windowsHide: true,
    env: {
      ...process.env,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
      WEBVIEW2_USER_DATA_FOLDER: path.join(OUT_DIR, 'wv2'),
    },
    stdio: ['ignore', logFd, logFd],
  });
  child.unref();
  child.on('error', (err) => record.errors.push(`spawn error: ${err.message}`));

  record.pid = child.pid;
  let page = null;
  let poller = null;
  try {
    poller = startWindowVisiblePoller(child.pid);
    const target = await waitCdpTarget(port, 30000, child.pid);
    if (!target) throw new Error('CDP 30s 内无页面目标');
    record.cdpTargetUrl = target.url;
    record.spawnToCdpMs = Date.now() - t0;

    page = await connect(port);

    const paint = await waitFirstPaint(page, 15000);
    if (paint) {
      record.firstPaint = paint;
      record.spawnToFirstPaintMs = Math.max(0, Math.round(paint.timeOrigin + paint.start - t0));
    } else {
      record.errors.push('未取到 first-paint 条目');
    }

    const interactive = await waitInteractive(page, poller, 20000);
    record.dom = interactive.dom;
    if (interactive.at) {
      record.spawnToInteractiveMs = interactive.at - t0;
      if (record.spawnToFirstPaintMs != null) {
        record.firstPaintToInteractiveMs = record.spawnToInteractiveMs - record.spawnToFirstPaintMs;
      }
    } else {
      record.errors.push(`20s 内未达可交互：${JSON.stringify(interactive.dom)}`);
    }

    await poller.done;
    if (poller.visible) record.spawnToWindowMs = Date.now() - t0;
    if (record.spawnToWindowMs != null && record.spawnToFirstPaintMs != null) {
      // 首帧先于亮窗：前端双 rAF 后才发 ready，宿主随后 window.show()。取正的「首帧→窗口可见」。
      record.firstPaintToWindowMs = record.spawnToWindowMs - record.spawnToFirstPaintMs;
    }

    record.ipc = await sampleIpc(page);
    return record;
  } finally {
    poller?.stop();
    if (page) page.close();
    killPid(child.pid);
    await sleep(300);
    killSamePath(EXE);
    fs.closeSync(logFd);
  }
}

/* ------------------------------- 报告输出 ------------------------------- */

function mdTable(headers, rows) {
  const line = (cells) => `| ${cells.join(' | ')} |`;
  return [
    line(headers),
    line(headers.map(() => '---')),
    ...rows.map(line),
  ].join('\n');
}

function buildReport(conditions, records) {
  const startupMetrics = [
    ['spawnToCdpMs', 'spawn → CDP 页面目标'],
    ['spawnToFirstPaintMs', 'spawn → 前端 first-paint'],
    ['firstPaintToWindowMs', 'first-paint → 窗口可见'],
    ['spawnToWindowMs', 'spawn → 窗口可见'],
    ['spawnToInteractiveMs', 'spawn → 可交互'],
    ['firstPaintToInteractiveMs', 'first-paint → 可交互'],
  ];
  const startupRows = startupMetrics.map(([key, label]) => {
    const s = summarize(records.map((r) => r[key]));
    return [label, s ? s.n : 0, fmt(s?.min), fmt(s?.median), fmt(s?.max), fmt(s?.mean)];
  });

  const ipcRows = [];
  for (const [command, label] of IPC_COMMANDS) {
    const samples = records.flatMap((r) => (r.ipc?.[command] || []).map((s) => s.ms));
    const bytes = records.flatMap((r) => (r.ipc?.[command] || []).map((s) => s.bytes)).filter(Boolean);
    const s = summarize(samples);
    ipcRows.push([
      command,
      label,
      s ? s.n : 0,
      fmt(s?.min),
      fmt(s?.median),
      fmt(s?.max),
      bytes.length ? String(Math.max(...bytes)) : '-',
    ]);
  }

  const perRunRows = records.map((r) => [
    r.run,
    fmt(r.spawnToCdpMs),
    fmt(r.spawnToWindowMs),
    fmt(r.spawnToFirstPaintMs),
    fmt(r.spawnToInteractiveMs),
    fmt(r.firstPaintToInteractiveMs),
    r.cdpTargetUrl ? 'ok' : 'FAIL',
    r.errors.length ? r.errors.join('；') : '',
  ]);

  const lines = [];
  lines.push('# Baka Launcher 启动性能采样（w34 / 9634e34）');
  lines.push('');
  lines.push(`- 采集时间：${conditions.collectedAt}`);
  lines.push(`- exe：\`${conditions.exe.path}\`（${conditions.exe.bytes} bytes，mtime ${conditions.exe.mtime}）`);
  lines.push(`- git：${conditions.gitHead}（${conditions.gitStatus?.split('\n')[0] || ''}）`);
  lines.push(`- 机器：${conditions.cpu} / ${conditions.logicalCores} 逻辑核 / 内存 ${conditions.totalMemGB} GB（空闲 ${conditions.freeMemGB} GB）`);
  lines.push(`- 磁盘：${conditions.drives}`);
  lines.push(`- 采集时编译/同名进程：${conditions.buildProcs}；baka 进程：${conditions.bakaProcs}`);
  lines.push(`- 数据根指针：${conditions.storagePointer ? JSON.stringify(conditions.storagePointer) : '(读不到)'}`);
  lines.push(`- 采样：${RUNS} 次启动 × ${IPC_RUNS} 次 IPC；WebView2 profile=${conditions.webviewProfile}`);
  const cold = records[0];
  const warm = records.slice(1);
  const warmMed = (key) => summarize(warm.map((r) => r[key]))?.median;
  if (cold) {
    lines.push(
      `- 冷/热（按 run 序号）：run#1 spawn→可交互 ${fmt(cold.spawnToInteractiveMs)} ms、spawn→首帧 ${fmt(
        cold.spawnToFirstPaintMs,
      )} ms；run#2..#${records.length} 中位 spawn→可交互 ${fmt(warmMed('spawnToInteractiveMs'))} ms、spawn→首帧 ${fmt(
        warmMed('spawnToFirstPaintMs'),
      )} ms。无管理员权限无法清空 Windows standby list，不声称严格冷页缓存；会话前删除 wv2 画像可让 run#1 画像冷。`,
    );
  }
  lines.push('');
  lines.push('## 启动分段（ms）');
  lines.push('');
  lines.push(mdTable(['指标', 'n', 'min', 'median', 'max', 'mean'], startupRows));
  lines.push('');
  lines.push('## 首屏关键 IPC（渲染器侧往返，ms；payload 为响应 JSON UTF-8 字节）');
  lines.push('');
  lines.push(mdTable(['命令', '说明', 'n', 'min', 'median', 'max', 'payload 最大字节'], ipcRows));
  lines.push('');
  lines.push('## 逐次启动原始值（ms）');
  lines.push('');
  lines.push(
    mdTable(
      ['run', 'spawn→CDP', 'spawn→窗口', 'spawn→首帧', 'spawn→可交互', '首帧→可交互', 'CDP', '备注'],
      perRunRows,
    ),
  );
  lines.push('');
  lines.push('## 口径与限制');
  lines.push('');
  lines.push('- 窗口可见由独立 PowerShell 轮询 MainWindowHandle + IsWindowVisible，轮询间隔 15 ms，含 PS 启动开销，绝对值偏保守（可能高估数十 ms）。');
  lines.push('- first-paint 取 PerformancePaintTiming，时间锚定 performance.timeOrigin，与 Node 墙钟同源（系统 UTC）。');
  lines.push('- 可交互 = 库页 `.view` 落地、骨架 `.skeleton-view` 消失、`.empty`/`ul.list` 出现、4 个窗口按钮就位，且宿主窗口已可见。');
  lines.push('- 无管理员权限无法清空 Windows standby list；冷/热仅按 run 序号与是否删除 wv2 画像区分，不声称严格冷页缓存。');
  lines.push('- 隔离数据根为空实例库，IPC payload 为最小空态；真实 200 实例 payload 需在非隔离只读条件下另测，本脚本不写真实数据根。');
  lines.push('- IPC 计时含渲染器序列化、Tauri IPC、Rust handler 与返回序列化；payload 字节为渲染器侧 JSON 长度，与线上 serde 字节可能有细微差异。');
  return lines.join('\n');
}

async function main() {
  if (!fs.existsSync(EXE)) {
    throw new Error(`找不到 release exe：${EXE}（用 --exe 指定，或先 cargo build --release）`);
  }
  guardDataRoot();
  fs.mkdirSync(OUT_DIR, { recursive: true });

  const port = await freePort(CDP_PORT);
  const conditions = collectConditions();
  console.log('=== 测试条件 ===');
  console.log(JSON.stringify(conditions, null, 2));
  console.log(`\n=== 开始采样：${RUNS} 次启动，CDP 端口 ${port} ===\n`);

  const records = [];
  for (let i = 0; i < RUNS; i += 1) {
    process.stdout.write(`[run ${i + 1}/${RUNS}] 启动 ${path.basename(EXE)} … `);
    try {
      const record = await runOnce(i, port);
      records.push(record);
      console.log(
        `CDP ${fmt(record.spawnToCdpMs)}ms | 窗口 ${fmt(record.spawnToWindowMs)}ms | 首帧 ${fmt(
          record.spawnToFirstPaintMs,
        )}ms | 可交互 ${fmt(record.spawnToInteractiveMs)}ms${
          record.errors.length ? ` | ERROR: ${record.errors.join('；')}` : ''
        }`,
      );
    } catch (err) {
      console.log(`FAIL: ${err.message}`);
      records.push({ run: i + 1, errors: [err.message] });
      if (/数据根未隔离|读不到隔离指针/.test(err.message)) {
        console.error('数据根指针被并行 lane 改动，中止本轮采样，避免写到非隔离根。');
        break;
      }
    }
    await sleep(500);
  }

  const report = buildReport(conditions, records);
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const jsonFile = path.join(OUT_DIR, `perf-startup-${stamp}.json`);
  const mdFile = path.join(OUT_DIR, `perf-startup-${stamp}.md`);
  fs.writeFileSync(jsonFile, JSON.stringify({ conditions, records }, null, 2));
  fs.writeFileSync(mdFile, report);
  fs.writeFileSync(path.join(OUT_DIR, 'latest-report.md'), report);

  console.log('\n=== 报告（可直接贴进报告） ===\n');
  console.log(report);
  console.log(`\n原始 JSON：${jsonFile}`);
  console.log(`Markdown：${mdFile}`);
}

main().catch((err) => {
  console.error(`perf-startup 失败：${err.message}`);
  process.exit(1);
});
