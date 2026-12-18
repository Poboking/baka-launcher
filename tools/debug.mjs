#!/usr/bin/env node
/**
 * debug.mjs — 开发期调试工具链（CDP 驱动真壳）。
 *
 * 为什么存在：改一行前端就 `pnpm tauri build --debug` + 等 90 s + 猜坐标点击，是自我惩罚。
 * 这里把 WebView2 的 DevTools 协议接出来，之后一切都在命令行：
 * HMR 保持不变，元素按选择器点，截图不依赖窗口前台，也不受别的窗口遮挡。
 *
 * 会话：web 存 `.baka-debug/session-web.json`，真壳存 `session.json`（两份可同时活着）。
 *       `BAKA_DEBUG_SESSION` 可强制指定一份。
 *
 * 子命令：
 *   run [--exe path] [--isolated] [--cdp-port N]  # 起**已构建的 exe**（默认 release）带 CDP，等页面就绪
 *   serve [--port N] [--cdp-port N] [--fresh]   # 起 `pnpm tauri dev` 带 CDP，等页面就绪后返回
 *   web [--mock scene] [--route r] [--theme t]  # Edge 无头 + ?mock=1，不编译 Rust
 *   status                                      # 会话 + 页面健康
 *   targets                                     # 列全部页面 target（多窗口：遮罩 / 弹窗）
 *   state                                       # 一屏读完：前端状态 + 宿主窗口状态（含闸/尺寸/最大化）
 *   stop [--only web|shell] [--keep-vite]       # 默认两条回路全收
 *   eval "<js>"                                 # 页内求值（自动 await + JSON）
 *   wait "<js>" [--timeout ms]                  # 每 150 ms 求值，truthy 即成功
 *   click <选择器> [--index N]                  # CDP 派发真鼠标事件（中心点，elementFromPoint 自证）
 *   film <目录> [--frames N] [--interval ms]    # 连拍；--click <选择器> 先按再拍（动效验收）
 *   type "<文本>" [--clear]                     # 聚焦元素直插文本；--clear 先全选
 *   key <enter|escape|tab|...> [ctrl|alt|shift]
 *   shot <out.png> [--full] [--selector <sel>] [--delay ms] [--scale 1-8]
 *                                      # [--scale] 上采样像素：24px 图标要看笔画糊不糊只能靠它
 *   proto <variant> [--out file.png] [--theme t]
 *                                      # 拍 proto.html 里的纯前端方案原型（web 会话）
 *   trace [秒]                                  # 挂 Runtime/Log 收异常与 console，**不重载**
 *   console [秒]                                # 同上但先重载（排查白屏用）
 *   dom [--testid]                              # 关键节点清单 / testid 全表
 *   pause                                       # 卡死时中断，打调用栈
 *   invoke <命令> [JSON]                        # 直达 Tauri IPC（真命令面，不点按钮）
 *   log [n]                                     # dev.log / run.log 尾部
 *   nav <url> | reload                          # 导航 / 重载
 *
 * dev 现场（只在 web 会话）：
 *   open --route=settings --theme=dracula --scene=running
 *   scene running|fail-reads|offline|idle        # 切夹具场景，保留当前 route/theme
 *   mock fail|ok|list <命令>                     # 页内注入读失败 / 恢复，验「重试」回路
 *   sweep [--routes …] [--themes …] [--scenes …] [--after=选择器] [--tag=名]
 *                                      # 页面 × 主题 × 场景，一屏一张到 .baka-debug/sweep
 *
 * 用法：node tools/debug.mjs web && node tools/debug.mjs sweep
 * 多窗口：`--target=遮罩标签` 让本条命令落到那个窗口上（targets 先看有哪些）。
 */
import { spawn, spawnSync } from 'node:child_process';
import net from 'node:net';
import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SELF = fileURLToPath(import.meta.url);
const REPO = path.resolve(path.dirname(SELF), '..');
const STATE_DIR = path.join(REPO, '.baka-debug');
/**
 * web 与真壳各用一份会话文件。
 *
 * 以前共用 `session.json`：起一个 `run`（真 exe）就把正在验收的 web 会话顶掉，
 * 之后每条命令都打到 `tauri.localhost` 上——改的是前端，看到的却是旧界面。
 * 现在按模式分文件，`BAKA_DEBUG_SESSION` 仍可强制指定一份。
 */
const SESSION_FILES = {
  shell: path.join(STATE_DIR, 'session.json'),
  web: path.join(STATE_DIR, 'session-web.json'),
};
const SESSION_ENV = process.env.BAKA_DEBUG_SESSION || null;
const DEV_LOG = path.join(STATE_DIR, 'dev.log');

/** `--target=xxx`：本次调用的所有 CDP 操作落到哪个窗口上（多窗口时用）。 */
let TARGET_FILTER = null;

function argv() {
  const out = { _: [], flags: {} };
  const raw = process.argv.slice(2);
  for (let i = 0; i < raw.length; i += 1) {
    const token = raw[i];
    if (token.startsWith('--')) {
      // 只按**第一个** `=` 拆：`--after=text=存档` 的值里本来就带等号，
      // 旧写法 split('=') 会把值截成 `text`，选择器一路"没找到"。
      const body = token.slice(2);
      const eq = body.indexOf('=');
      const k = eq === -1 ? body : body.slice(0, eq);
      const v = eq === -1 ? undefined : body.slice(eq + 1);
      // `--exe path` 和 `--exe=path` 都得能用：后面那个不以 -- 开头的 token 当值吃。
      if (v === undefined && raw[i + 1] && !raw[i + 1].startsWith('--')) {
        out.flags[k] = raw[i + 1];
        i += 1;
      } else {
        out.flags[k] = v ?? true;
      }
    } else {
      out._.push(token);
    }
  }
  return out;
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * 读会话：`prefer` 是 'web' | 'shell'。
 *
 * 两份会话都可能存在（浏览器回路验前端、真壳验窗口行为，本来就该能同时活着）。
 * 选择顺序 = 模式匹配 > 进程还活着 > 写入更近。都不活也照常返回，
 * 让命令自己去报「CDP 不通」，而不是假装没有会话。
 */
function readSession(prefer) {
  const files = SESSION_ENV ? [SESSION_ENV] : Object.values(SESSION_FILES);
  const found = [];
  for (const file of files) {
    try {
      const data = JSON.parse(fs.readFileSync(file, 'utf8'));
      const mode = data.mode === 'web' ? 'web' : 'shell';
      found.push({ file, data, mode, alive: sessionAlive(data), mtime: fs.statSync(file).mtimeMs });
    } catch {
      /* 没有这份 */
    }
  }
  if (found.length === 0) return null;
  const live = found.filter((item) => item.alive);
  const pool = live.length > 0 ? live : found;
  pool.sort((left, right) => {
    const rank = (item) => (prefer ? (item.mode === prefer ? 1 : 0) : 0);
    return rank(right) - rank(left) || right.mtime - left.mtime;
  });
  return { ...pool[0].data, _file: pool[0].file };
}

function sessionAlive(data) {
  return [data.pid, data.edgePid, data.vitePid].some((pid) => pid && alivePid(pid));
}

function writeSession(value) {
  fs.mkdirSync(STATE_DIR, { recursive: true });
  const file = SESSION_ENV || SESSION_FILES[value.mode === 'web' ? 'web' : 'shell'];
  fs.writeFileSync(file, JSON.stringify(value, null, 2));
}

export async function cdpTargets(port) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(1500) });
    return await res.json();
  } catch {
    return null;
  }
}

/** `match` 命中 url / title / label 任一段即可：多窗口时用它指定挂哪个。 */
export async function pageTarget(port, match) {
  const list = await cdpTargets(port);
  if (!list) return null;
  const pages = list.filter((t) => t.type === 'page');
  if (match) {
    return (
      pages.find((t) => `${t.url} ${t.title}`.includes(match)) ||
      pages.find((t) => (t.url || '').includes(encodeURIComponent(match))) ||
      null
    );
  }
  return (
    pages.find((t) => /tauri|localhost|127\.0\.0\.1/.test(t.url || '')) || pages[0] || null
  );
}

