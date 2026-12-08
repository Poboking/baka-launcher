/**
 * 日志：会话列表 + 尾部文本页。
 *
 * 宿主送原始字节（base64），解码与行切分在这里做：UTF-8 严格失败退 GB18030。
 * 一页默认 256 KB，超出只显示最近一段（`truncated`），不做全量加载。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { logs as logApi } from '../../api/client';
import type { GameLog, LogPage, LogSession } from '../../api/types';
import { copy, f } from '../../copy';
import { decodeLogChunk, formatBytes, formatDate } from '../../lib/format';
import { reportFrom } from '../../store/launcher';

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

  useEffect(() => {
    const node = bodyRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [page, stream]);

  const exportLog = async () => {
    try {
      await logApi.export(instanceId, selected ?? undefined);
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const chunk = page?.chunks.find((item) => item.stream === stream) ?? null;
  const text = chunk ? decodeLogChunk(chunk.bytesBase64) : '';
  const hasStream = (name: string) => page?.chunks.some((item) => item.stream === name) ?? false;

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
                    <span className="muted mono">exit {session.exitCode}</span>
                  )}
                </button>
              </li>
            ))}
          </ul>
        )}

        <div className="log-body">
          {page?.truncated && <div className="log-hint">{copy.logs.truncated}</div>}
          {!chunk && selected && <div className="empty-inline">{copy.logs.sessionEmpty}</div>}
          {chunk && (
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

      {gameLog && (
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
