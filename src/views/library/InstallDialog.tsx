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
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';

import { catalog, changelog as changelogApi, sources, tasks as taskApi } from '../../api/client';
import type { CatalogEntry, CatalogLang, CatalogRecommendation, CatalogSource, TaskDto } from '../../api/types';
import Modal from '../../components/Modal';
import { copy, errorDetail, errorHeadline, f, taskLine } from '../../copy';
import { useProgressChase } from '../../effects/chase';
import { ERA_GAME_ID, eraDefinition, eraProfile, eraRequest } from '../../lib/era';
import { formatBytes } from '../../lib/format';
import { HELPER_ERROR_CODES, openHelperGate } from '../../lib/helperGate';
import {
  refreshCatalog,
  refreshLibrary,
  refreshTasks,
  reportFrom,
  useCatalog,
  useLibrary,
  useTasks,
} from '../../store/launcher';
import ChangelogDialog from './ChangelogDialog';

/** 安装渠道：发布树，或跟着开发分支。 */
type Channel = 'stable' | 'dev';

/** 更新日期筛选：全部 / 近一年 / 近三个月（按今天倒推）。 */
type DateRange = 'all' | 'year' | 'quarter';
/** 排序：最近更新优先（缺日期的排最后）或按名称。 */
type SortKey = 'updated' | 'name';

const DATE_RANGES: readonly DateRange[] = ['all', 'year', 'quarter'];
const SORT_KEYS: readonly SortKey[] = ['updated', 'name'];
const RANGE_DAYS: Record<Exclude<DateRange, 'all'>, number> = {
  year: 365,
  quarter: 90,
};
const DAY_MS = 24 * 60 * 60 * 1000;


/** 把清单里的各种日期写法（`YYYY-MM-DD`、带时间的 ISO、`YYYY-MM-DD HH:MM:SS`）归一到 UTC 日界。
 *  认不出来就是 null：缺日期不能当「很新」，也不能当「很旧」。 */