/** 一次 CDP 连接：请求/响应按 id 配对，页面事件丢进 events（只留最近 200 条）。 */
export async function connect(port, match) {
  const target = await pageTarget(port, match);
  if (!target) throw new Error(`CDP 上没有${match ? `匹配「${match}」的` : ''}页面（127.0.0.1:${port}）——先跑 run/serve`);
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = () => reject(new Error('CDP WebSocket 打不开'));
  });
  let seq = 0;
  const pending = new Map();
  const events = [];
  ws.onmessage = (msg) => {
    let text = msg.data;
    if (typeof text !== 'string') {
      // 二进制帧（Blob / ArrayBuffer / Buffer）统一转成文本再解析，不然整条链路静默死掉。
      if (text instanceof ArrayBuffer) text = Buffer.from(text).toString('utf8');
      else if (ArrayBuffer.isView(text)) text = Buffer.from(text.buffer, text.byteOffset, text.byteLength).toString('utf8');
      else return;
    }
    let data;
    try {
      data = JSON.parse(text);
    } catch {
      return;
    }
    if (data.id && pending.has(data.id)) {
      const { resolve, reject } = pending.get(data.id);
      pending.delete(data.id);
      if (data.error) reject(new Error(data.error.message));
      else resolve(data.result);
    } else if (data.method) {
      events.push(data);
      if (events.length > 200) events.shift();
    }
  };
  const send = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++seq;
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify({ id, method, params }));
      setTimeout(() => {
        if (pending.delete(id)) reject(new Error(`${method} 超时`));
      }, 20000);
    });
  return { send, events, close: () => ws.close(), target };
}

/**
 * 每条命令都是新进程、新 CDP 会话，而 Emulation 的覆盖是**会话级**的：
 * 在 `viewport` 那次调用里设了，下一次 `shot` 连上来就是干净的 756×488。
 * 所以把它落盘，`withPage` 每次连上后重放一次。
 */
function viewportOverride() {
  try {
    return JSON.parse(fs.readFileSync(path.join(STATE_DIR, 'viewport.json'), 'utf8'));
  } catch {
    return null;
  }
}

export async function withPage(port, fn, match) {
  // `--target=xxx` 是全局的：遮罩那类第二个窗口只要在命令行上点名一次，
  // 后面 eval/shot/click/film 就全落到它身上，不必每个子命令各记一遍。
  const page = await connect(port, match ?? TARGET_FILTER);
  try {
    const view = viewportOverride();
    if (view?.width && view?.height) {
      await page
        .send('Emulation.setDeviceMetricsOverride', {
          width: view.width,
          height: view.height,
          deviceScaleFactor: view.dpr || 1,
          mobile: false,
        })
        .catch(() => undefined);
    }
    return await fn(page);
  } finally {
    page.close();
  }
}

/** 列全部页面 target：多窗口（遮罩、弹窗）时先看这里，再用 --target 挂上去。 */
async function cmdTargets() {
  const session = requireSession();
  const list = await cdpTargets(session.cdpPort);
  if (!list) return fail(`CDP ${session.cdpPort} 不通`);
  for (const t of list.filter((item) => item.type === 'page')) {
    console.log(`${t.title || '(无标题)'}\t${t.url}`);
  }
  return 0;
}

function evalError(res) {
  const detail = res?.exceptionDetails?.exception?.description || res?.exceptionDetails?.text;
  return detail ? new Error(`页内求值失败：${detail}`) : null;
}

/**
 * 页内求值。
 *
 * 不走 `Runtime.evaluate` 的 `awaitPromise` 参数：本机 Edge/WebView2 上它会静默挂住，
 * 现象是「每条命令都 20s 超时」，会被误读成渲染器卡死。也**不能**先带 `returnByValue`
 * 再判 subtype —— `returnByValue` 会把 promise 直接序列化成 `{}`，subtype 就判不出来了。
 * 所以：先不带 returnByValue 拿 RemoteObject，是 promise 就 awaitPromise，是对象就
 * 过一遍 JSON 往返，标量原样返回。
 */
export async function evaluate(page, expression, { awaitPromise = true } = {}) {
  const probe = await page.send('Runtime.evaluate', { expression, userGesture: true });
  const fail = evalError(probe);
  if (fail) throw fail;
  const result = probe.result || {};
  if (result.subtype === 'error') throw new Error(`页内异常：${result.description || '未知'}`);

  if (result.subtype === 'promise' && result.objectId) {
    if (!awaitPromise) return result.description;
    const awaited = await page.send('Runtime.awaitPromise', {
      promiseObjectId: result.objectId,
      returnByValue: true,
      generatePreview: false,
    });
    const rejected = evalError(awaited);
    if (rejected) throw new Error(`promise 拒绝：${rejected.message}`);
    const value = awaited.result || {};
    if (value.unserializableValue) return value.unserializableValue;
    return value.value;
  }

  if (result.type === 'object' && result.subtype !== 'null' && result.objectId) {
    const copy = await page.send('Runtime.callFunctionOn', {
      objectId: result.objectId,
      functionDeclaration: 'function () { return this }',
      returnByValue: true,
    });
    const bad = evalError(copy);
    if (bad) throw bad;
    return copy.result?.value;
  }
  if (result.unserializableValue) return result.unserializableValue;
  return result.value;
}

/* ------------------------------- 子命令 ------------------------------- */

/** 这个端口能不能自己绑上（被僵尸占着的端口探测会假阴，只有 bind 才说真话）。 */
function canListen(port) {
  return new Promise((resolve) => {
    const srv = net.createServer();
    srv.once('error', () => resolve(false));
    srv.once('listening', () => srv.close(() => resolve(true)));
    srv.listen(port, '127.0.0.1');
  });
}

/** TCP 连一下就知道有没有人听；vite 可能只绑 ::1，所以两条栈都试。 */
function portOpen(port, host) {
  return new Promise((resolve) => {
    const sock = net.connect({ port, host });
    const done = (ok) => {
      sock.destroy();
      resolve(ok);
    };
    sock.once('connect', () => done(true));
    sock.once('error', () => done(false));
    setTimeout(() => done(false), 900);
  });
}

async function portLive(port) {
  if (await portOpen(port, '127.0.0.1')) return true;
  return portOpen(port, '::1');
}

/**
 * 端口在听 ≠ 服务能用。
 *
 * 反复踩的坑：三个 vite 同时抢 `node_modules/.vite` 缓存目录，最后全卡在
 * 「bind 成功、accept 成功、永不回包」，`portOpen` 一律判活，于是自动化一路白屏，
 * 人还以为是自己代码写错了。所以就绪判定改打真 HTTP，并要求 index.html 形状对得上。
 */
async function httpReady(port, ms = 2500) {
  for (const host of ['127.0.0.1', 'localhost', '[::1]']) {
    try {
      const res = await fetch(`http://${host}:${port}/`, {
        signal: AbortSignal.timeout(ms),
        headers: { connection: 'close' },
      });
      if (!res.ok) continue;
      const html = await res.text();
      if (html.includes('<div id="root"')) return true;
    } catch {
      /* 换下一条栈 */
    }
  }
  return false;
}

async function waitHttp(port, deadlineMs) {
  const deadline = Date.now() + deadlineMs;
  while (Date.now() < deadline) {
    if (await httpReady(port)) return true;
    await sleep(400);
  }
  return false;
}

/**
 * 每个调试会话一份独立 vite 配置：`cacheDir` 挪出 `node_modules/.vite`。
 *
 * 直接用 `vite` 默认缓存目录时，`pnpm tauri dev`、调试会话、以及上一轮没退干净的
 * 僵尸进程会三方抢同一个 deps 缓存，esbuild 优化阶段互相等锁 —— 就是上面那个
 * 「端口在听但不回包」。配置放在 `.baka-debug/`，所以 `root` 要指回仓库。
 */
function writeViteConfig(port) {
  fs.mkdirSync(STATE_DIR, { recursive: true });
  const file = path.join(STATE_DIR, 'vite.debug.mjs');
  const body = `// 由 tools/debug.mjs 生成，不要手改
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));

export default defineConfig({
  root: resolve(here, '..'),
  plugins: [react()],
  clearScreen: false,
  cacheDir: resolve(here, 'vite-cache'),
  server: {
    port: ${port},
    strictPort: true,
    // chokidar 会从 root 递归建索引。src-tauri/target 有几十万个构建产物，
    // 不排除的话 dev server 起来后要闷头扫十几秒，表现成「端口在听、请求全超时」。
    watch: {
      ignored: [
        '**/src-tauri/target/**',
        '**/.baka-debug/**',
        '**/dist/**',
        '**/copy/**',
        '**/node_modules/**',
      ],
    },
  },
});
`;
  fs.writeFileSync(file, body);
  return file;
}

/** 谁在听这个端口（netstat 解析，不引第三方依赖）。 */
function portOwners(port) {
  if (process.platform !== 'win32') {
    const res = spawnSync('lsof', ['-ti', `tcp:${port}`, '-sTCP:LISTEN'], { encoding: 'utf8' });
    return (res.stdout || '').split(/\s+/).filter(Boolean).map(Number);
  }
  const res = spawnSync('netstat.exe', ['-ano', '-p', 'TCP'], { encoding: 'utf8' });
  const pids = new Set();
  for (const line of (res.stdout || '').split(/\r?\n/)) {
    const m = line.trim().match(/^TCP\s+\S+:(\d+)\s+\S+\s+LISTENING\s+(\d+)$/);
    if (m && Number(m[1]) === Number(port)) pids.add(Number(m[2]));
  }
  return [...pids];
}

