/**
 * 日志：会话列表 + 尾部文本页。
 *
 * 宿主单源解码（实例声明 → 严格 UTF-8 → GB18030），这里只做行切分与展示。
 * 一页默认 64 KB/流，超出只显示最近一段（`truncated`），不做全量加载。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { logs as logApi } from '../../api/client';
import type { GameLog, LogPage, LogSession } from '../../api/types';
import Loading from '../../components/Loading';
import { copy, errorDetail, errorHeadline, f } from '../../copy';
import { formatBytes, formatDate, formatExitCode } from '../../lib/format';
import { notify, reportFrom } from '../../store/launcher';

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
  const [sessionsFailed, setSessionsFailed] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [page, setPage] = useState<LogPage | null>(null);
  /** 会话正文读取失败（文件被独占、日志目录异常）：原地错误卡，不卡在无限 Loading。 */
  const [pageError, setPageError] = useState<{
    code?: string;
    message?: string;
    detail?: string | null;
  } | null>(null);
  const [pageRetry, setPageRetry] = useState(0);
  const [gameLog, setGameLog] = useState<GameLog | null>(null);
  const [stream, setStream] = useState<'stdout' | 'stderr'>('stdout');
  const bodyRef = useRef<HTMLPreElement | null>(null);
  const [live, setLive] = useState('');
  /**
   * 是否跟着尾部走。玩家往上翻着读旧行时，新日志照样追加，但**不许**把他拽回底部——
   * 以前的实现无条件 `scrollTop = scrollHeight`，等于每来一行就把人的阅读位置抢走一次。
   * 滚动条拖回底部（或按「回到最新」）才重新粘住。
   */
  const [stick, setStick] = useState(true);
  const sessionsSeq = useRef(0);
  const gameLogSeq = useRef(0);
  const activePage = page && page.session.id === selected ? page : null;

  const loadSessions = useCallback(async () => {
    const seq = ++sessionsSeq.current;
    try {
      const list = await logApi.sessions(instanceId);
      if (seq !== sessionsSeq.current) return;
      setSessions(list);
      setSessionsFailed(false);
      // 选中的那次被清理了就换最近一次；选中的还在就别动——玩家可能正读到一半。
      setSelected((current) =>
        current && list.some((session) => session.id === current) ? current : (list[0]?.id ?? null),
      );
    } catch {
      if (seq !== sessionsSeq.current) return;
      // 读失败保持 null（显示重试），不要伪装成「没有日志」。
      // 也不再弹失败卡：重试就在原处，同一件事报两遍只是噪声。
      setSessions(null);
      setSessionsFailed(true);
    }
  }, [instanceId]);

  const loadGameLog = useCallback(async () => {
    const seq = ++gameLogSeq.current;
    try {
      const next = await logApi.game(instanceId);
      if (seq === gameLogSeq.current) setGameLog(next);
    } catch (raw) {
      if (seq !== gameLogSeq.current) return;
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
      setPageError(null);
      return;
    }
    // 换了会话先把上一份文本放下：不然新会话选中后到新页回来之前，屏幕上还是
    // 上一次的正文（标题写着 B、内容是 A），实时块也会继续往那份旧文本上叠。
    setPage((current) => (current && current.session.id === selected ? current : null));
    setPageError(null);
    let cancelled = false;
    void (async () => {
      try {
        const next = await logApi.read(selected);
        if (!cancelled) setPage(next);
      } catch (raw) {
        if (!cancelled) {
          // 原处错误卡 + 折叠技术详情；不再弹全局通知，避免同一件事报两遍。
          setPageError(raw as { code?: string; message?: string; detail?: string | null });
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [selected, revision, pageRetry]);

  const exportLog = async () => {
    try {
      // 导出会静默写一个文件：路径说出来，玩家才知道去哪儿找。
      const path = await logApi.export(instanceId, selected ?? undefined);
      if (path) notify('ok', f(copy.logs.exported, { path }));
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const jumpToLatest = () => {
    const node = bodyRef.current;
    setStick(true);
    if (node) node.scrollTop = node.scrollHeight;
  };

  const retryPage = () => setPageRetry((n) => n + 1);

  const chunk = activePage?.chunks.find((item) => item.stream === stream) ?? null;
  const snapshot = chunk?.text ?? '';
  // 零会话且没有游戏日志时不渲染空的两栏盒子：空态由上方「还没有运行记录」承担。
  const showLayout = (sessions?.length ?? 0) > 0 || gameLog !== null;

  // 选中会话 / 流的变化以快照为基线：先看历史，再往上叠实时块。
  // 必须把 selected/stream 也作为依赖：两份快照内容可能恰好相同，只比 snapshot 会残留上一条流的实时尾巴。
  useEffect(() => {
    setLive(snapshot);
  }, [snapshot, selected, stream]);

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
  // 一条流只有真的有内容才算可用：空 chunk 也算存在的话，按钮亮着却点不过去
  // （自动切换又会立刻把人弹回另一条流）。
  const hasStream = (name: 'stdout' | 'stderr') =>
    name === stream
      ? live.length > 0
      : (activePage?.chunks.find((item) => item.stream === name)?.text.length ?? 0) > 0;

  // 当前流是空的、另一条有内容（Emuera 的 GUI 运行时几乎只写 stderr 或只写战报文件）：
  // 自动切到有字的那条，别让玩家先看一屏「这次运行没有输出」再自己去点。
  useEffect(() => {
    if (!activePage) return;
    if (live.length > 0) return;
    if (activePage.chunks.some((item) => item.stream === stream && item.text.length > 0)) return;
    const other = activePage.chunks.find((item) => item.text.length > 0);
    if (other && other.stream !== stream) {
      setStream(other.stream === 'stderr' ? 'stderr' : 'stdout');
    }
  }, [activePage, stream, live.length]);

  // 跟着新内容走到底——只在玩家本来就在底部时。
  useEffect(() => {
    const node = bodyRef.current;
    if (node && stick) node.scrollTop = node.scrollHeight;
  }, [text, stream, stick]);

  return (
    <div className="stack">
      <div className="row">
        <button className="button ghost" onClick={() => void exportLog()} disabled={!selected}>
          {copy.logs.export}
        </button>
        {activePage && (hasStream('stdout') || hasStream('stderr')) && (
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

      {sessions === null &&
        (sessionsFailed ? (
          <div className="empty-inline">
            <div>{copy.logs.readFailed}</div>
            <button className="button ghost tiny" onClick={() => void loadSessions()}>
              {copy.actions.retry}
            </button>
          </div>
        ) : (
          <Loading />
        ))}

      {sessions !== null && sessions.length === 0 && gameLog === null && (
        <div className="empty-inline">{copy.logs.empty}</div>
      )}

      {showLayout && (
      <div className="log-layout">
        {sessions !== null && sessions.length > 0 && (
          <ul className="log-sessions">
            {sessions.map((session) => (
              <li key={session.id}>
                <button
                  className={session.id === selected ? 'log-session is-active' : 'log-session'}
                  aria-pressed={session.id === selected}
                  onClick={() => {
                    setSelected(session.id);
                    // 换会话 = 换一份文本，回到尾部重新跟。
                    setStick(true);
                  }}
                >
                  <span>{formatDate(session.startedAt)}</span>
                  {session.endedAt === null && <span className="pill state-running">{copy.logs.live}</span>}
                  {session.endedAt !== null && session.exitCode === null && (
                    <span className="pill state-incomplete">{copy.logs.interrupted}</span>
                  )}
                  <span className="muted mono">
                    {formatBytes(session.stdoutBytes + session.stderrBytes)}
                  </span>
                  {session.exitCode !== null && (
                    <span className="muted">
                      {f(copy.logs.exitCode, { code: formatExitCode(session.exitCode) })}
                    </span>
                  )}
                </button>
              </li>
            ))}
          </ul>
        )}

        <div className="log-body">
          {pageError && (
            <div className="empty-inline log-error" role="alert">
              <div>{errorHeadline(pageError)}</div>
              <details className="detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(pageError)}</pre>
              </details>
              <button type="button" className="button ghost tiny" onClick={retryPage}>
                {copy.actions.retry}
              </button>
            </div>
          )}
          {!pageError && activePage?.truncated && <div className="log-hint">{copy.logs.truncated}</div>}
          {/* Emuera 这类 GUI 运行时 stdout 恒空：别摆一个空盒子，直接把游戏自己的日志铺在这里。 */}
          {!pageError && !text && gameLog && (
            <>
              <div className="log-hint">
                {copy.logs.gameLog} · {gameLog.name} · {formatBytes(gameLog.bytes)}
              </div>
              <pre className="log-text" ref={bodyRef}>
                {gameLog.text}
              </pre>
            </>
          )}
          {!pageError && !text && !gameLog && selected && (
            activePage ? (
              <div className="empty-inline">{copy.logs.sessionEmpty}</div>
            ) : (
              // 还没读到这一份：别先宣布「这次运行没有输出」，那是在猜。
              <Loading />
            )
          )}
          {text.length > 0 && !pageError && (
            <pre
              className="log-text"
              ref={bodyRef}
              onScroll={(event) => {
                const node = event.currentTarget;
                const atBottom =
                  node.scrollHeight - node.scrollTop - node.clientHeight < 24;
                setStick(atBottom);
              }}
            >
              {text}
            </pre>
          )}
          {text.length > 0 && !pageError && !stick && (
            <button type="button" className="log-jump" onClick={jumpToLatest}>
              {copy.logs.jumpLatest}
            </button>
          )}
          {!pageError && activePage && (
            <div className="log-foot muted">
              {f(copy.logs.pages, { count: activePage.chunks.length })} ·{' '}
              {formatDate(activePage.session.startedAt)}
            </div>
          )}
        </div>
      </div>
      )}

      {gameLog && text.length > 0 && !pageError && (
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
