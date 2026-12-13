/**
 * 在线安装：**先给一张可挑选的清单，再开任务**。
 *
 * 之前点一下按钮就直接挑死一条 eraTW 条目、静默排队，界面上什么都不变——玩家看不见
 * 「在下载」，只能去任务页猜。这里的顺序反过来：
 *
 *   取清单 → 选游戏 → 选版本（同名的多条就是版本）→ 开始 → 就在这张纸上看着它下完。
 *
 * 关掉对话框不等于取消：任务照跑，「任务」图标上的红点会一直亮到它结束。
 */
import { useEffect, useMemo, useRef, useState } from 'react';

import { catalog, tasks as taskApi } from '../../api/client';
import type { CatalogEntry, CatalogPage, TaskDto } from '../../api/types';
import { copy, f, taskLine } from '../../copy';
import { useProgressChase } from '../../effects/chase';
import { eraDefinition, eraProfile, eraRequest, recommendedCandidate } from '../../lib/era';
import { formatBytes } from '../../lib/format';
import { refreshLibrary, refreshTasks, useTasks } from '../../store/launcher';

/** 一条游戏 = 一个名字；它名下每个条目是一个可选版本。 */
interface Group {
  name: string;
  entries: CatalogEntry[];
}

function group(entries: CatalogEntry[]): Group[] {
  const byName = new Map<string, CatalogEntry[]>();
  for (const entry of entries) {
    const list = byName.get(entry.name);
    if (list) list.push(entry);
    else byName.set(entry.name, [entry]);
  }
  return [...byName].map(([name, list]) => ({ name, entries: list }));
}

function Bar({ percent }: { percent: number | null }) {
  const ref = useProgressChase(percent);
  return (
    <span className="task-track wide" aria-hidden="true">
      <span className="task-bar" ref={ref} />
    </span>
  );
}

/** 一行的副标题：体积 / 更新日期，有哪样说哪样。版本不进这里，它是变体行的事。 */
function meta(entry: CatalogEntry): string {
  const day = entry.updatedAt?.slice(0, 10);
  return [entry.author, entry.size, day && f(copy.install.updated, { time: day })]
    .filter(Boolean)
    .join(' · ');
}

/** 变体的名字：有 version 用 version；没有就把文件名退化成去掉 .zip 的样子。
 *  玩家在「选哪个」这一刻看的是人话，不是仓库里的打包名。 */
function variantLabel(entry: CatalogEntry): string {
  if (entry.version) return entry.version;
  return (entry.fileName ?? entry.id).replace(/\.zip$/i, '');
}