/** 连同子进程一起收（vite 自己会拉起 esbuild 子进程，只 kill 父进程会留孤儿）。 */
export function killPid(pid) {
  if (!pid) return;
  const args = process.platform === 'win32' ? ['/PID', String(pid), '/T', '/F'] : ['-TERM', String(pid)];
  spawnSync(process.platform === 'win32' ? 'taskkill' : 'kill', args, { stdio: 'ignore' });
}

function edgeExe() {
  const candidates = [
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
  ];
  return candidates.find((item) => fs.existsSync(item)) || null;
}

/**
 * 纯浏览器回路：**不编译 Rust**。
 *
 * 前端改动 99% 的验收在浏览器里就够了（同一个 Chromium 内核、同样的 CSS），
 * 假宿主（`src/dev/mock.ts`）顶上 invoke 之后，库/详情/日志/工坊全都能点。
 * 只有真 IPC、窗口行为、打包产物才需要回 `serve`（真壳）。
 */
/**
 * dev 参数 → 查询串。
 *
 * 这些参数本来就写在 URL 里（`?mock=1&theme=…&route=…`），以前只能手拼。
 * `sweep` 逐页逐主题截图，靠的就是同一份构造。
 */
function devQuery(source) {
  const query = new URLSearchParams({ mock: '1' });
  if (typeof source.scene === 'string' && source.scene && source.scene !== 'default') query.set('scene', source.scene);
  if (typeof source.theme === 'string' && source.theme) query.set('theme', source.theme);
  if (typeof source.frame === 'string' && source.frame) query.set('frame', source.frame);
  if (typeof source.route === 'string' && source.route && source.route !== 'library') query.set('route', source.route);
  /**
   * `--q=auth=stamp`：给页面里那些"只有一处用到"的试验开关留的口子。
   * 每加一个试验就往这里塞一行硬编码，过两周就没人记得它还在生效。
   */
  if (typeof source.q === 'string' && source.q) {
    for (const [key, value] of new URLSearchParams(source.q)) query.set(key, value);
  }
  return query.toString();
}

async function cmdWeb(flags) {
  const cdpPort = Number(flags['cdp-port'] || 9334);

  /**
   * 先复用再起：`web` 跑第二遍时，上一轮的 Edge + vite 往往还活着。
   * 以前一律新起：新 vite 抢 1422、新 Edge 又抢同一个 CDP 端口——旧会话文件被覆盖，
   * 两个窗口同时挂在 CDP 上，`shot` 落到哪个全看运气（实际截出过上一页的设置页）。
   * `--fresh` 强制重来。
   */
  if (!flags.fresh) {
    const existing = readSession('web');
    if (
      existing?.mode === 'web' &&
      existing.cdpPort === cdpPort &&
      existing.vitePort &&
      (await httpReady(existing.vitePort)) &&
      page_target_alive(await pageTarget(cdpPort))
    ) {
      const url = `http://localhost:${existing.vitePort}/?${devQuery(flags)}`;
      await withPage(cdpPort, async (page) => {
        await page.send('Page.enable');
        await page.send('Page.navigate', { url });
        const deadline = Date.now() + 20000;
        while (Date.now() < deadline) {
          const ready = await evaluate(
            page,
            `(document.getElementById('root')?.children.length ?? 0) > 0`,
          ).catch(() => false);
          if (ready) return;
          await sleep(300);
        }
      });
      console.log(`复用已有 web 会话（vite ${existing.vitePort}，CDP ${cdpPort}）：${url}`);
      return 0;
    }
  }

  // 1420 常被别的项目占，1421 说不定还躺着上一轮的僵尸：能 bind 才算真空闲。
  let vitePort = Number(flags['vite-port'] || 0);
  if (!vitePort) {
    for (const candidate of [1421, 1422, 1423, 1424]) {
      if (await canListen(candidate)) {
        vitePort = candidate;
        break;
      }
    }
  }
  if (!vitePort) return fail('1421–1424 全被占，给 --vite-port 指定一个');
  const edge = edgeExe();
  if (!edge) return fail('找不到 msedge.exe');

  let vitePid = null;
  if (!(await httpReady(vitePort))) {
    // 在听但不回包 = 上一轮的僵尸（历史上累积到三个，全都不响应）。
    // 这种端口先收干净再起，否则新 vite 撞 1421 会 `strictPort` 失败、复用僵尸则永远白屏。
    for (const pid of portOwners(vitePort)) {
      console.log(`端口 ${vitePort} 的 pid ${pid} 不响应 HTTP，收掉`);
      killPid(pid);
    }
    await sleep(500);
    const out = fs.openSync(path.join(STATE_DIR, 'vite.log'), 'a');
    const viteBin = path.join(REPO, 'node_modules', 'vite', 'bin', 'vite.js');
    const conf = writeViteConfig(vitePort);
    // 直跑 vite 的 bin，不经 pnpm/cmd：少两层壳，退出码与输出都干净。
    const child = spawn(process.execPath, [viteBin, '--config', conf], {
      cwd: REPO,
      detached: true,
      windowsHide: true,
      stdio: ['ignore', out, out],
    });
    child.on('error', (err) => console.error(`起 vite 失败：${err.message}`));
    child.unref();
    vitePid = child.pid;
    if (!(await waitHttp(vitePort, 45000))) {
      return fail(`vite 45 s 内没有给出可用响应（.baka-debug/vite.log）`);
    }
  }

  const url = `http://localhost:${vitePort}/?${devQuery(flags)}`;
  const profile = path.join(STATE_DIR, 'edge');
  // `--size=2560x1440`：真机全屏就是这个宽度，1280 的预览看不出"内容列居中、标题却贴左边"。
  const size = /^[0-9]+x[0-9]+$/.test(String(flags.size || '')) ? String(flags.size) : '1280,860';
  const child = spawn(
    edge,
    [
      '--headless=new',
      `--remote-debugging-port=${cdpPort}`,
      `--user-data-dir=${profile}`,
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-gpu',
      '--hide-scrollbars',
      `--window-size=${size}`,
      url,
    ],
    { detached: true, windowsHide: true, stdio: 'ignore' },
  );
  child.on('error', (err) => console.error(`起 Edge 失败：${err.message}`));
  child.unref();

  const deadline = Date.now() + 30000;
  let target = null;
  while (Date.now() < deadline) {
    target = await pageTarget(cdpPort);
    if (target) break;
    await sleep(300);
  }
  if (!target) return fail(`Edge 的 CDP ${cdpPort} 没起来`);

  writeSession({ mode: 'web', edgePid: child.pid, vitePid, cdpPort, vitePort, startedAt: new Date().toISOString() });
  // 挂载是真就绪：`#root` 有子节点。Edge 的 target 先出现，页面可能还在白屏。
  let mounted = false;
  const mountDeadline = Date.now() + 20000;
  while (Date.now() < mountDeadline) {
    mounted = await withPage(cdpPort, (page) =>
      evaluate(page, `(document.getElementById('root')?.children.length ?? 0) > 0`),
    ).catch(() => false);
    if (mounted) break;
    await sleep(400);
  }
  console.log(`${mounted ? '就绪' : '页面已开但没挂载（跑 console 看异常）'}：${url}（CDP ${cdpPort}，不编译 Rust）`);
  return mounted ? 0 : 1;
}

