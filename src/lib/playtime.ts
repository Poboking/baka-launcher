/** 从真实日志会话汇总游玩时长：总时长 + 最近 14 天每日分钟。纯函数，便于复用与核对。 */
import type { LogSession, ProcessStatus } from '../api/types';

export interface PlaytimeDay {
  key: string;
  label: string;
  full: string;
  minutes: number;
}

export interface PlaytimeSummary {
  totalMinutes: number;
  days: PlaytimeDay[];
}

function localDayStart(timestamp: number): number {
  const date = new Date(timestamp);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

function dayKey(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/**
 * 最近 14 天（含今天）的游玩统计。
 *
 * 未结束的会话只认当前正在跑的这一条：日志目录里可能留着上次异常退出没来得及封口的
 * 会话，拿它们一路累加到 `now` 会把整段停机时间算成游玩。跨零点的会话按本地日界拆开。
 */
export function summarizePlaytime(
  sessions: LogSession[],
  options: {
    running?: boolean;
    status?: ProcessStatus | null;
    now?: number;
    days?: number;
  } = {},
): PlaytimeSummary {
  const now = options.now ?? Date.now();
  const dayCount = options.days ?? 14;
  const running = options.running === true;
  const status = options.status ?? null;
  const intervals: Array<[number, number]> = [];

  let activeMatched = false;
  for (const session of sessions) {
    const start = Date.parse(session.startedAt);
    if (!Number.isFinite(start)) continue;
    let end: number;
    if (session.endedAt) {
      end = Date.parse(session.endedAt);
      if (!Number.isFinite(end)) continue;
    } else if (running) {
      const sameSession = status?.sessionId != null && status.sessionId === session.id;
      const sameStart = status?.startedAt != null && status.startedAt === session.startedAt;
      if (!sameSession && !sameStart) continue;
      end = now;
      activeMatched = true;
    } else {
      continue;
    }
    if (end <= start) continue;
    // 结束时间/当前时间可能早于开始时间（时钟回拨、旧快照的 now 滞后）：
    // 先夹到 now 再判有效，绝不能把负时长算进总时长。
    const capped = Math.min(end, now);
    if (capped <= start) continue;
    intervals.push([start, capped]);
  }

  if (running && status?.startedAt && !activeMatched) {
    const start = Date.parse(status.startedAt);
    if (Number.isFinite(start) && now > start) intervals.push([start, now]);
  }

  const todayStart = localDayStart(now);
  const firstDay = new Date(todayStart);
  firstDay.setDate(firstDay.getDate() - (dayCount - 1));
  const windowStart = localDayStart(firstDay.getTime());

  const bucketMs = new Array<number>(dayCount).fill(0);
  let totalMs = 0;

  const dayBounds: Array<[number, number]> = [];
  for (let i = 0; i < dayCount; i += 1) {
    const start = new Date(firstDay);
    start.setDate(start.getDate() + i);
    const next = new Date(start);
    next.setDate(next.getDate() + 1);
    dayBounds.push([start.getTime(), next.getTime()]);
  }

  for (const [start, end] of intervals) {
    totalMs += end - start;
    const from = Math.max(start, windowStart);
    const to = Math.min(end, now);
    if (to <= from) continue;
    for (let i = 0; i < dayCount; i += 1) {
      const [dayStart, dayEnd] = dayBounds[i];
      const overlap = Math.min(to, dayEnd) - Math.max(from, dayStart);
      if (overlap > 0) bucketMs[i] += overlap;
    }
  }

  const days: PlaytimeDay[] = bucketMs.map((ms, index) => {
    const day = new Date(dayBounds[index][0]);
    const pad = (n: number) => String(n).padStart(2, '0');
    const label = `${pad(day.getMonth() + 1)}-${pad(day.getDate())}`;
    return {
      key: dayKey(day),
      label,
      full: `${day.getFullYear()}-${label}`,
      minutes: Math.round(ms / 60000),
    };
  });

  return { totalMinutes: Math.floor(totalMs / 60000), days };
}