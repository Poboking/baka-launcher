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
import { useCallback, useEffect, useMemo, useState } from 'react';

import { catalog, tasks as taskApi } from '../../api/client';
import type { CatalogEntry, CatalogLang, CatalogPage, TaskDto } from '../../api/types';
import Modal from '../../components/Modal';
import { copy, errorDetail, errorHeadline, f, taskLine } from '../../copy';
import { useProgressChase } from '../../effects/chase';
import { eraDefinition, eraProfile, eraRequest, recommendedCandidate } from '../../lib/era';
import { formatBytes } from '../../lib/format';
import { refreshLibrary, refreshTasks, reportError, reportFrom, useTasks } from '../../store/launcher';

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

/** 语言：一个形状固定的胶囊，只有左边那颗点换色。文字在「已汉化」附近才有意义，
 *  所以不做成按钮、也不加图标 —— 它只是让人在长清单里一眼扫到「能不能直接玩」。 */
function LangPill({ lang }: { lang?: CatalogLang | null }) {
  if (!lang) return null;
  return (
    <span className={`lang-pill is-${lang}`}>
      <i aria-hidden="true" />
      {copy.lang[lang]}
    </span>
  );
}

/** 组头只在所有版本语言一致时表态；不一致就留空，别替玩家下结论。 */
function sharedLang(entries: { lang?: CatalogLang | null }[]): CatalogLang | null {
  const first = entries[0]?.lang ?? null;
  return entries.every((entry) => (entry.lang ?? null) === first) ? first : null;
}

function Bar({ percent }: { percent: number | null }) {
  const ref = useProgressChase(percent);
  return (
    <span className="task-track wide" aria-hidden="true">
      <span className="task-bar" ref={ref} />
    </span>
  );
}

/** 一行的副标题：作者 / 体积 / 更新日期，有哪样说哪样。 */
function meta(entry: CatalogEntry, withSize: boolean): string {
  const day = entry.updatedAt?.slice(0, 10);
  return [
    entry.author,
    withSize ? entry.size : null,
    day && f(copy.install.updated, { time: day }),
  ]
    .filter(Boolean)
    .join(' · ');
}

/** 变体行只比差异：作者与日期组行已经说过一遍，这里再说就是两行一样的字。
 *  「代码 + 全量素材」是玩家真正要做的决定 —— 两个包都要下，缺一个都开不了。 */
function variantMeta(entry: CatalogEntry): string {
  const packs = (entry.parts ?? []).map((part) => part.label).filter(Boolean).join(' + ');
  return [packs, entry.size].filter(Boolean).join(' · ');
}

/** 超过这个长度才收起：三十来个字的简介两行放得下，加个「展开」纯属噪声。 */
const BRIEF_CLAMP = 56;

/** 变体的名字：有 version 用 version；没有就把文件名退化成去掉 .zip 的样子。
 *  玩家在「选哪个」这一刻看的是人话，不是仓库里的打包名。 */
function variantLabel(entry: CatalogEntry): string {
  if (entry.version) return entry.version;
  return (entry.fileName ?? entry.id).replace(/\.zip$/i, '');
}

