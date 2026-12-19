import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { logs as logsApi } from '../../api/client';
import type { InstanceSummary, LogSession, ProcessStatus } from '../../api/types';
import { copy as appCopy, f } from '../../copy';
import { libraryCopy } from '../../copy/library';
import { useNow } from '../../lib/clock';
import { formatDate } from '../../lib/format';
import { summarizePlaytime } from '../../lib/playtime';

function PlaytimePanel({
  open,
  item,
  status,
  running,
  revision,
}: {
  open: boolean;
  item: InstanceSummary;
  status: ProcessStatus | null | undefined;
  running: boolean;
  revision: string;
}) {
  const copy = libraryCopy.playtime;
  const [sessions, setSessions] = useState<LogSession[] | null>(null);
  const [failed, setFailed] = useState(false);
  // 折叠时连计时器都不订：隐藏的统计面板不该跟着 10 秒一跳重渲染。
  // 展开时必须持续拿到真实当前时间（不只在运行中）：否则启动前的会话会被旧
  // `now` 夹掉或算成负数。`open` 一变为 true 就先同步一次真实时间。
  const now = useNow(open);
  const loadSeq = useRef(0);

  const load = useCallback(async () => {
    const seq = ++loadSeq.current;
    setFailed(false);
    try {
      const list = await logsApi.sessions(item.id);
      if (seq !== loadSeq.current) return;
      setSessions(list);
      setFailed(false);
    } catch {
      if (seq === loadSeq.current) setFailed(true);
    }
  }, [item.id]);

  useEffect(() => {
    if (!open) return;
    const seq = ++loadSeq.current;
    void logsApi
      .sessions(item.id)
      .then((list) => {
        if (seq !== loadSeq.current) return;
        setSessions(list);
        setFailed(false);
      })
      .catch(() => {
        if (seq === loadSeq.current) setFailed(true);
      });
    return () => {
      // 展开状态/实例变化后，旧回包（包括重试发出的请求）都作废。
      loadSeq.current += 1;
    };
  }, [open, item.id, revision]);

  const summary = useMemo(
    () => summarizePlaytime(sessions ?? [], { running, status: status ?? null, now }),
    [sessions, running, status, now],
  );
  const hours = Math.floor(summary.totalMinutes / 60);
  const mins = summary.totalMinutes % 60;
  const max = Math.max(...summary.days.map((day) => day.minutes), 1);
  const ready = sessions !== null && !failed;
  const empty = ready && summary.totalMinutes === 0;

  return (
    <section className="lib-stats" aria-label={copy.title}>
      <div className="lib-stat-summary">
        <span className="lib-stat-label">{copy.total}</span>
        {sessions === null && !failed ? (
          <span className="lib-stat-loading">{copy.loading}</span>
        ) : failed ? (
          <div className="lib-inline-error" role="alert">
            <span>{copy.failed}</span>
            <button type="button" className="button tiny ghost" onClick={() => void load()}>
              {appCopy.actions.retry}
            </button>
          </div>
        ) : (
          <>
            <span className="lib-stat-number">
              {hours}
              <small>{copy.hours}</small>
              {mins}
              <small>{copy.minutes}</small>
            </span>
            <span className="lib-stat-meta">
              {item.launchCount > 0 && item.lastLaunchedAt
                ? f(copy.meta, {
                    count: item.launchCount,
                    time: formatDate(item.lastLaunchedAt),
                  })
                : copy.metaNoLaunch}
            </span>
          </>
        )}
      </div>
      <div className="lib-chart">
        <div className="lib-chart-head">
          <span>{copy.recent}</span>
          {!empty && summary.totalMinutes > 0 && (
            <span>{f(copy.peak, { minutes: max })}</span>
          )}
        </div>
        {!ready ? (
          <div className="lib-chart-empty">
            {failed ? copy.failed : copy.loading}
          </div>
        ) : empty ? (
          <div className="lib-chart-empty">{copy.empty}</div>
        ) : (
          <div
            className="lib-bars"
            role="img"
            aria-label={f(copy.chart, { hours, minutes: mins })}
          >
            {summary.days.map((day, index) => {
              const tip = f(copy.dayTip, { day: day.full, minutes: day.minutes });
              return (
                <div
                  className="lib-bar-col"
                  key={day.key}
                  tabIndex={0}
                  data-tip={tip}
                  aria-label={tip}
                >
                  <span
                    className="lib-bar"
                    data-zero={day.minutes === 0 ? 'true' : undefined}
                    style={{
                      height:
                        day.minutes === 0
                          ? undefined
                          : `${Math.max(8, Math.round((day.minutes / max) * 100))}%`,
                    }}
                  />
                  {(index % 3 === 0 || index === summary.days.length - 1) && (
                    <span className="lib-bar-label">{day.label}</span>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </section>
  );
}

export default memo(PlaytimePanel);