export default function InstallDialog({ onClose }: { onClose: () => void }) {
  const [page, setPage] = useState<CatalogPage | null>(null);
  const [failed, setFailed] = useState(false);
  const [query, setQuery] = useState('');
  const [picked, setPicked] = useState<string | null>(null);
  const [openGroup, setOpenGroup] = useState<string | null>(null);
  const [taskId, setTaskId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const closed = useRef(false);

  const { all } = useTasks();
  const task = useMemo<TaskDto | null>(
    () => (taskId ? (all.find((item) => item.id === taskId) ?? null) : null),
    [all, taskId],
  );

  useEffect(() => {
    closed.current = false;
    catalog
      .touhou(false)
      .then((value) => {
        if (!closed.current) setPage(value);
      })
      .catch(() => {
        if (!closed.current) setFailed(true);
      });
    return () => {
      closed.current = true;
    };
  }, []);

  // 装成了就让库页对回来：对话框自己不给「启动」，那条路归实例卡。
  const settled = task?.state === 'succeeded';
  useEffect(() => {
    if (settled) void refreshLibrary();
  }, [settled]);

  const groups = useMemo(() => group(page?.entries ?? []), [page]);
  const shown = useMemo(() => {
    const key = query.trim().toLowerCase();
    return key ? groups.filter((item) => item.name.toLowerCase().includes(key)) : groups;
  }, [groups, query]);

  const entry = useMemo(() => {
    if (!picked) return null;
    for (const item of groups) {
      const hit = item.entries.find((candidate) => candidate.id === picked);
      if (hit) return hit;
    }
    return null;
  }, [groups, picked]);

  const choose = (item: Group) => {
    if (item.entries.length === 1) {
      setPicked(item.entries[0].id);
      setOpenGroup(null);
      return;
    }
    // 多版本只展开、不收起：收起会让刚挑好的那一行凭空消失，玩家会以为选丢了。
    setOpenGroup(item.name);
    if (!item.entries.some((candidate) => candidate.id === picked)) {
      setPicked(item.entries[0].id);
    }
  };

  const start = async () => {
    if (!entry) return;
    setBusy(true);
    try {
      const def = await eraDefinition();
      const candidate = recommendedCandidate(def);
      if (!candidate) {
        setFailed(true);
        return;
      }
      const task = await catalog.install(
        entry.id,
        eraRequest(entry.name, '', candidate.id, def.runtimeId),
        eraProfile(def, candidate.id, candidate.file),
      );
      setTaskId(task.id);
      await refreshTasks();
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };

  const cancelTask = async () => {
    if (!taskId) return;
    setBusy(true);
    try {
      await taskApi.cancel(taskId);
      await refreshTasks();
    } finally {
      setBusy(false);
    }
  };

  const active = task !== null && (task.state === 'queued' || task.state === 'running');
  const percent =
    task?.progress && task.progress.total > 0
      ? Math.min(100, Math.floor((task.progress.done / task.progress.total) * 100))
      : null;

  return (
    <div className="overlay" role="dialog" aria-modal="true" aria-label={copy.install.title}>
      <div className="dialog wide install-dialog">
        <div className="install-head">
          <h2>{copy.install.title}</h2>
          <button className="button ghost tiny" onClick={onClose}>
            {copy.actions.close}
          </button>
        </div>

        {taskId === null && (
          <>
            <input
              className="install-search"
              value={query}
              placeholder={copy.install.search}
              onChange={(event) => setQuery(event.target.value)}
            />

            {!page && !failed && <p className="install-note">{copy.install.loading}</p>}
            {failed && <p className="install-note">{copy.install.failed}</p>}
            {page && shown.length === 0 && <p className="install-note">{copy.install.empty}</p>}

            <ul className="install-list">
              {shown.map((item) => {
                const chosen = item.entries.some((candidate) => candidate.id === picked);
                const expanded = openGroup === item.name;
                return (
                  <li key={item.name}>
                    <button
                      className={[
                        'install-row',
                        // 单选组：这一行本身就是决定，涂黑。
                        // 多版组：涂黑留给真正被挑中的那一片，这行只染淡底。
                        chosen ? (item.entries.length === 1 ? 'is-chosen' : 'is-group') : '',
                      ]
                        .filter(Boolean)
                        .join(' ')}
                      onClick={() => choose(item)}
                    >
                      <span className="install-name">{item.name}</span>
                      {item.entries.length > 1 && (
                        <span className="install-badge">
                          {f(copy.install.variants, { count: item.entries.length })}
                        </span>
                      )}
                      <span className="install-meta">{meta(item.entries[0])}</span>
                    </button>
                    {expanded && (
                      <div className="install-variants">
                        {item.entries.map((candidate) => (
                          <button
                            key={candidate.id}
                            className={
                              candidate.id === picked
                                ? 'install-variant is-chosen'
                                : 'install-variant'
                            }
                            onClick={() => setPicked(candidate.id)}
                          >
                            <span>{variantLabel(candidate)}</span>
                            <span className="install-meta">{meta(candidate)}</span>
                          </button>
                        ))}
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>

            <div className="install-foot">
              <span className="install-note">{copy.install.otherVersions}</span>
              <div className="install-actions">
                <button className="button ghost" onClick={onClose}>
                  {copy.actions.cancel}
                </button>
                <button
                  className="button primary"
                  disabled={!entry || busy}
                  onClick={() => void start()}
                >
                  {copy.install.start}
                </button>
              </div>
            </div>
          </>
        )}

        {taskId !== null && (
          <div className="install-progress">
            <span className="install-name">
              {entry ? [entry.name, entry.version].filter(Boolean).join(' · ') : copy.install.title}
            </span>
            <span className="install-meta">
              {settled
                ? copy.install.done
                : task?.state === 'failed'
                  ? copy.install.doneFailed
                  : task?.state === 'cancelled'
                    ? copy.install.cancelled
                    : task
                      ? taskLine(task)
                      : copy.install.starting}
            </span>
            {active && <Bar percent={percent} />}
            <div className="install-readout">
              {/* 服务端不给 Content-Length 时（gitgud/CF 归档都是 chunked），total 是 0：
                  只报已下多少，别写成「12 MB / 0 B」。 */}
              <span className="mono">
                {task?.progress?.unit === 'bytes'
                  ? task.progress.total > 0
                    ? `${formatBytes(task.progress.done)} / ${formatBytes(task.progress.total)}`
                    : formatBytes(task.progress.done)
                  : ''}
              </span>
              {active && percent !== null && <span className="mono">{percent}%</span>}
            </div>
            <div className="install-actions">
              {active && task?.cancellable && (
                <button className="button ghost" disabled={busy} onClick={() => void cancelTask()}>
                  {copy.actions.cancel}
                </button>
              )}
              {active && (
                <button className="button ghost" onClick={onClose}>
                  {copy.install.background}
                </button>
              )}
              {!active && (
                <button className="button primary" onClick={onClose}>
                  {copy.actions.close}
                </button>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