async function cmdServe(flags) {
  const cdpPort = Number(flags['cdp-port'] || 9333);
  // 1420 常被别的项目占着（strictPort，撞上就整条 dev 起不来）。这里换到 1421，
  // 并同步改 devCsp —— 不然 HMR 的 ws 会被 CSP 拦掉，热更静默失效。
  const vitePort = Number(flags['vite-port'] || 1421);
  const existing = readSession();
  // web 会话（9334）和真壳会话（9333）是两条独立回路，web 还在跑不代表真壳在跑；
  // 不区分模式的话 `serve` 会看到 9334 有人应答就以为"已在跑"，直接返回什么都不做。
  if (existing && existing.mode !== 'web' && page_target_alive(await pageTarget(existing.cdpPort || cdpPort))) {
    console.log(`已在跑（pid ${existing.pid}, CDP ${existing.cdpPort}）——先 stop 或直接 status`);
    return 0;
  }

  fs.mkdirSync(STATE_DIR, { recursive: true });
  if (flags.fresh) {
    fs.writeFileSync(DEV_LOG, '');
    // 冷画像：确认是「页面自己起不来」还是「画像被占」，只在这一步删。
    // 上一个 WebView2 还可能攥着文件，删不掉就改个名——它照样是新的空画像。
    const wv2 = path.join(STATE_DIR, 'wv2');
    try {
      fs.rmSync(wv2, { recursive: true, force: true });
    } catch {
      try {
        fs.renameSync(wv2, `${wv2}.old-${Date.now()}`);
      } catch {
        /* 留给下次 */
      }
    }
  }
  const out = fs.openSync(DEV_LOG, 'a');
  // 无头：cmd.exe 一律 CREATE_NO_WINDOW（windowsHide）+ DETACHED_PROCESS，
  // 否则每跑一次 serve 就多一个黑色控制台窗口盖在桌面上。
  const win = process.platform === 'win32';
  const confPath = path.join(STATE_DIR, 'tauri.dev.json');
  // 真壳也走独立 vite 缓存目录：否则和调试会话/上一轮僵尸抢 `node_modules/.vite`。
  const viteConf = writeViteConfig(vitePort);
  const viteConfRel = path.relative(REPO, viteConf).replaceAll('\\', '/');
  const baseConf = JSON.parse(fs.readFileSync(path.join(REPO, 'src-tauri', 'tauri.conf.json'), 'utf8'));
  const devCsp = String(baseConf?.app?.security?.devCsp || '').replaceAll('1420', String(vitePort));
  fs.writeFileSync(
    confPath,
    JSON.stringify(
      {
        build: {
          devUrl: `http://localhost:${vitePort}`,
          beforeDevCommand: `pnpm exec vite --config ${viteConfRel} --port ${vitePort} --strictPort`,
        },
        app: { security: { devCsp } },
      },
      null,
      2,
    ),
  );
  const devArgs = `pnpm tauri dev --config .baka-debug/tauri.dev.json`;
  const child = win
    ? spawn('cmd.exe', ['/d', '/s', '/c', devArgs], {
        cwd: REPO,
        env: devEnv(cdpPort),
        // 必须 detached：不然调用方 shell 一收尾，vite/cargo 整棵树被连带 kill，
        // 表现为「exe 还在跑、1421 已经没人听、页面白屏」。
        detached: true,
        windowsHide: true,
        stdio: ['ignore', out, out],
      })
    : spawn('pnpm', ['tauri', 'dev', '--config', '.baka-debug/tauri.dev.json'], {
        cwd: REPO,
        env: devEnv(cdpPort),
        detached: true,
        stdio: ['ignore', out, out],
      });
  child.on('error', (err) => console.error(`起 tauri dev 失败：${err.message}`));
  child.unref();
  writeSession({
    pid: child.pid,
    cdpPort,
    vitePort,
    startedAt: new Date().toISOString(),
    log: DEV_LOG,
  });
  console.log(`tauri dev 已起（pid ${child.pid}, vite ${vitePort}），等 CDP ${cdpPort} …`);

  const deadline = Date.now() + Number(flags.timeout || 240000);
  let target = null;
  while (Date.now() < deadline) {
    target = await pageTarget(cdpPort);
    if (target && /tauri|localhost|127\.0\.0\.1/.test(target.url || '')) break;
    target = null;
    await sleep(600);
  }
  if (!target) {
    console.log(`等不到页面。dev.log 尾部：\n${tailLog(25)}`);
    return 1;
  }
  // 就绪 = React 真挂上了。只看 target 存在会假绿：白屏时 target 一样在。
  const readyDeadline = Date.now() + 60000;
  let mounted = false;
  while (Date.now() < readyDeadline) {
    mounted = await withPage(cdpPort, (page) =>
      evaluate(page, `(document.getElementById('root')?.children.length ?? 0) > 0`),
    ).catch(() => false);
    if (mounted) break;
    await sleep(400);
  }
  if (!mounted) {
    console.log(`页面没挂起来（60s）。跑 \`node tools/debug.mjs console\` 看异常。`);
    return 1;
  }
  console.log(`就绪：${target.url}`);
  return 0;
}

function devEnv(cdpPort) {
  return {
    ...process.env,
    // 只给 remote-debugging-port：Node 的 WS 客户端不需要 allow-origins（那是浏览器 DevTools 前端的事）。
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${cdpPort}`,
    // 独立 WebView2 画像：应用自己的画像可能被别的实例占着，抢锁时导航会静默停在 about:blank。
    WEBVIEW2_USER_DATA_FOLDER: path.join(STATE_DIR, 'wv2'),
    HTTP_PROXY: process.env.HTTP_PROXY || 'http://127.0.0.1:7890',
    HTTPS_PROXY: process.env.HTTPS_PROXY || 'http://127.0.0.1:7890',
    NO_PROXY: 'localhost,127.0.0.1,::1',
  };
}

function page_target_alive(target) {
  return Boolean(target);
}

/**
 * 起**已经构建好的 exe**（默认 release）并挂上 CDP。
 *
 * 为什么这条回路最重要：`serve` 跑的是 `tauri dev`（未优化 + devUrl），窗口行为、
 * 打包后的资源、启动耗时全跟玩家手上的 exe 不是一回事。以前没这条回路，验收 release
 * 只能靠"合成鼠标点击 + 全屏截图猜像素"——误差大到能把「按钮被拖动区吃掉」这种
 * 纯逻辑 bug 判成"动画没生效"。现在 release exe 也走 CDP：点击按选择器、截图由
 * 渲染器自己出、状态从 IPC 拿，不需要窗口在前台、不依赖屏幕坐标。
 *
 * 会话写进 `.session.json`，其余所有子命令都能直接用。
 */
async function cmdRun(flags) {
  const exe = flags.exe ? path.resolve(flags.exe) : path.join(REPO, 'src-tauri', 'target', 'release', 'baka-launcher.exe');
  if (!fs.existsSync(exe)) return fail(`没有这个 exe：${exe}\n先 pnpm tauri build --no-bundle`);
  if (process.platform !== 'win32') return fail('run 只处理 Windows 构建');

  const old = readSession('shell');
  if (old) {
    if (old.exe) killExe(old.exe);
    if (old.pid) killPid(old.pid);
    if (old._file) fs.rmSync(old._file, { force: true });
  }
  killExe(exe);
  // WebView2 的浏览器进程要退干净才放开画像锁，抢锁时页面会静默停在 about:blank。
  await sleep(700);

  const cdpPort = Number(flags['cdp-port'] || 9333);
  fs.mkdirSync(STATE_DIR, { recursive: true });
  const log = path.join(STATE_DIR, 'run.log');
  const out = fs.openSync(log, 'w');
  const child = spawn(exe, [], {
    cwd: path.dirname(exe),
    env: {
      ...process.env,
      // 唯一需要的外部开关：WebView2 的浏览器参数。应用代码零改动。
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${cdpPort}`,
      // 默认用应用**自己的**画像（主题、localStorage 与玩家一致）。
      // --isolated 才换空画像：只有排查"是不是画像脏了"时才需要。
      ...(flags.isolated ? { WEBVIEW2_USER_DATA_FOLDER: path.join(STATE_DIR, 'wv2') } : {}),
    },
    detached: true,
    stdio: ['ignore', out, out],
  });
  child.unref();
  writeSession({
    mode: 'exe',
    exe,
    pid: child.pid,
    cdpPort,
    log,
    startedAt: new Date().toISOString(),
  });
  console.log(`起 ${path.basename(exe)}（pid ${child.pid}，CDP ${cdpPort}，日志 ${path.relative(REPO, log)}）`);

  const deadline = Date.now() + Number(flags.timeout || 60000);
  let target = null;
  while (Date.now() < deadline) {
    target = await pageTarget(cdpPort);
    if (target) break;
    if (!alivePid(child.pid)) {
      console.log(`进程已退。run.log：\n${tailFile(log, 30)}`);
      return 1;
    }
    await sleep(300);
  }
  if (!target) {
    console.log(`等不到 CDP 页面（进程还在但没挂上调试端口）。run.log：\n${tailFile(log, 30)}`);
    return 1;
  }
  const ready = await waitMount(cdpPort, 60000);
  console.log(`${ready ? '就绪' : '页面没挂起来'}：${target.url}`);
  // 直出 `cargo build --release` 的 exe **没有** `custom-protocol` 特性，它会去加载
  // `devUrl`（localhost:1420）而不是内嵌的 dist；1420 上没跑 vite 就是一片 about:blank。
  // 这条提示在这里说，比让玩家对着一句"页面没挂起来"猜半天便宜。
  if (!ready && target.url.startsWith('http://localhost:1420')) {
    console.log('这个 exe 是 devUrl 版（`cargo build --release` 直出的不带 custom-protocol）。');
    console.log('要么先 `pnpm dev` 起 1420 再 run，要么用 `pnpm tauri build --no-bundle` 打真正的生产版。');
  }
  return ready ? 0 : 1;
}

/** 挂载 = React 真起了。只看 target 存在会假绿：白屏时 target 一样在。 */
async function waitMount(port, ms) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    const mounted = await withPage(port, (page) =>
      evaluate(page, `(document.getElementById('root')?.children.length ?? 0) > 0`),
    ).catch(() => false);
    if (mounted) return true;
    await sleep(400);
  }
  return false;
}

