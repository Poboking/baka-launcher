/**
 * 日志：会话列表 + 尾部文本页。
 *
 * 宿主单源解码（实例声明 → 严格 UTF-8 → GB18030），这里只做行切分与展示。
 * 一页默认 64 KB/流，超出只显示最近一段（`truncated`），不做全量加载。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { logs as logApi } from '../../api/client';
import type { GameLog, LogPage, LogSession } from '../../api/types';
import { copy, f } from '../../copy';
import { formatBytes, formatDate } from '../../lib/format';
import { reportFrom } from '../../store/launcher';

/** 实时日志在内存里最多留这么多，再多就丢头部（快照还能重新读）。 */
const LIVE_MAX = 192 * 1024;

interface LogEvent {
  instanceId: string;
  sessionId: string;
  stream: string;
  text: string;
}

export default function LogsPanel({
  instanceId,
  revision,
}: {
  instanceId: string;
  revision: string;
}) {
  const [sessions, setSessions] = useState<LogSession[] | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [page, setPage] = useState<LogPage | null>(null);
  const [gameLog, setGameLog] = useState<GameLog | null>(null);
  const [stream, setStream] = useState<'stdout' | 'stderr'>('stdout');
  const bodyRef = useRef<HTMLPreElement | null>(null);
  const [live, setLive] = useState('');

  const loadSessions = useCallback(async () => {
    try {
      const list = await logApi.sessions(instanceId);
      setSessions(list);
      setSelected((current) => current ?? list[0]?.id ?? null);
    } catch (raw) {
      reportFrom(raw);
      setSessions([]);
    }
  }, [instanceId]);

  const loadGameLog = useCallback(async () => {
    try {
      setGameLog(await logApi.game(instanceId));
    } catch (raw) {
      reportFrom(raw);
      setGameLog(null);
    }
  }, [instanceId]);

  useEffect(() => {
    void loadSessions();
    void loadGameLog();
  }, [loadSessions, loadGameLog, revision]);

  useEffect(() => {
    if (!selected) {
      setPage(null);
      return;
    }
    let cancelled = false;
    void (async () => {
      try {
        const next = await logApi.read(selected);
        if (!cancelled) setPage(next);
      } catch (raw) {
        if (!cancelled) reportFrom(raw);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [selected, revision]);

  const exportLog = async () => {
    try {
      await logApi.export(instanceId, selected ?? undefined);
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const chunk = page?.chunks.find((item) => item.stream === stream) ?? null;
  const snapshot = chunk?.text ?? '';

  // 选中流的变化以快照为基线：先看历史，再往上叠实时块。
  useEffect(() => {
    setLive(snapshot);
  }, [snapshot]);

  // 实时日志：只认当前实例 / 当前会话 / 当前流，超出 192 KB 丢头部。
  useEffect(() => {
    let dropped = false;
    let unlisten: (() => void) | null = null;
    void (async () => {
      const { listen } = await import('@tauri-apps/api/event').catch(() => ({ listen: null }));
      if (!listen || dropped) return;
      const stop = await listen<LogEvent>('baka:launcher-log', (event) => {
        const payload = event.payload;
        if (!payload || payload.instanceId !== instanceId) return;
        if (payload.sessionId !== selected || payload.stream !== stream) return;
        setLive((prev) => {
          const next = prev + payload.text;
          return next.length > LIVE_MAX ? next.slice(next.length - LIVE_MAX) : next;
        });
      });
      if (dropped) stop();
      else unlisten = stop;
    })();
    return () => {
      dropped = true;
      unlisten?.();
    };
  }, [instanceId, selected, stream]);

  const text = live;
  const hasStream = (name: 'stdout' | 'stderr') =>
    (name === stream && live.length > 0) ||
    (page?.chunks.some((item) => item.stream === name) ?? false);

  // 跟着新内容走到底（快照换了、实时块到了都算）。
  useEffect(() => {
    const node = bodyRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [text, stream]);

  return (
    <div className="stack">
      <div className="row">
        <button className="button ghost" onClick={() => void exportLog()} disabled={!selected}>
          {copy.logs.export}
        </button>
        {page && (hasStream('stdout') || hasStream('stderr')) && (
          <div className="segmented" role="group">
            <button
              className={stream === 'stdout' ? 'seg is-active' : 'seg'}
              onClick={() => setStream('stdout')}
              disabled={!hasStream('stdout')}
            >
              {copy.logs.stdout}
            </button>
            <button
              className={stream === 'stderr' ? 'seg is-active' : 'seg'}
              onClick={() => setStream('stderr')}
              disabled={!hasStream('stderr')}
            >
              {copy.logs.stderr}
            </button>
          </div>
        )}
      </div>

      {sessions !== null && sessions.length === 0 && (
        <div className="empty-inline">{copy.logs.empty}</div>
      )}

      <div className="log-layout">
        {sessions !== null && sessions.length > 0 && (
          <ul className="log-sessions">
            {sessions.map((session) => (
              <li key={session.id}>
                <button
                  className={session.id === selected ? 'log-session is-active' : 'log-session'}
                  onClick={() => setSelected(session.id)}
                >
                  <span>{formatDate(session.startedAt)}</span>
                  <span className="muted mono">
                    {formatBytes(session.stdoutBytes + session.stderrBytes)}
                  </span>
                  {session.exitCode !== null && (
                    <span className="muted">
                      {f(copy.logs.exitCode, { code: session.exitCode })}
                    </span>
                  )}
                </button>
              </li>
            ))}
          </ul>
        )}

        <div className="log-body">
          {page?.truncated && <div className="log-hint">{copy.logs.truncated}</div>}
          {/* Emuera 这类 GUI 运行时 stdout 恒空：别摆一个空盒子，直接把游戏自己的日志铺在这里。 */}
          {!text && gameLog && (
            <>
              <div className="log-hint">
                {copy.logs.gameLog} · {gameLog.name} · {formatBytes(gameLog.bytes)}
              </div>
              <pre className="log-text" ref={bodyRef}>
                {gameLog.text}
              </pre>
            </>
          )}
          {!text && !gameLog && selected && (
            <div className="empty-inline">{copy.logs.sessionEmpty}</div>
          )}
          {text.length > 0 && (
            <pre className="log-text" ref={bodyRef}>
              {text}
            </pre>
          )}
          {page && (
            <div className="log-foot muted">
              {f(copy.logs.pages, { count: page.chunks.length })} ·{' '}
              {formatDate(page.session.startedAt)}
            </div>
          )}
        </div>
      </div>

      {gameLog && text.length > 0 && (
        <div className="stack">
          <h3 className="section-title">
            {copy.logs.gameLog}{' '}
            <span className="mono muted">
              {gameLog.name} · {formatBytes(gameLog.bytes)}
            </span>
          </h3>
          {gameLog.truncated && <div className="log-hint">{copy.logs.truncated}</div>}
          <pre className="log-text">{gameLog.text}</pre>
        </div>
      )}
    </div>
  );
}
