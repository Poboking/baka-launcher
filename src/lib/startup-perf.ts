/**
 * 启动分段采集：只记 `performance.now()`（相对渲染器 timeOrigin），随
 * `launcher_window_ready` 一次性附带。宿主 `BAKA_PERF` 关闭时直接忽略该字段，
 * 前端不打日志、不发额外 IPC；开启时由 Rust 侧经既有 stderr 通道输出。
 */
export interface StartupPerfMark {
  name: string;
  t: number;
}

export interface StartupPerfReport {
  timeOrigin: number;
  marks: StartupPerfMark[];
}

const marks: StartupPerfMark[] = [];

export function markStartup(name: string): void {
  marks.push({ name, t: performance.now() });
}

export function collectStartupPerf(): StartupPerfReport {
  return { timeOrigin: performance.timeOrigin, marks: marks.slice() };
}