export function alivePid(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

function killExe(file) {
  spawnSync('taskkill', ['/IM', path.basename(file), '/F'], { stdio: 'ignore' });
}

/**
 * 一屏读完的状态快照：前端（主题 / 覆盖层 / 塌缩类 / 窗口按钮）+ 宿主（窗口真的
 * 在哪、多大、有没有最小化、动画闸有没有卡住）。
 *
 * 有了它，"动画播了吗"不用再看截图猜：`layerPresent` + `rootOpacity` + `host.ic`
 * 三个字段就直接说明这一跳走到了哪一步。
 */
async function cmdState() {
  const session = requireSession();
  return withPage(session.cdpPort, async (page) => {
    const ui = await evaluate(
      page,
      `(() => {
        const root = document.getElementById('root');
        const layer = document.querySelector('.baka-genie-layer');
        return {
          href: location.href,
          route: document.documentElement.dataset.route || location.hash || '',
          nodes: document.querySelectorAll('*').length,
          theme: document.documentElement.dataset.theme || null,
          rootClass: root ? root.className : null,
          rootOpacity: root ? getComputedStyle(root).opacity : null,
          htmlClass: document.documentElement.className,
          layer: layer ? { children: layer.children.length, opacity: getComputedStyle(layer).opacity } : null,
          canvases: document.querySelectorAll('canvas').length,
          collapse: (root?.className || '').includes('baka-genie-collapse'),
          title: (document.querySelector('.topbar-title') || {}).textContent || '',
          buttons: [...document.querySelectorAll('.win-btn')].map((b) => b.getAttribute('aria-label') || b.title || ''),
        };
      })()`,
    );
    let host;
    try {
      host = await evaluate(page, `window.__TAURI_INTERNALS__.invoke('launcher_window_state', {})`);
    } catch (err) {
      host = { error: err.message };
    }
    console.log(JSON.stringify({ session: { mode: session.mode, pid: session.pid, cdpPort: session.cdpPort }, ui, host }, null, 2));
    return 0;
  });
}

/** 挂 Runtime/Log 收一段时间（默认 5 s）的 console 与异常，**不重载**，不动页面状态。 */
async function cmdTrace(flags, secs) {
  const session = requireSession();
  const page = await connect(session.cdpPort);
  try {
    await page.send('Runtime.enable');
    await page.send('Log.enable');
    await sleep(Number(secs || 5) * 1000);
    const lines = [];
    for (const event of page.events) {
      if (event.method === 'Runtime.exceptionThrown') {
        const d = event.params.exceptionDetails;
        lines.push(`EXC  ${d.exception?.description || d.text}`);
      } else if (event.method === 'Runtime.consoleAPICalled') {
        const args = event.params.args.map((a) => a.value ?? a.description ?? '').join(' ');
        lines.push(`LOG  [${event.params.type}] ${args}`);
      } else if (event.method === 'Log.entryAdded') {
        const e = event.params.entry;
        lines.push(`NET  [${e.level}] ${e.text}${e.url ? ' ' + e.url : ''}`);
      }
    }
    console.log(lines.length ? lines.join('\n') : '(这段时间没有 console 输出，也没有异常)');
    return 0;
  } finally {
    page.close();
  }
}

/** 元素中心点 + 自证没被遮挡。`--index` 取第 N 个匹配（同 class 的按钮靠这个挑）。 */
async function boxOf(page, selector, index = 0) {
  return evaluate(
    page,
    `(() => {
      const list = [...document.querySelectorAll(${JSON.stringify(selector)})];
      const el = list[${Number(index) || 0}];
      if (!el) return { missing: true, count: list.length };
      el.scrollIntoView({ block: 'center', inline: 'center' });
      const r = el.getBoundingClientRect();
      const x = r.left + r.width / 2, y = r.top + r.height / 2;
      const hit = document.elementFromPoint(x, y);
      return {
        x, y, count: list.length,
        visible: r.width > 0 && r.height > 0,
        ok: Boolean(hit && (hit === el || el.contains(hit))),
        label: (el.textContent || el.getAttribute('aria-label') || '').trim().slice(0, 40),
      };
    })()`,
  );
}

/**
 * 连拍：动效验收的主力。
 *
 * `--click` 在同一条 CDP 会话里先拍一张、再派发点击、然后接着拍，所以"点下去
 * 之后发生了什么"一定有画面。窗口最小化之后渲染器会停止出帧，这里给每张图
 * 1.5 s 上限，超时就当"已经吸走了"收工——不为了最后一张图干等 20 s。
 */
async function cmdFilm(flags, outDir) {
  const session = requireSession();
  const frames = Number(flags.frames || 12);
  const interval = Number(flags.interval || 30);
  const dir = path.resolve(outDir || path.join(STATE_DIR, 'film'));
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });
  return withPage(session.cdpPort, async (page) => {
    const grab = async (i) => {
      const shot = await Promise.race([
        page.send('Page.captureScreenshot', { format: 'jpeg', quality: 72 }),
        sleep(1500).then(() => null),
      ]);
      if (!shot) return null;
      const file = path.join(dir, `f-${String(i).padStart(2, '0')}.jpg`);
      fs.writeFileSync(file, Buffer.from(shot.data, 'base64'));
      return file;
    };
    let shot = 0;
    const saved = [];
    const first = await grab(shot);
    if (!first) return fail('第一张就截不出来：页面没在出帧');
    saved.push(first);
    shot += 1;

    if (flags.click) {
      const box = await boxOf(page, flags.click, flags.index || 0);
      if (box?.missing) return fail(`${flags.click} 不存在（匹配 ${box.count} 个）`);
      if (!box.ok) return fail(`${flags.click} 中心被别的节点挡着`);
      for (const type of ['mousePressed', 'mouseReleased']) {
        await page.send('Input.dispatchMouseEvent', { type, x: box.x, y: box.y, button: 'left', clickCount: 1 });
      }
      console.log(`点了「${box.label}」(${Math.round(box.x)}, ${Math.round(box.y)})，开始连拍`);
    }
    for (let i = shot; i < frames; i += 1) {
      await sleep(interval);
      const file = await grab(i);
      if (!file) {
        console.log(`第 ${i} 张截不出来（窗口已最小化 / 渲染器停帧），收工`);
        break;
      }
      saved.push(file);
    }
    console.log(`${saved.length} 张 → ${dir}`);
    return 0;
  });
}

async function cmdStatus() {
  const session = readSession();
  if (!session) {
    console.log('没有会话——先 `node tools/debug.mjs serve`');
    return 1;
  }
  const target = await pageTarget(session.cdpPort);
  if (!target) {
    console.log(`CDP ${session.cdpPort} 无页面（进程可能已退）。dev.log 尾部：\n${tailLog(12)}`);
    return 1;
  }
  const info = await withPage(session.cdpPort, (page) =>
    evaluate(
      page,
      `({ title: document.title, url: location.href, route: location.hash, nodes: document.querySelectorAll('*').length, testids: [...document.querySelectorAll('[data-testid]')].length, notices: [...document.querySelectorAll('.notice-text')].map((n) => n.textContent) })`,
    ),
  );
  console.log(JSON.stringify({ mode: session.mode || 'shell', pid: session.pid, cdpPort: session.cdpPort, ...info }, null, 2));
  return 0;
}

/**
 * 会话文件之外的孤儿：上一轮会话文件被覆盖后就再也找不到它们了。
 *
 * 只收两类**能证明是本仓库的**进程：CDP 端口上命令行带 `baka-debug` 画像的浏览器；
 * 1421–1424（本工具专用的非默认 vite 端口）上命令行带 `vite` 的 node。
 * 1420 与系统浏览器一律不碰——那可能是玩家自己开着的 dev 或日常窗口。
 */
function sweepOrphans(ports) {
  const swept = [];
  for (const port of ports.cdp || []) {
    for (const pid of portOwners(port)) {
      const cmd = cmdlineOf(pid);
      if (!cmd.includes('baka-debug')) continue;
      killPid(pid);
      swept.push(`CDP ${port} 的 ${pid}`);
    }
  }
  for (const port of ports.vite || []) {
    for (const pid of portOwners(port)) {
      const cmd = cmdlineOf(pid);
      if (!/\bvite\b/i.test(cmd)) continue;
      killPid(pid);
      swept.push(`vite ${port} 的 ${pid}`);
    }
  }
  return swept;
}

function cmdlineOf(pid) {
  if (process.platform !== 'win32') {
    return spawnSync('ps', ['-p', String(pid), '-o', 'command='], { encoding: 'utf8' }).stdout || '';
  }
  const res = spawnSync(
    'powershell.exe',
    ['-NoProfile', '-NonInteractive', '-Command', `(Get-CimInstance Win32_Process -Filter "ProcessId=${pid}").CommandLine`],
    { encoding: 'utf8' },
  );
  return res.stdout || '';
}

/**
 * 收会话。默认把 web 与真壳两条回路都收干净——留下半条比全收更贵：
 * 僵尸 vite 会抢缓存，端口在听却不回包，下一轮所有自动化都白屏。
 * `--only=web|shell` 只收一条，`--keep-vite` 留 vite（冷启那 2 s 有时不想付）。
 */