function dayValue(date?: string | null): number | null {
  if (!date) return null;
  const match = /^(\d{4})-(\d{2})-(\d{2})/.exec(date);
  if (!match) return null;
  const value = Date.UTC(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  return Number.isFinite(value) ? value : null;
}

/** 一组（同名多条版本）的更新日期取最新那条：只要还有一个版本在维护，这个游戏就不算老。 */
function latestDay(entries: CatalogEntry[]): number | null {
  let best: number | null = null;
  for (const item of entries) {
    const value = dayValue(item.updatedAt);
    if (value !== null && (best === null || value > best)) best = value;
  }
  return best;
}

/** 清单一次挂多少行。40 行 ≈ 一屏半，首帧开销与"一屏就该看到的东西"取平衡。 */
const INSTALL_STEP = 40;

/** 玩家叉掉过的特别推荐：本地记住，下一次打开不再出现。 */
const DISMISSED_RECOMMENDATIONS_KEY = 'baka.install.dismissedRecommendations';

function readDismissedRecommendations(): Set<string> {
  try {
    const raw = window.localStorage.getItem(DISMISSED_RECOMMENDATIONS_KEY);
    if (!raw) return new Set();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(parsed.filter((value): value is string => typeof value === 'string'));
  } catch {
    return new Set();
  }
}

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
  // 组内最新的变体排第一：行上显示的作者/日期/体积取自首条，玩家看到的就是最新的那一档。
  for (const list of byName.values()) {
    list.sort((left, right) => {
      const a = dayValue(left.updatedAt);
      const b = dayValue(right.updatedAt);
      if (a === null && b === null) return 0;
      if (a === null) return 1;
      if (b === null) return -1;
      return b - a;
    });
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

/** 已安装：仅表示库里已有同一条目来源的实例，不阻止再次安装。 */
function InstalledPill() {
  return <span className="installed-pill">{copy.install.installedPill}</span>;
}

/** 组头只在所有版本语言一致时表态；不一致就留空，别替玩家下结论。 */
function sharedLang(entries: { lang?: CatalogLang | null }[]): CatalogLang | null {
  const first = entries[0]?.lang ?? null;
  return entries.every((entry) => (entry.lang ?? null) === first) ? first : null;
}

/**
 * 已失效：上游把下载地址删了（404 / 410）。
 *
 * 这是清单里唯一一个「点了也没用」的标签，所以用危险色、并且只在这一行挂提示：
 * 提示里写清是哪一次请求死掉的，玩家才信这不是启动器自己的锅。
 */
function DeadPill({ reason }: { reason?: string | null }) {
  return (
    <span className="dead-pill" data-tip={reason || copy.install.dead.hint}>
      {copy.install.dead.label}
    </span>
  );
}

/** 一条来源的展示名：MEGA 直接写名字，登录型网盘查文案表。 */
function sourceProviderText(source: CatalogSource): string {
  if (source.kind === 'mega') return 'MEGA';
  const providers = copy.netdisk.providers as Record<string, string>;
  return providers[source.provider] ?? source.provider;
}

function sourceProviders(entry: CatalogEntry): string[] {
  const seen = new Set<string>();
  for (const source of entry.sources ?? []) seen.add(sourceProviderText(source));
  return [...seen];
}

/** 网盘来源：只有真正走网盘的条目才挂，纯直链条目不挂。 */
function NetdiskPill({ entry }: { entry: CatalogEntry }) {
  if (!(entry.sources ?? []).some((source) => source.kind !== 'http')) return null;
  const providers = sourceProviders(entry);
  if (providers.length === 0) return null;
  return (
    <span
      className="netdisk-pill"
      data-tip={f(copy.install.netdiskTip, { providers: providers.join(' / ') })}
    >
      {copy.install.netdiskPill}
    </span>
  );
}

function Bar({ percent }: { percent: number | null }) {
  const ref = useProgressChase(percent);
  return (
    <span className="task-track wide" aria-hidden="true">
      <span className="task-bar" ref={ref} />
    </span>
  );
}

/** 一行的副标题：作者 / 体积 / 更新日期，有哪样说哪样。
 *  多版本时体积是各档并列（`938 MB / 319 MB`）：玩家先要知道自己要点下多大的东西。 */
function meta(entry: CatalogEntry, size: string): string {
  const day = entry.updatedAt?.slice(0, 10);
  return [entry.author, size, day && f(copy.install.updated, { time: day })]
    .filter(Boolean)
    .join(' · ');
}

/** 变体行只比差异：作者与日期组行已经说过一遍，这里再说就是两行一样的字。
 *  「代码 + 全量素材」是玩家真正要做的决定 —— 两个包都要下，缺一个都开不了。 */
function variantMeta(entry: CatalogEntry): string {
  const packs = (entry.parts?.length
    ? entry.parts.map((part) => part.label)
    : (entry.sources ?? []).map((source) => source.label)
  )
    .filter(Boolean)
    .join(' + ');
  return [packs, entry.size].filter(Boolean).join(' · ');
}

/** 简介两行封顶；是否被裁掉按布局实测，不按字符数猜（中英文宽度不同，宽度一变字符阈值就错）。 */
function useClampedOverflow(text: string) {
  const ref = useRef<HTMLSpanElement | null>(null);
  const [clipped, setClipped] = useState(false);

  useLayoutEffect(() => {
    const node = ref.current;
    if (!node || !text) {
      setClipped(false);
      return;
    }
    const measure = () => {
      // 展开态没有 clamp，量不出「收起来会不会被裁」：临时按两行恢复再量，读完立刻撤掉。
      node.classList.add('is-probing');
      const overflow = node.scrollHeight > node.clientHeight + 1;
      node.classList.remove('is-probing');
      setClipped(overflow);
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [text]);

  return { ref, clipped };
}

/** 变体的名字：有 version 用 version；没有就把文件名退化成去掉 .zip 的样子。
 *  玩家在「选哪个」这一刻看的是人话，不是仓库里的打包名。 */
function variantLabel(entry: CatalogEntry): string {
  if (entry.version) return entry.version;
  return (entry.fileName ?? entry.id).replace(/\.zip$/i, '');
}

/** 一张条目卡：选择按钮与展开按钮是卡片内并列的两个原生按钮，不嵌套也不出框。 */
function InstallItem({
  item,
  picked,
  expanded,
  briefOpen,
  recommended,
  installedIds,
  onChoose,
  onToggleBrief,
  onPick,
  onDismissRecommendation,
}: {
  item: Group;
  picked: string | null;
  expanded: boolean;
  briefOpen: boolean;
  recommended?: CatalogRecommendation | null;
  installedIds: ReadonlySet<string>;
  onChoose: (item: Group) => void;
  onToggleBrief: (id: string | null) => void;
  onPick: (id: string) => void;
  onDismissRecommendation?: (entryId: string) => void;
}) {
  const descId = useId();
  const chosen = item.entries.some((candidate) => candidate.id === picked);
  const installed = item.entries.some((candidate) => installedIds.has(candidate.id));
  // 组行的简介跟着所选变体说话：没挑就是这个组里的第一个版本。
  const lead = item.entries.find((candidate) => candidate.id === picked) ?? item.entries[0];
  const text = lead.description?.trim() ?? '';
  const { ref: descRef, clipped } = useClampedOverflow(text);

  return (
    <li>
      <div
        className={[
          'install-card',
          // 单选组：整张卡就是决定，涂黑。
          // 多版组：涂黑留给真正被挑中的那一片，这张卡只染淡底。
          chosen ? (item.entries.length === 1 ? 'is-chosen' : 'is-group') : '',
          recommended ? 'is-recommended' : '',
        ]
          .filter(Boolean)
          .join(' ')}
      >
        <button type="button" className="install-pick" onClick={() => onChoose(item)}>
          <span className="install-title">
            <span className="install-name">{item.name}</span>
            {installed && <InstalledPill />}
            {recommended && (
              <span className="rec-pill">
                <i aria-hidden="true">★</i>
                {copy.install.recommendPill}
              </span>
            )}
            {/* 多版之间语言可能不同（蛇版只代码、别的仓带立绘），这时
                组头不表态 —— 标签的意义是「这行能不能直接玩」，说错更坏。 */}
            <LangPill lang={sharedLang(item.entries)} />
            {item.entries.length === 1 && <NetdiskPill entry={lead} />}
            {/* 组里每一档都失效了才在组头标一次；部分失效留给变体行说，
                免得整组看起来像死了却还有一个能装。 */}
            {item.entries.every((candidate) => candidate.flags?.includes('dead')) && (
              <DeadPill reason={lead.deadReason} />
            )}
          </span>
          {item.entries.length > 1 && (
            <span className="install-badge">
              {f(copy.install.variants, { count: item.entries.length })}
            </span>
          )}
          <span className="install-meta">
            {meta(
              lead,
              item.entries
                .map((candidate) => candidate.size)
                .filter(Boolean)
                .join(' / '),
            )}
          </span>
          {recommended && <span className="install-rec-note">{recommended.note}</span>}
          {text && (
            <span
              id={descId}
              ref={descRef}
              className={briefOpen ? 'install-desc is-open' : 'install-desc'}
            >
              {text}
            </span>
          )}
        </button>
        {recommended && (
          <button
            type="button"
            className="install-rec-dismiss"
            aria-label={copy.install.recommendDismiss}
            data-tip={copy.install.recommendDismiss}
            onClick={() => onDismissRecommendation?.(recommended.entryId)}
          >
            ×
          </button>
        )}
        {clipped && (
          <button
            type="button"
            className="install-more"
            aria-expanded={briefOpen}
            aria-controls={descId}
            onClick={() => onToggleBrief(briefOpen ? null : lead.id)}
          >
            {briefOpen ? copy.install.less : copy.install.more}
          </button>
        )}
        {expanded && (
          <div className="install-variants">
            {item.entries.map((candidate) => (
              <button
                key={candidate.id}
                type="button"
                className={candidate.id === picked ? 'install-variant is-chosen' : 'install-variant'}
                onClick={() => onPick(candidate.id)}
              >
                <span className="install-title">
                  {variantLabel(candidate)}
                  {installedIds.has(candidate.id) && <InstalledPill />}
                  <LangPill lang={candidate.lang} />
                  <NetdiskPill entry={candidate} />
                  {candidate.flags?.includes('dead') && (
                    <DeadPill reason={candidate.deadReason} />
                  )}
                </span>
                <span className="install-meta">{variantMeta(candidate)}</span>
              </button>
            ))}
          </div>
        )}
      </div>
    </li>
  );
}

export default function InstallDialog({ onClose }: { onClose: () => void }) {
  const {
    page,
    loading,
    refreshing,
    error: catalogFailed,
    refreshFailed,
  } = useCatalog();
  /** 请求超过几秒还没回：补一句说明，别让骨架屏看起来像卡死。 */
  const [slow, setSlow] = useState(false);
  const [query, setQuery] = useState('');
  const [range, setRange] = useState<DateRange>('all');
  const [sort, setSort] = useState<SortKey>('updated');
  const [picked, setPicked] = useState<string | null>(null);
  const [openGroup, setOpenGroup] = useState<string | null>(null);
  const [dismissedRecs, setDismissedRecs] = useState<Set<string>>(readDismissedRecommendations);
  const [taskId, setTaskId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /** 已自动弹过助手门控的失败任务，避免事件重放重复弹窗。 */
  const gatedTaskRef = useRef<Set<string>>(new Set());
  /** 简介展开到哪个条目。跟着选中走：换一条就该重新收起。 */
  const [brief, setBrief] = useState<string | null>(null);
  /** 渠道：只对带 `dev` 的条目有效；换条目会跟着回落到稳定版（见下）。 */
  const [channel, setChannel] = useState<Channel>('stable');
  /** 更新汇报面板：只在有登记来源的条目上出现。 */
  const [reportOpen, setReportOpen] = useState(false);
  const [reportSources, setReportSources] = useState<string[]>([]);

  // 选中换了 = 简介的立场换了。不收起的话，展开着的那段会留在上一行（或同组的旧变体）上，
  // 玩家看到的是"我选了 B，展开的却是 A 的介绍"。
  useEffect(() => {
    setBrief(null);
  }, [picked]);

  const { all } = useTasks();
  const task = useMemo<TaskDto | null>(
    () => (taskId ? (all.find((item) => item.id === taskId) ?? null) : null),
    [all, taskId],
  );

  const { items: instances } = useLibrary();
  const installedEntryIds = useMemo(
    () =>
      new Set(
        instances
          .map((item) => item.catalogEntryId)
          .filter((id): id is string => typeof id === 'string' && id.length > 0),
      ),
    [instances],
  );

  // 打开对话框就读一次共享 store：宿主侧有内置种子/缓存会立即返回，Stale/Seed 由宿主自动排后台刷新。
  // 实例摘要一并刷新，保证「已安装」标签按当前库状态显示。
  useEffect(() => {
    void refreshCatalog(false);
    void refreshLibrary();
  }, []);

  useEffect(() => {
    if (loading && !page) setSlow(false);
  }, [loading, page]);

  useEffect(() => {
    if (!(loading && !page)) {
      setSlow(false);
      return;
    }
    const timer = window.setTimeout(() => setSlow(true), 8000);
    return () => window.clearTimeout(timer);
  }, [loading, page]);

  // 有更新汇报的条目是静态事实：一次 IPC 拿全，失败就当没有（这是可选入口）。
  useEffect(() => {
    let alive = true;
    void changelogApi
      .sources()
      .then((ids) => {
        if (alive) setReportSources(ids);
      })
      .catch(() => {});
    return () => {
      alive = false;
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
    const cutoff = range === 'all' ? null : Date.now() - RANGE_DAYS[range] * DAY_MS;
    const list = groups.filter((item) => {
      if (key && !item.name.toLowerCase().includes(key)) return false;
      if (cutoff !== null) {
        const day = latestDay(item.entries);
        // 缺日期的不算「近一年」：筛选是在做承诺，没把握就不放进来。
        if (day === null || day < cutoff) return false;
      }
      return true;
    });
    const byName = (left: Group, right: Group) =>
      left.name.localeCompare(right.name, 'zh-Hans');
    if (sort === 'name') {
      list.sort(byName);
    } else {
      list.sort((left, right) => {
        const a = latestDay(left.entries);
        const b = latestDay(right.entries);
        // 没日期的沉底，而不是被当成 1970 排在最后却和真有日期的混在一起。
        if (a === null || b === null) {
          if (a === b) return byName(left, right);
          return a === null ? 1 : -1;
        }
        return b - a || byName(left, right);
      });
    }
    return list;
  }, [groups, query, range, sort]);

  /** 换日期档位只清掉已被筛掉的选中项；仍在列表里的选中保持不动（不清空玩家的选择）。 */
  const changeRange = (next: DateRange) => {
    if (next === range) return;
    setRange(next);
  };

  /** 筛选/搜索把当前选中项筛掉时才松手，避免「看着 B、装着 A」。 */
  useEffect(() => {
    if (!picked) return;
    const stillVisible = shown.some((item) =>
      item.entries.some((candidate) => candidate.id === picked),
    );
    if (!stillVisible) {
      setPicked(null);
      setOpenGroup(null);
    }
  }, [shown, picked]);
  useEffect(() => {
    if (openGroup && !shown.some((item) => item.name === openGroup)) setOpenGroup(null);
  }, [shown, openGroup]);

  /** 筛到空列表时的一键退路：回到完整清单，而不是逼玩家自己逐个拨回去。 */
  const clearFilters = () => {
    setQuery('');
    setRange('all');
    setPicked(null);
    setOpenGroup(null);
  };
  const narrowed = query.trim() !== '' || range !== 'all';

  /**
   * 特别推荐：按清单里的顺序置顶，不吃排序（仍跟着搜索/时间筛选走，筛掉了就不硬塞）。
   * 一条推荐指向某个条目 id，落在同名版本组上就是整张卡片；叉掉过的本机不再出现。
   */
  const recommended = useMemo(() => {
    const byEntry = new Map<string, Group>();
    for (const item of shown) {
      for (const candidate of item.entries) byEntry.set(candidate.id, item);
    }
    const seen = new Set<string>();
    const out: { item: Group; rec: CatalogRecommendation }[] = [];
    for (const rec of page?.recommendations ?? []) {
      if (dismissedRecs.has(rec.entryId)) continue;
      const item = byEntry.get(rec.entryId);
      if (!item || seen.has(item.name)) continue;
      seen.add(item.name);
      out.push({ item, rec });
    }
    return out;
  }, [shown, page, dismissedRecs]);
  const recommendedNames = useMemo(
    () => new Set(recommended.map(({ item }) => item.name)),
    [recommended],
  );
  const rest = useMemo(
    () => shown.filter((item) => !recommendedNames.has(item.name)),
    [shown, recommendedNames],
  );

  const dismissRecommendation = (entryId: string) => {
    setDismissedRecs((current) => {
      if (current.has(entryId)) return current;
      const next = new Set(current);
      next.add(entryId);
      try {
        window.localStorage.setItem(DISMISSED_RECOMMENDATIONS_KEY, JSON.stringify([...next]));
      } catch {
        // 本地存储不可用（隐私模式等）：本次会话内仍隐藏，下次重新出现。
      }
      return next;
    });
  };

  /**
   * 清单条目已经上百：一次全挂进 DOM 会让打开面板那一帧明显发顿。
   *
   * 这里做**增量挂载**而不是固定行高虚拟化：行高不固定（简介可展开、变体行数不定），
   * 固定高度窗口会把滚动条长度算错，玩家滚到一半会看到列表"跳"一下——那比慢更糟。
   * 先挂 40 行，滚到底再续 40 行；滚动条长度始终与真实内容一致。
   */
  const [limit, setLimit] = useState(INSTALL_STEP);
  useEffect(() => {
    setLimit(INSTALL_STEP);
  }, [query, range, page?.fetchedAt]);
  const windowed = useMemo(() => rest.slice(0, limit), [rest, limit]);
  const more = rest.length > windowed.length;
  const sentinel = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!more) return;
    const node = sentinel.current;
    if (!node || typeof IntersectionObserver === 'undefined') return;
    // 提前 200 px 续：玩家看不到"我已经到底了，还得再滚一下"的那一瞬。
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((item) => item.isIntersecting)) {
          setLimit((current) => current + INSTALL_STEP);
        }
      },
      { rootMargin: '200px' },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [more, windowed.length]);

  const entry = useMemo(() => {
    if (!picked) return null;
    for (const item of groups) {
      const hit = item.entries.find((candidate) => candidate.id === picked);
      if (hit) return hit;
    }
    return null;
  }, [groups, picked]);

  /** 这一条有没有开发通道。没有就是没有，不拿「稳定版」冒充一个选项。 */
  const dev = entry?.dev ?? null;
  const canReport = entry !== null && reportSources.includes(entry.id);
  /** 已失效：上游把包删了。按钮直接封死——重试是死路，界面不该再劝他按一次。 */
  const dead = entry?.flags?.includes('dead') ?? false;

  // 换到没有开发分支的条目上，渠道必须回落到稳定版：否则「开始」会带着一个
  // 上一次的选择去找宿主，而那条根本解析不出开发版。
  useEffect(() => {
    if (!dev) setChannel('stable');
  }, [dev]);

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

  /** 同步在途闸门：同一帧连点两次时 busy 状态还没重渲染，ref 先挡住第二次入队。 */
  const busyRef = useRef(false);
  const withBusy = async (run: () => Promise<void>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      await run();
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  /** 真正入队在线安装；门控就绪后由弹窗续跑也走这里（外层已持 busyRef）。 */
  const runInstall = async () => {
    if (!entry) return;
    try {
      const gameId = entry.gameId || ERA_GAME_ID;
      const def = await eraDefinition(gameId);
      // 启动目标**不在这里猜**：包里装的是什么，只有解开来才知道。早先这里传的是
      // eratw 定义里的推荐档文件名，于是所有游戏都被写上一个并不存在的 exe，
      // 宿主只好注入兜底引擎——改名引擎（`eraQueenA+.exe`）就是这样被换掉的。
      const task = await catalog.install(
        entry.id,
        eraRequest(entry.name, '', '', def.runtimeId, gameId),
        eraProfile(def, '', ''),
        channel,
      );
      setTaskId(task.id);
      await refreshTasks();
    } catch (raw) {
      // 清单还在，留在这一页：换个条目/重试比把玩家踢回一张空白清单更有用。
      reportFrom(raw);
    }
  };

  const start = () =>
    withBusy(async () => {
      if (!entry) return;
      // 安装前助手门控：直链 / 蓝奏来源恒 needsInstall=false，绝不能因本机助手缺失弹窗。
      const requirement = await sources.helperRequirements({ entryId: entry.id });
      if (requirement.needsInstall === true && requirement.requiresHelper === true) {
        // 续跑动作登记在全局控制器里，弹窗重渲染 / 本组件卸载都不丢。
        openHelperGate(requirement.requirements, () => void withBusy(runInstall));
        return;
      }
      await runInstall();
    }).catch((raw) => reportFrom(raw));

  const cancelTask = () =>
    withBusy(async () => {
      if (!taskId) return;
      try {
        await taskApi.cancel(taskId);
        await refreshTasks();
      } catch (raw) {
        reportFrom(raw);
      }
    });

  /**
   * 失败原地重来：宿主按当时存下的意图重新排一条，不用玩家回去重挑一遍条目。
   *
   * 只有意图不在了（上一版留下的账、或清单里这条真没了）才退回清单 —— 那时候
   * 直接失败也没意义，重挑一个版本往往就过了。
   */
  /** 直接重放失败任务（后端按原 intent 重排）。 */
  const doRetry = async (id: string) => {
    try {
      const next = await taskApi.retry(id);
      setTaskId(next.id);
      await refreshTasks();
    } catch (raw) {
      setTaskId(null);
      void refreshCatalog(false);
      reportFrom(raw);
    }
  };

  /** 失败原地重试：先过助手门控（网盘助手错误码），就绪后自动 retry。 */
  const retryTask = () =>
    withBusy(async () => {
      if (!taskId) return;
      if (entry && task?.error && HELPER_ERROR_CODES.has(task.error.code ?? '')) {
        try {
          const requirement = await sources.helperRequirements({
            entryId: entry.id,
            includeFallbackCandidates: true,
          });
          if (requirement.needsInstall === true && requirement.requiresHelper === true) {
            gatedTaskRef.current.add(taskId);
            openHelperGate(requirement.requirements, () => void withBusy(() => doRetry(taskId)));
            return;
          }
        } catch (raw) {
          reportFrom(raw);
          return;
        }
      }
      await doRetry(taskId);
    });

  // 任务运行中才因助手错误失败：自动弹门控，助手就绪后自动 retry（每任务只弹一次）。
  useEffect(() => {
    if (!task || task.state !== 'failed' || !task.error || !entry) return;
    if (!HELPER_ERROR_CODES.has(task.error.code ?? '')) return;
    if (gatedTaskRef.current.has(task.id)) return;
    let alive = true;
    void sources
      .helperRequirements({ entryId: entry.id, includeFallbackCandidates: true })
      .then((requirement) => {
        if (!alive) return;
        if (requirement.needsInstall === true && requirement.requiresHelper === true) {
          const id = task.id;
          gatedTaskRef.current.add(id);
          openHelperGate(requirement.requirements, () => void withBusy(() => doRetry(id)));
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [task?.id, task?.state, task?.error?.code, entry?.id]);

  const active = task !== null && (task.state === 'queued' || task.state === 'running');
  const failed = task?.state === 'failed' || task?.state === 'cancelled';
  // 上游已删包（404/410）重试不会成功：重试按钮必须消失，避免玩家无限撞同一面墙。
  const deadFailure = task?.state === 'failed' && task.error?.code === 'LAUNCHER_SOURCE_GONE';
  const originLabel = !page
    ? ''
    : page.origin === 'bundled'
      ? copy.install.origin.bundled
      : page.origin === 'remote'
        ? copy.install.origin.remote
        : copy.install.origin.cache;
  const sourceStatus = refreshing
    ? copy.install.refreshing
    : page?.stale && !refreshFailed
      ? copy.install.updating
      : '';
  const sourceMeta = page
    ? [originLabel, page.fetchedAt?.slice(0, 10), sourceStatus].filter(Boolean).join(' · ')
    : '';
  const percent =
    task?.progress && task.progress.total > 0
      ? Math.min(100, Math.floor((task.progress.done / task.progress.total) * 100))
      : null;

  return (
    <Modal wide label={copy.install.title} onClose={onClose} className="install-dialog">
      <div className="install-head">
        <div className="install-heading">
          <h2>{copy.install.title}</h2>
          {sourceMeta && (
            <span className="install-source" aria-live="polite">
              {sourceMeta}
            </span>
          )}
        </div>
        <div className="install-head-actions">
          {taskId === null && page && (
            <button
              type="button"
              className="button ghost tiny"
              disabled={refreshing}
              onClick={() => void refreshCatalog(true)}
            >
              {refreshing ? copy.install.refreshing : copy.install.refresh}
            </button>
          )}
          <button className="button ghost tiny" onClick={onClose}>
            {copy.actions.close}
          </button>
        </div>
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

          <div className="install-tools">
            <div className="segmented" role="group" aria-label={copy.install.filterLabel}>
              {DATE_RANGES.map((option) => (
                <button
                  key={option}
                  type="button"
                  className={range === option ? 'seg is-active' : 'seg'}
                  aria-pressed={range === option}
                  onClick={() => changeRange(option)}
                >
                  {copy.install.range[option]}
                </button>
              ))}
            </div>
            {/* 筛选生效时把「现在看到多少 / 一共多少」摆在明面上：列表变短不等于玩家能确定筛掉了什么。 */}
            {narrowed && page && (
              <span className="install-count" aria-live="polite">
                {f(copy.install.shownCount, { shown: shown.length, total: groups.length })}
              </span>
            )}
            <div className="segmented" role="group" aria-label={copy.install.sortLabel}>
              {SORT_KEYS.map((option) => (
                <button
                  key={option}
                  type="button"
                  className={sort === option ? 'seg is-active' : 'seg'}
                  aria-pressed={sort === option}
                  onClick={() => setSort(option)}
                >
                  {copy.install.sort[option]}
                </button>
              ))}
            </div>
          </div>

          {loading && !page && (
            <div className="install-loading" role="status">
              <p className="install-note">{copy.install.loading}</p>
              <div className="install-skeleton" aria-hidden="true">
                {[0, 1, 2, 3].map((key) => (
                  <div className="install-skeleton-row" key={key}>
                    <span className="skeleton-block install-skeleton-title" />
                    <span className="skeleton-block install-skeleton-line" />
                  </div>
                ))}
              </div>
              {slow && <p className="install-note">{copy.install.loadingSlow}</p>}
            </div>
          )}
          {catalogFailed && !page && (
            <div className="warn-line">
              <span>{copy.install.failed}</span>
              <button className="button tiny ghost" onClick={() => void refreshCatalog(false)}>
                {copy.actions.retry}
              </button>
            </div>
          )}
          {page && refreshFailed && (
            <div className="warn-line">
              <span>{copy.install.refreshFailed}</span>
              <button className="button tiny ghost" onClick={() => void refreshCatalog(true)}>
                {copy.actions.retry}
              </button>
            </div>
          )}
          {page && shown.length === 0 && (
            <div className="install-nomatch">
              <span>{narrowed ? copy.install.noMatch : copy.install.empty}</span>
              {narrowed && (
                <button type="button" className="button tiny ghost" onClick={clearFilters}>
                  {copy.install.showAll}
                </button>
              )}
            </div>
          )}
          {/* 一行名字长得像标题，不像选项：先说一句"选一个"，否则玩家只会盯着灰掉的开始键。 */}
          {page && shown.length > 0 && !entry && (
            <p className="install-note">{copy.install.pickHint}</p>
          )}

          <ul className="install-list">
            {recommended.map(({ item, rec }) => {
              const lead =
                item.entries.find((candidate) => candidate.id === picked) ?? item.entries[0];
              return (
                <InstallItem
                  key={`rec-${item.name}`}
                  item={item}
                  picked={picked}
                  expanded={openGroup === item.name}
                  briefOpen={brief === lead.id}
                  recommended={rec}
                  installedIds={installedEntryIds}
                  onChoose={choose}
                  onToggleBrief={setBrief}
                  onPick={setPicked}
                  onDismissRecommendation={dismissRecommendation}
                />
              );
            })}
            {recommended.length > 0 && rest.length > 0 && (
              <li className="install-rec-sep" aria-hidden="true" />
            )}
            {windowed.map((item) => {
              const lead =
                item.entries.find((candidate) => candidate.id === picked) ?? item.entries[0];
              return (
                <InstallItem
                  key={item.name}
                  item={item}
                  picked={picked}
                  expanded={openGroup === item.name}
                  briefOpen={brief === lead.id}
                  installedIds={installedEntryIds}
                  onChoose={choose}
                  onToggleBrief={setBrief}
                  onPick={setPicked}
                />
              );
            })}
          </ul>
          {more && <div ref={sentinel} className="install-sentinel" aria-hidden="true" />}

          {/* 渠道：只有真的另开了一条开发分支的条目才出现。
              没有开发通道而摆两个按钮，就是给玩家一个假选择。 */}
          {entry && dev && (
            <div className="channel-pick">
              <div className="channel-head">
                <span className="channel-label">{copy.install.channel.label}</span>
                <span className="muted">{copy.install.channel.hint}</span>
                {canReport && (
                  <button
                    className="button ghost tiny channel-report"
                    onClick={() => setReportOpen(true)}
                  >
                    {copy.install.channel.changelog}
                  </button>
                )}
              </div>
              <div className="channel-options" role="radiogroup" aria-label={copy.install.channel.label}>
                <button
                  role="radio"
                  aria-checked={channel === 'stable'}
                  className={channel === 'stable' ? 'channel-option is-chosen' : 'channel-option'}
                  onClick={() => setChannel('stable')}
                >
                  <span className="channel-name">{copy.install.channel.stable}</span>
                  <span className="channel-note">
                    {entry.updatedAt
                      ? f(copy.install.channel.stableHint, {
                          day: entry.updatedAt.slice(5, 10),
                        })
                      : copy.install.channel.stableNoDay}
                  </span>
                </button>
                <button
                  role="radio"
                  aria-checked={channel === 'dev'}
                  className={channel === 'dev' ? 'channel-option is-chosen is-dev' : 'channel-option'}
                  onClick={() => setChannel('dev')}
                >
                  <span className="channel-name">
                    {copy.install.channel.dev}
                    <span className="channel-pill is-dev">{dev.branch}</span>
                  </span>
                  <span className="channel-note">
                    {dev.headDay
                      ? f(copy.install.channel.devHint, { day: dev.headDay.slice(5, 10) })
                      : copy.install.channel.devNoDay}
                  </span>
                </button>
              </div>
              {channel === 'dev' && (
                <p className="channel-warn">{copy.install.channel.devWarn}</p>
              )}
            </div>
          )}

          <div className="install-foot">
            <span className="install-note">
              {dead ? copy.install.dead.note : copy.install.otherVersions}
            </span>
            <div className="install-actions">
              <button className="button ghost" onClick={onClose}>
                {copy.actions.cancel}
              </button>
              <button
                type="button"
                className="button primary"
                data-testid="install-start"
                disabled={!entry || busy || dead}
                onClick={() => void start()}
              >
                {dead ? copy.install.dead.blocked : copy.install.start}
              </button>
            </div>
          </div>
        </>
      )}

      {taskId !== null && (
        <div className="install-progress">
          <span className="install-name">
            {entry ? [entry.name, entry.version].filter(Boolean).join(' · ') : copy.install.title}
            {channel === 'dev' && (
              <span className="channel-pill is-dev">{copy.install.channel.dev}</span>
            )}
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
            {failed && !deadFailure && (
              <button
                type="button"
                className="button ghost"
                data-testid="install-retry"
                disabled={busy}
                onClick={() => {
                  if (task?.intent) void retryTask();
                  else {
                    // 没有意图可重放（上一版留下的账）：回到清单重挑，
                    // 同一个条目的临时故障，重试一次往往就过了。
                    setTaskId(null);
                    void refreshCatalog(false);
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
    {/* 汇报面板：底部主动作是把渠道切到开发版，不是立刻开装 ——
          玩家看完「改了什么」之后还要在安装页确认一次，别让一次点击跨两层。 */}
      {reportOpen && entry && (
        <ChangelogDialog
          entryId={entry.id}
          entryName={entry.name}
          onClose={() => setReportOpen(false)}
          onInstallDev={
            dev
              ? () => {
                  setChannel('dev');
                  setReportOpen(false);
                }
              : undefined
          }
        />
      )}
    </Modal>
  );
}