export default function InstallDialog({ onClose }: { onClose: () => void }) {
  const [page, setPage] = useState<CatalogPage | null>(null);
  /** 只表示「清单没取到」。以前装包失败也往这里塞，于是界面会说「清单取不到，检查网络」——
   *  一次失败的下载被解释成了网络问题，玩家照着这句话去修网络，永远修不好。 */
  const [catalogFailed, setCatalogFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  const [query, setQuery] = useState('');
  const [picked, setPicked] = useState<string | null>(null);
  const [openGroup, setOpenGroup] = useState<string | null>(null);
  const [taskId, setTaskId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** 简介展开到哪个条目。跟着选中走：换一条就该重新收起。 */
  const [brief, setBrief] = useState<string | null>(null);

  const { all } = useTasks();
  const task = useMemo<TaskDto | null>(
    () => (taskId ? (all.find((item) => item.id === taskId) ?? null) : null),
    [all, taskId],
  );

  /** 清单可重取：一次 DNS 抖动不该让玩家重开整个对话框。 */
  const load = useCallback(async () => {
    setLoading(true);
    setCatalogFailed(false);
    try {
      setPage(await catalog.touhou(false));
    } catch {
      setCatalogFailed(true);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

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
        reportError({ message: copy.install.noRuntime });
        return;
      }
      const task = await catalog.install(
        entry.id,
        eraRequest(entry.name, '', candidate.id, def.runtimeId),
        eraProfile(def, candidate.id, candidate.file),
      );
      setTaskId(task.id);
      await refreshTasks();
    } catch (raw) {
      // 清单还在，留在这一页：换个条目/重试比把玩家踢回一张空白清单更有用。
      reportFrom(raw);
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
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  /**
   * 失败原地重来：宿主按当时存下的意图重新排一条，不用玩家回去重挑一遍条目。
   *
   * 只有意图不在了（上一版留下的账、或清单里这条真没了）才退回清单 —— 那时候
   * 直接失败也没意义，重挑一个版本往往就过了。
   */
  const retryTask = async () => {
    if (!taskId) return;
    setBusy(true);
    try {
      const next = await taskApi.retry(taskId);
      setTaskId(next.id);
      await refreshTasks();
    } catch (raw) {
      setTaskId(null);
      void load();
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const active = task !== null && (task.state === 'queued' || task.state === 'running');
  const failed = task?.state === 'failed' || task?.state === 'cancelled';
  const percent =
    task?.progress && task.progress.total > 0
      ? Math.min(100, Math.floor((task.progress.done / task.progress.total) * 100))
      : null;

  return (
    <Modal wide label={copy.install.title} onClose={onClose} className="install-dialog">
      <div className="install-head">
        <h2>{copy.install.title}</h2>
        <button className="button ghost tiny" onClick={onClose}>
          {copy.actions.close}
        </button>
      </div>

      {taskId === null && (
        <>
          <div className="search-wrap">
            <input
              className="install-search"
              value={query}
              placeholder={copy.install.search}
              aria-label={copy.install.search}
              autoFocus
              onChange={(event) => {
                setQuery(event.target.value);
                // 换了搜索词，之前那一条可能已经不在列表里了；不清掉就会"看着 B、装着 A"。
                setPicked(null);
                setOpenGroup(null);
              }}
              onKeyDown={(event) => {
                if (event.key === 'Escape' && query) {
                  event.preventDefault();
                  event.stopPropagation();
                  setQuery('');
                }
              }}
            />
            {query && (
              <button
                type="button"
                className="search-clear"
                aria-label={copy.library.searchClear}
                onClick={() => setQuery('')}
              >
                ×
              </button>
            )}
          </div>

          {loading && <p className="install-note">{copy.install.loading}</p>}
          {catalogFailed && (
            <div className="warn-line">
              <span>{copy.install.failed}</span>
              <button className="button tiny ghost" onClick={() => void load()}>
                {copy.actions.retry}
              </button>
            </div>
          )}
          {page && shown.length === 0 && <p className="install-note">{copy.install.empty}</p>}
          {/* 一行名字长得像标题，不像选项：先说一句"选一个"，否则玩家只会盯着灰掉的开始键。 */}
          {page && shown.length > 0 && !entry && (
            <p className="install-note">{copy.install.pickHint}</p>
          )}

          <ul className="install-list">
            {shown.map((item) => {
              const chosen = item.entries.some((candidate) => candidate.id === picked);
              const expanded = openGroup === item.name;
              // 组行的简介跟着所选变体说话：没挑就是这个组里的第一个版本。
              const lead =
                item.entries.find((candidate) => candidate.id === picked) ?? item.entries[0];
              const text = lead.description?.trim() ?? '';
              const open = brief === lead.id;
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
                    <span className="install-title">
                      <span className="install-name">{item.name}</span>
                      {/* 多版之间语言可能不同（蛇版只代码、别的仓带立绘），这时
                          组头不表态 —— 标签的意义是「这行能不能直接玩」，说错更坏。 */}
                      <LangPill lang={sharedLang(item.entries)} />
                    </span>
                    {item.entries.length > 1 && (
                      <span className="install-badge">
                        {f(copy.install.variants, { count: item.entries.length })}
                      </span>
                    )}
                    <span className="install-meta">
                      {meta(lead, item.entries.length === 1)}
                    </span>
                    {text && (
                      <span className={open ? 'install-desc is-open' : 'install-desc'}>{text}</span>
                    )}
                    {text.length > BRIEF_CLAMP && (
                      <span
                        className="install-more"
                        role="button"
                        tabIndex={0}
                        onClick={(event) => {
                          // 行本身是选择器：展开简介不该顺手改选中项。
                          event.stopPropagation();
                          setBrief(open ? null : lead.id);
                        }}
                        onKeyDown={(event) => {
                          if (event.key !== 'Enter' && event.key !== ' ') return;
                          event.preventDefault();
                          event.stopPropagation();
                          setBrief(open ? null : lead.id);
                        }}
                      >
                        {open ? copy.install.less : copy.install.more}
                      </span>
                    )}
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
                          <span className="install-title">
                            {variantLabel(candidate)}
                            <LangPill lang={candidate.lang} />
                          </span>
                          <span className="install-meta">{variantMeta(candidate)}</span>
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
          {/* 失败原因必须落在这张纸上：让玩家为了看一句 reason 再去任务页翻，是白跑一趟。 */}
          {task?.state === 'failed' && task.error && (
            <>
              <p className="row-error">{errorHeadline(task.error)}</p>
              <details className="detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(task.error)}</pre>
              </details>
            </>
          )}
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
            {failed && (
              <button
                className="button ghost"
                disabled={busy}
                onClick={() => {
                  if (task?.intent) void retryTask();
                  else {
                    // 没有意图可重放（上一版留下的账）：回到清单重挑，
                    // 同一个条目的临时故障，重试一次往往就过了。
                    setTaskId(null);
                    void load();
                  }
                }}
              >
                {copy.actions.retry}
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
    </Modal>
  );
}