async function cmdStop(flags = {}) {
  const only = typeof flags.only === 'string' ? flags.only : null;
  const targets = [];
  if (!only || only === 'web') {
    const web = readSession('web');
    if (web?.mode === 'web') targets.push(web);
  }
  if (!only || only === 'shell') {
    const shell = readSession('shell');
    if (shell && shell.mode !== 'web') targets.push(shell);
  }
  if (targets.length === 0) {
    // 会话文件没了但端口还在听：先扫一遍孤儿，别让下一次 `web` 撞上白屏。
    const swept = flags['keep-vite'] ? [] : sweepOrphans({ cdp: [9334, 9333], vite: [1421, 1422, 1423, 1424] });
    console.log(swept.length > 0 ? `没有会话，清掉孤儿：${swept.join('、')}` : '没有会话');
    return 0;
  }
  for (const session of targets) {
    if (session.mode === 'exe') {
      killPid(session.pid);
      killExe(session.exe);
    } else if (session.mode === 'web') {
      killPid(session.edgePid);
      if (!flags['keep-vite']) {
        if (session.vitePid) killPid(session.vitePid);
        for (const pid of portOwners(session.vitePort)) killPid(pid);
      }
    } else {
      try {
        process.kill(session.pid);
      } catch {
        /* 已经没了 */
      }
      // pnpm 会转一手 shell，真正跑 cargo/vite 的是孙进程：按端口和 exe 兜底收。
      if (process.platform === 'win32') {
        await new Promise((r) => {
          const p = spawn('taskkill', ['/PID', String(session.pid), '/T', '/F'], { stdio: 'ignore' });
          p.on('exit', r);
          p.on('error', r);
        });
        await new Promise((r) => {
          const p = spawn('taskkill', ['/IM', 'baka-launcher.exe', '/F'], { stdio: 'ignore' });
          p.on('exit', r);
          p.on('error', r);
        });
      }
    }
    if (session._file) fs.rmSync(session._file, { force: true });
    console.log(session.mode === 'web' ? '已收浏览器会话' + (flags['keep-vite'] ? '（vite 留着）' : '与 vite') : '已收真壳会话');
  }
  if (!flags['keep-vite']) {
    const swept = sweepOrphans({ cdp: [9334, 9333], vite: [1421, 1422, 1423, 1424] });
    if (swept.length > 0) console.log(`顺带清掉孤儿：${swept.join('、')}`);
  }
  return 0;
}

async function cmdEval(flags, expr) {
  const session = requireSession();
  return withPage(session.cdpPort, async (page) => {
    const value = await evaluate(page, expr);
    console.log(typeof value === 'string' ? value : JSON.stringify(value, null, 2));
    return 0;
  });
}

async function cmdWait(flags, expr) {
  const session = requireSession();
  const timeout = Number(flags.timeout || 30000);
  return withPage(session.cdpPort, async (page) => {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
      let value;
      try {
        value = await evaluate(page, expr);
      } catch {
        value = undefined;
      }
      if (value) {
        console.log(typeof value === 'string' ? value : JSON.stringify(value));
        return 0;
      }
      await sleep(150);
    }
    console.log(`等不到：${expr}（${timeout} ms）`);
    return 1;
  });
}

async function cmdClick(flags, selector) {
  const session = requireSession();
  return withPage(session.cdpPort, async (page) => {
    const box = await boxOf(page, selector, flags.index || 0);
    if (box?.missing) return fail(`找不到元素：${selector}（匹配 ${box.count} 个）`);
    if (!box.visible) return fail(`元素存在但不可见（0 尺寸）：${selector}`);
    if (!box.ok) return fail(`元素中心被别的节点挡着：${selector}`);
    for (const type of ['mousePressed', 'mouseReleased']) {
      await page.send('Input.dispatchMouseEvent', {
        type,
        x: box.x,
        y: box.y,
        button: 'left',
        clickCount: 1,
      });
    }
    console.log(`点了「${box.label}」(${Math.round(box.x)}, ${Math.round(box.y)})`);
    return 0;
  });
}

async function cmdType(flags, text) {
  const session = requireSession();
  return withPage(session.cdpPort, async (page) => {
    // 搜索框里追加字符和"换成另一个词"是两件事：--clear 先全选，插入即替换。
    if (flags.clear) {
      await evaluate(page, `(() => { const el = document.activeElement; if (el && el.select) { el.select(); return true } return false })()`);
    }
    await page.send('Input.insertText', { text });
    console.log(`已插入 ${text.length} 字符${flags.clear ? '（替换原内容）' : ''}`);
    return 0;
  });
}

async function cmdKey(flags, name, ...mods) {
  const session = requireSession();
  const map = {
    enter: { key: 'Enter', code: 'Enter', vk: 13, text: '\r' },
    escape: { key: 'Escape', code: 'Escape', vk: 27 },
    tab: { key: 'Tab', code: 'Tab', vk: 9 },
    space: { key: ' ', code: 'Space', vk: 32, text: ' ' },
    backspace: { key: 'Backspace', code: 'Backspace', vk: 8 },
    arrowdown: { key: 'ArrowDown', code: 'ArrowDown', vk: 40 },
    arrowup: { key: 'ArrowUp', code: 'ArrowUp', vk: 38 },
    arrowleft: { key: 'ArrowLeft', code: 'ArrowLeft', vk: 37 },
    arrowright: { key: 'ArrowRight', code: 'ArrowRight', vk: 39 },
    end: { key: 'End', code: 'End', vk: 35 },
    home: { key: 'Home', code: 'Home', vk: 36 },
  };
  const spec = map[String(name).toLowerCase()];
  if (!spec) return fail(`不认识的键：${name}`);
  const bits = { ctrl: 2, alt: 1, shift: 8, meta: 4 };
  const modifiers = mods.reduce((sum, m) => sum + (bits[String(m).toLowerCase()] || 0), 0);
  return withPage(session.cdpPort, async (page) => {
    await page.send('Input.dispatchKeyEvent', {
      type: 'keyDown',
      key: spec.key,
      code: spec.code,
      windowsVirtualKeyCode: spec.vk,
      nativeVirtualKeyCode: spec.vk,
      modifiers,
      text: spec.text,
    });
    await page.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key: spec.key,
      code: spec.code,
      windowsVirtualKeyCode: spec.vk,
      nativeVirtualKeyCode: spec.vk,
      modifiers,
    });
    console.log(`按了 ${name}`);
    return 0;
  });
}

/**
 * 方案预览截图：`proto a [--out path] [--theme t]`。
 *
 * 走 web 会话（vite + 无头 Edge），打开 `proto.html?variant=a`，等原型挂载后
 * 按浏览器视口原尺寸抓一张。纯前端、不编译 Rust；设计方案迭代时一条命令出图。
 */
async function cmdProto(flags, name) {
  const session = requireSession('web');
  if (session.mode !== 'web') return fail('proto 只在 web 会话上用（先 node tools/debug.mjs web）');
  const variant = String(name || 'a').toLowerCase();
  if (!/^[a-z0-9-]+$/.test(variant)) return fail('用法：proto <variant> [--out file.png] [--theme ice]');
  const query = new URLSearchParams({ variant });
  if (typeof flags.theme === 'string' && flags.theme) query.set('theme', flags.theme);
  if (typeof flags.layout === 'string' && flags.layout) query.set('layout', flags.layout);
  if (typeof flags.sort === 'string' && flags.sort) query.set('sort', flags.sort);
  if (typeof flags.view === 'string' && flags.view) query.set('view', flags.view);
  const url = `http://localhost:${session.vitePort}/proto.html?${query}`;
  const out = path.resolve(flags.out || path.join(STATE_DIR, 'proto', `scheme-${variant}.png`));
  return withPage(session.cdpPort, async (page) => {
    await page.send('Page.enable');
    await page.send('Page.navigate', { url });
    const deadline = Date.now() + 15000;
    let ready = false;
    while (Date.now() < deadline) {
      ready = await evaluate(page, `!!document.querySelector('[data-proto-ready]')`).catch(() => false);
      if (ready) break;
      await sleep(150);
    }
    if (!ready) return fail(`原型 ${variant} 没挂载出来：${url}`);
    // 字体与布局稳定一帧再抓。
    await sleep(Number(flags.delay ?? 350));
    const { data } = await page.send('Page.captureScreenshot', { format: 'png' });
    fs.mkdirSync(path.dirname(out), { recursive: true });
    fs.writeFileSync(out, Buffer.from(data, 'base64'));
    console.log(out);
    return 0;
  });
}

async function cmdShot(flags, out) {
  const session = requireSession();
  const file = path.resolve(out);
  return withPage(session.cdpPort, async (page) => {
    // 入场动画、揭示转场还没落地就抓图，会把"正在淡入"判成"没有内容"。
    if (flags.delay) await sleep(Number(flags.delay));
    const params = { format: 'png' };
    // `--scale=4`：把特写图上采样到 4 倍像素。24px 的图标在 1x 只有 24 个像素，
    // 放大看笔画/斜叠是不是糊成一团，只能靠这个（CDP 的 clip.scale 就是干这个的）。
    const scale = Math.min(8, Math.max(1, Number(flags.scale) || 1));
    if (flags.selector) {
      // 元素特写：clip 用视口坐标，正好是 getBoundingClientRect 的空间。
      const box = await boxOf(page, flags.selector, flags.index || 0);
      if (box?.missing) return fail(`找不到元素：${flags.selector}`);
      const rect = await evaluate(
        page,
        `(() => {
          const el = [...document.querySelectorAll(${JSON.stringify(flags.selector)})][${Number(flags.index) || 0}];
          const r = el.getBoundingClientRect();
          return { x: r.left, y: r.top, width: r.width, height: r.height };
        })()`,
      );
      params.clip = { ...rect, scale };
    } else if (flags.full) {
      const metrics = await page.send('Page.getLayoutMetrics');
      const size = metrics.cssContentSize || metrics.contentSize;
      params.captureBeyondViewport = true;
      params.clip = { x: 0, y: 0, width: size.width, height: size.height, scale };
    } else if (scale > 1) {
      params.clip = { x: 0, y: 0, width: 1280, height: 860, scale };
    }
    const { data } = await page.send('Page.captureScreenshot', params);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, Buffer.from(data, 'base64'));
    console.log(file);
    return 0;
  });
}

/** 主线程卡死排查：暂停执行拿调用栈。页面死循环时 evaluate 会挂，但 Debugger 仍能中断。 */
async function cmdPause(flags, depth) {
  const session = requireSession();
  const page = await connect(session.cdpPort);
  try {
    await page.send('Debugger.enable');
    const picked = new Promise((resolve) => {
      const started = Date.now();
      const timer = setInterval(() => {
        const hit = page.events.find((e) => e.method === 'Debugger.paused');
        if (hit || Date.now() - started > Number(flags.timeout || 5000)) {
          clearInterval(timer);
          resolve(hit || null);
        }
      }, 100);
    });
    await page.send('Debugger.pause').catch(() => {});
    const hit = await picked;
    if (!hit) {
      console.log('没暂停下来（页面可能没有被卡住，或者已经空闲）');
      return 1;
    }
    const frames = hit.params.callFrames.slice(0, Number(depth || 12));
    for (const frame of frames) {
      const where = frame.url ? `${frame.url}:${frame.location.lineNumber + 1}:${frame.location.columnNumber + 1}` : '(native)';
      console.log(`${frame.functionName || '<anonymous>'}  ${where}`);
    }
    return 0;
  } finally {
    page.close();
  }
}

/** 白屏排查：开 Runtime/Log 后重载，把异常、console、网络失败全收上来。 */
async function cmdConsole(flags, secs) {
  const session = requireSession();
  const page = await connect(session.cdpPort);
  try {
    await page.send('Runtime.enable');
    await page.send('Log.enable');
    await page.send('Page.enable');
    await page.send('Page.reload', { ignoreCache: true });
    await sleep(Number(secs || 4) * 1000);
    const lines = [];
    for (const event of page.events) {
      if (event.method === 'Runtime.exceptionThrown') {
        const d = event.params.exceptionDetails;
        lines.push(`EXC  ${d.exception?.description || d.text}`);
      } else if (event.method === 'Runtime.consoleAPICalled') {
        lines.push(`LOG  [${event.params.type}] ${event.params.args.map((a) => a.value ?? a.description ?? '').join(' ')}`);
      } else if (event.method === 'Log.entryAdded') {
        const e = event.params.entry;
        lines.push(`NET  [${e.level}] ${e.text}${e.url ? ' ' + e.url : ''}`);
      }
    }
    console.log(lines.length ? lines.join('\n') : '(没有错误，也没 console 输出)');
    const state = await evaluate(
      page,
      `({ href: location.href, ready: document.readyState, nodes: document.querySelectorAll('*').length, rootKids: document.getElementById('root')?.children.length ?? -1 })`,
    );
    console.log(JSON.stringify(state));
    return 0;
  } finally {
    page.close();
  }
}

async function cmdNav(flags, url) {
  const session = requireSession();
  const target = url || `http://localhost:${session.vitePort || 1421}/`;
  return withPage(session.cdpPort, async (page) => {
    await page.send('Page.enable');
    await page.send('Page.navigate', { url: target });
    console.log(`导航到 ${target}`);
    return 0;
  });
}

async function cmdReload() {
  const session = requireSession();
  return withPage(session.cdpPort, async (page) => {
    await page.send('Page.reload', { ignoreCache: false });
    console.log('已重载');
    return 0;
  });
}

/* --------------------------- dev 参数 / 场景 --------------------------- */

/** 导航到一个 dev 参数组合并等真挂载（`?mock=1&…`）。 */
async function openDev(session, flags) {
  const url = `http://localhost:${session.vitePort}/?${devQuery(flags)}`;
  const settle = Number(flags.settle ?? 1200);
  return withPage(session.cdpPort, async (page) => {
    await page.send('Page.enable');
    await page.send('Page.navigate', { url });
    const deadline = Date.now() + 15000;
    while (Date.now() < deadline) {
      const ready = await evaluate(
        page,
        `(document.getElementById('root')?.children.length ?? 0) > 0`,
      ).catch(() => false);
      if (ready) break;
      await sleep(300);
    }
    await sleep(settle);
    return url;
  });
}

/** `open --route=settings --theme=dracula --scene=running`：一次把页面送到指定现场。 */
async function cmdOpen(flags) {
  const session = requireSession('web');
  if (session.mode !== 'web') return fail('open 只在 web 会话上用（?mock=1）；真壳请用 nav');
  const url = await openDev(session, flags);
  console.log(`已打开 ${url}`);
  return 0;
}

/**
 * 切换夹具场景：`scene running` / `scene fail-reads` / `scene idle`。
 *
 * 保留当前 route 与 theme——验的是"运行中禁用装包"，不该顺带把玩家位置重置。
 */
async function cmdScene(flags, name) {
  const session = requireSession('web');
  if (session.mode !== 'web') return fail('scene 只在 web 会话上用（?mock=1）');
  // 路由是 React 状态、不写 URL：从 URL 的 `?route=` 读只能拿到「进来时直开的那一页」，
  // 点进实例详情再切场景会掉回库页。App 在 dev 把路由挂在 `documentElement.dataset.route`。
  const current = await withPage(session.cdpPort, (page) =>
    evaluate(
      page,
      `(() => {
        const live = document.documentElement.dataset.route || '';
        const fromUrl = new URL(location.href).searchParams.get('route') || '';
        return { route: live.startsWith('instance:') ? live.slice(9) : live || fromUrl, theme: new URL(location.href).searchParams.get('theme') || '' };
      })()`,
    ),
  ).catch(() => ({ route: '', theme: '' }));
  const url = await openDev(session, {
    ...flags,
    scene: name,
    route: flags.route ?? current.route,
    theme: flags.theme ?? current.theme,
  });
  console.log(`场景 → ${name || 'idle'}：${url}`);
  return 0;
}

/**
 * 页内失败注入：`mock fail launcher_save_list` / `mock ok launcher_save_list` / `mock list`。
 * 用来走完"读失败 → 重试 → 成功"这条回路，不必重载页面。
 */
async function cmdMock(flags, ...rest) {
  const session = requireSession('web');
  if (session.mode !== 'web') return fail('mock 只在 web 会话上用（?mock=1）');
  const [action, command] = rest;
  if (action !== 'fail' && action !== 'ok' && action !== 'list') {
    return fail('用法：mock fail <命令> | mock ok <命令> | mock list');
  }
  return withPage(session.cdpPort, async (page) => {
    const value = await evaluate(page, `(() => {
      const mock = window.__bakaMock;
      if (!mock) return { error: '页面上没有 __bakaMock：URL 里少了 ?mock=1' };
      if (${JSON.stringify(action)} === 'list') return { failing: mock.list(), scene: mock.scene };
      if (${JSON.stringify(action)} === 'fail') mock.fail(${JSON.stringify(command)});
      else mock.ok(${JSON.stringify(command)});
      return { failing: mock.list() };
    })()`);
    console.log(JSON.stringify(value));
    return 0;
  });
}

/**
 * 全站扫图：既有的页面 × 主题 × 场景，一屏一张。
 *
 * 为什么值得一条命令：改主题 token 最怕"只看了自己改的那一页"。这里把库 / 详情 /
 * 任务 / 工坊 / 设置 × 亮暗两套跑一遍，出的图放在 `.baka-debug/sweep/`，
 * 不点、不猜、不靠窗口前台。
 */
async function cmdSweep(flags) {
  const session = requireSession('web');
  if (session.mode !== 'web') return fail('sweep 只在 web 会话上用（?mock=1）');
  const dir = path.resolve(flags.out || path.join(STATE_DIR, 'sweep'));
  fs.mkdirSync(dir, { recursive: true });

  const instanceId = flags.instance || '265d8a23';
  const routeList = String(flags.routes || 'library,instance,tasks,workshop,settings')
    .split(',')
    .map((route) => route.trim())
    .filter(Boolean)
    .map((route) => (route === 'instance' ? instanceId : route));
  const themeList = String(flags.themes || 'ice,midnight').split(',').map((item) => item.trim()).filter(Boolean);
  const sceneList = String(flags.scenes || '').split(',').map((item) => item.trim()).filter(Boolean);

  const combos = [];
  for (const scene of sceneList.length ? sceneList : ['']) {
    for (const theme of themeList) {
      for (const route of routeList) combos.push({ scene, theme, route });
    }
  }

  const shots = [];
  for (const combo of combos) {
    const url = await openDev(session, { ...flags, scene: combo.scene, theme: combo.theme, route: combo.route });
    // `--after='text=存档'` / `--after='[role=tab]…'`：截详情页的某个标签（概览之外的页只有点过才有）。
    if (typeof flags.after === 'string' && flags.after) {
      const spec = flags.after.startsWith('text=')
        ? `[...document.querySelectorAll('button,[role=tab],a')].find((n) => n.textContent.trim() === ${JSON.stringify(flags.after.slice(5))})`
        : `document.querySelector(${JSON.stringify(flags.after)})`;
      const hit = await withPage(session.cdpPort, (page) =>
        evaluate(
          page,
          `(() => {
            const node = ${spec};
            if (!node) return 'missing';
            node.click();
            return 'clicked';
          })()`,
        ),
      );
      if (hit !== 'clicked') console.log(`  ! --after 没找到：${flags.after}`);
      await sleep(Number(flags.settle || 600));
    }
    const name = [combo.theme, combo.scene || 'idle', combo.route, flags.tag].filter(Boolean).join('-') + '.png';
    const file = path.join(dir, name);
    await withPage(session.cdpPort, async (page) => {
      const { data } = await page.send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(file, Buffer.from(data, 'base64'));
    });
    shots.push(file);
    console.log(`✓ ${name}  ${url}`);
  }
  console.log(`\n${shots.length} 张 → ${dir}`);
  return 0;
}

async function cmdDom(flags) {
  const session = requireSession();
  return withPage(session.cdpPort, async (page) => {
    if (flags.testid) {
      const list = await evaluate(
        page,
        `[...document.querySelectorAll('[data-testid]')].map((el) => ({ id: el.dataset.testid, text: (el.textContent || '').trim().slice(0, 30), tag: el.tagName.toLowerCase() }))`,
      );
      console.log(JSON.stringify(list, null, 2));
      return 0;
    }
    const tree = await evaluate(
      page,
      `(() => {
        const lines = [];
        const walk = (node, depth) => {
          if (depth > 4 || lines.length > 120) return;
          for (const el of node.children) {
            const cls = (el.className && typeof el.className === 'string' ? el.className : '').split(/\\s+/).filter(Boolean).slice(0, 3).join('.');
            const id = el.dataset.testid ? ' #' + el.dataset.testid : '';
            const own = [...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.textContent.trim()).join(' ').slice(0, 40);
            lines.push('  '.repeat(depth) + el.tagName.toLowerCase() + (cls ? '.' + cls : '') + id + (own ? '  «' + own + '»' : ''));
            walk(el, depth + 1);
          }
        };
        walk(document.body, 0);
        return lines.join('\\n');
      })()`,
    );
    console.log(tree);
    return 0;
  });
}

async function cmdInvoke(flags, command, json) {
  const session = requireSession();
  const args = json ? JSON.parse(json) : {};
  return withPage(session.cdpPort, async (page) => {
    const value = await evaluate(
      page,
      `window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)})`,
    );
    console.log(JSON.stringify(value, null, 2));
    return 0;
  });
}

function tailFile(file, n = 20) {
  try {
    return fs.readFileSync(file, 'utf8').split('\n').slice(-n).join('\n');
  } catch {
    return `(没有 ${path.basename(file)})`;
  }
}

function tailLog(n = 20) {
  return tailFile(DEV_LOG, n);
}

async function cmdLog(flags, count) {
  const session = readSession();
  console.log(tailFile(session?.log || DEV_LOG, Number(count || flags.n || 40)));
  return 0;
}

function requireSession(prefer) {
  const session = readSession(prefer);
  if (!session) {
    console.log('没有会话——先 `node tools/debug.mjs web`（前端）或 `serve` / `run`（真壳）');
    process.exit(1);
  }
  return session;
}

/**
 * 视口尺寸：`viewport 2560x1440` / `viewport reset`。
 *
 * `--window-size` 在部分 Edge 构建上不生效（实际拿到 756×488），而"全屏布局对不对"
 * 恰恰只能在 2560 宽下看。CDP 的 Emulation 是确定的：设一次，之后所有截图都是这个尺寸。
 */
async function cmdViewport(flags, size) {
  const session = requireSession();
  const file = path.join(STATE_DIR, 'viewport.json');
  if (!size || size === 'reset') {
    fs.rmSync(file, { force: true });
    await withPage(session.cdpPort, (page) => page.send('Emulation.clearDeviceMetricsOverride').catch(() => undefined));
    console.log('已还原视口（后续命令按窗口真实尺寸）');
    return 0;
  }
  const matched = String(size).match(/^([0-9]+)x([0-9]+)$/);
  if (!matched) return fail('用法：viewport 2560x1440 / viewport reset');
  const view = { width: Number(matched[1]), height: Number(matched[2]), dpr: Number(flags.dpr || 1) };
  fs.mkdirSync(STATE_DIR, { recursive: true });
  fs.writeFileSync(file, JSON.stringify(view));
  await withPage(session.cdpPort, (page) =>
    page.send('Emulation.setDeviceMetricsOverride', {
      width: view.width,
      height: view.height,
      deviceScaleFactor: view.dpr,
      mobile: false,
    }),
  );
  console.log(`视口 → ${view.width}×${view.height}（dpr ${view.dpr}，已落盘，后续命令沿用）`);
  return 0;
}

function fail(message) {
  console.error(message);
  return 1;
}

/* ------------------------------- 入口 ------------------------------- */

const { _, flags } = argv();
const [cmd, ...rest] = _;
TARGET_FILTER = typeof flags.target === 'string' ? flags.target : null;
const routes = {
  targets: () => cmdTargets(),
  run: () => cmdRun(flags),
  web: () => cmdWeb(flags),
  serve: () => cmdServe(flags),
  status: () => cmdStatus(),
  state: () => cmdState(),
  stop: () => cmdStop(flags),
  eval: () => cmdEval(flags, rest.join(' ')),
  wait: () => cmdWait(flags, rest.join(' ')),
  click: () => cmdClick(flags, rest[0]),
  film: () => cmdFilm(flags, rest[0]),
  type: () => cmdType(flags, rest.join(' ')),
  key: () => cmdKey(flags, rest[0], ...rest.slice(1)),
  shot: () => cmdShot(flags, rest[0] || path.join(STATE_DIR, 'shot.png')),
  proto: () => cmdProto(flags, rest[0]),
  trace: () => cmdTrace(flags, rest[0]),
  console: () => cmdConsole(flags, rest[0]),
  pause: () => cmdPause(flags, rest[0]),
  nav: () => cmdNav(flags, rest[0]),
  reload: () => cmdReload(),
  open: () => cmdOpen(flags),
  scene: () => cmdScene(flags, rest[0]),
  mock: () => cmdMock(flags, ...rest),
  sweep: () => cmdSweep(flags),
  viewport: () => cmdViewport(flags, rest[0]),
  dom: () => cmdDom(flags),
  invoke: () => cmdInvoke(flags, rest[0], rest[1]),
  log: () => cmdLog(flags, rest[0]),
};

// 被 perf-startup.mjs 等脚本 import 时只复用 CDP 客户端，不执行 CLI 路由；
// 只有直接 `node tools/debug.mjs <cmd>` 才进入下面的分发。
const isMainModule = process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url;

if (isMainModule) {
  if (!cmd || cmd === 'help' || cmd === '-h') {
    console.log(fs.readFileSync(SELF, 'utf8').split('*/')[0].replace(/^\/\*\*?/, ''));
    process.exit(0);
  }

  if (!routes[cmd]) {
    console.error(`不认识的子命令：${cmd}`);
    process.exit(1);
  }

  routes[cmd]()
    .then((code) => process.exit(code ?? 0))
    .catch((err) => {
      console.error(err?.message || String(err));
      process.exit(1);
    });
}
