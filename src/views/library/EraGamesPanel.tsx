import {
  memo,
  startTransition,
  useCallback,
  useDeferredValue,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from 'react';
import { eraGames as eraGamesApi, sources as sourcesApi, tasks as taskApi } from '../../api/client';
import type {
  EraGame,
  EraGamesCatalog,
  EraTaxonomyOption,
  HelperRequirement,
  KoujouLink,
  TaskDto,
} from '../../api/types';
import Modal from '../../components/Modal';
import { copy as appCopy, f } from '../../copy';
import { libraryCopy } from '../../copy/library';
import { IconChevron } from '../../components/icons';
import { isHelperError, openHelperGate } from '../../lib/helperGate';
import { refreshTasks, reportFrom, useTasks } from '../../store/launcher';
import { KoujouTaskStatus } from './KoujouPanel';
import {
  copyText,
  formatTime,
  helperIdForLink,
  linkSupport,
  openExternal,
  providerClass,
} from './resourceHelpers';

const BATCH_SIZE = 8;
const ERA_GAMES_EVENT = 'baka:era-games';
type SortKey = 'default' | 'name' | 'updated' | 'links';
type LayoutKey = 'list' | 'grid';

type EraInstallFn = (gameId: string, linkIndices: number[]) => Promise<TaskDto>;
/** 宿主若补上真实安装命令则自动启用；当前只有读取命令时退回“门控后打开链接”。 */
const eraInstall = (eraGamesApi as unknown as { install?: EraInstallFn }).install;

function ListViewIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path d="M5.5 4h8M5.5 8h8M5.5 12h8" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
      <circle cx="2.4" cy="4" r="1.1" fill="currentColor" />
      <circle cx="2.4" cy="8" r="1.1" fill="currentColor" />
      <circle cx="2.4" cy="12" r="1.1" fill="currentColor" />
    </svg>
  );
}

function GridViewIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect x="2" y="2" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
      <rect x="9" y="2" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
      <rect x="2" y="9" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
      <rect x="9" y="9" width="5" height="5" rx="1" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}

function optionLabel(options: EraTaxonomyOption[], value: string, fallback: string): string {
  if (!value) return fallback;
  return options.find((item) => item.value === value)?.label ?? value;
}

function statusTone(status: string): string {
  if (status === '发布') return ' is-enabled';
  if (status === '更新') return ' is-meta';
  if (status === '测试版' || status === 'WIP') return ' is-warn';
  if (status === '弃坑') return ' is-down';
  return ' is-meta';
}

function firstAutoIndex(game: EraGame): number | null {
  const index = game.links.findIndex((link) => linkSupport(link) !== 'unsupported');
  return index >= 0 ? index : null;
}

function pickEraTask(tasks: TaskDto[], gameId: string): TaskDto | null {
  const matched = tasks.filter(
    (task) =>
      (task.kind === 'era-game-install' || task.kind === 'koujou-install') &&
      (task.koujouIntent?.resourceId === gameId ||
        (task as TaskDto & { eraGameId?: string }).eraGameId === gameId),
  );
  if (matched.length === 0) return null;
  const active = matched.find((task) => task.state === 'queued' || task.state === 'running');
  if (active) return active;
  return matched.reduce((latest, task) =>
    String(task.createdAt) > String(latest.createdAt) ? task : latest,
  );
}

function ProviderPill({ provider, kind }: { provider: string; kind?: string }) {
  return (
    <span className={`lib-provider ${providerClass(provider, kind)}`} data-tip={provider}>
      {provider}
    </span>
  );
}

function AuthorTag({ game }: { game: EraGame }) {
  const copy = libraryCopy.eraGames;
  const author = game.author || copy.metaUntitled;
  const forum = game.forum || copy.forumFallback;
  const avatar =
    Array.from(author).find((char) => /[\p{L}\p{N}]/u.test(char)) ?? '?';
  return (
    <span className="lib-author" data-tip={f(copy.authorTitle, { forum, author })}>
      <span className="lib-author-avatar" aria-hidden="true">
        {avatar}
      </span>
      <span className="lib-author-platform">{forum}</span>
      <span className="lib-author-sep">·</span>
      <span className="lib-author-name">{author}</span>
    </span>
  );
}

function actionLabel(link: KoujouLink, fallback: string): string {
  if (!link.url) return fallback;
  const support = linkSupport(link);
  if (support === 'unsupported') return fallback;
  if (support === 'helper' && eraInstall) return libraryCopy.eraGames.helperDownload;
  return libraryCopy.eraGames.directOpen;
}

/* ------------------------------ 游戏卡片 ------------------------------ */

const EraGameCard = memo(function EraGameCard({
  game,
  taxonomy,
  task,
  onOpen,
  onOpenSource,
  onAction,
  onCancelTask,
  onRetryTask,
}: {
  game: EraGame;
  taxonomy: EraGamesCatalog['taxonomy'];
  task: TaskDto | null;
  onOpen: (game: EraGame) => void;
  onOpenSource: (game: EraGame) => void;
  onAction: (game: EraGame, index: number) => void;
  onCancelTask: (taskId: string) => void;
  onRetryTask: (taskId: string) => void;
}) {
  const copy = libraryCopy.eraGames;
  const stop = (event: { stopPropagation: () => void }) => event.stopPropagation();
  const extraLinks = Math.max(0, game.links.length - 2);
  const autoIndex = firstAutoIndex(game);
  const active = task !== null && (task.state === 'queued' || task.state === 'running');
  const statusText = game.status || copy.statusUnknown;
  const gameIdText = optionLabel(taxonomy.gameIds, game.gameId, copy.gameIdUnknown);
  const tagLabels = game.tags;
  const primaryLabel =
    autoIndex === null
      ? copy.noAutoLink
      : active
        ? copy.installing
        : actionLabel(game.links[autoIndex], copy.directOpen);
  return (
    <article className="lib-res-card is-clickable lib-era-card" onClick={() => onOpen(game)}>
      <div className="lib-res-main">
        <div className="lib-res-head">
          <button
            type="button"
            className="lib-addon-name lib-res-title"
            aria-label={f(copy.viewDetail, { name: game.name })}
            onClick={(event) => {
              stop(event);
              onOpen(game);
            }}
          >
            {game.name}
          </button>
          <span className={`lib-flag${statusTone(game.status)}`}>{statusText}</span>
          <span className="lib-flag is-meta">{gameIdText}</span>
          {game.version && (
            <span className="lib-chip">{f(copy.metaVersion, { version: game.version })}</span>
          )}
          <AuthorTag game={game} />
        </div>
        <p className="lib-res-intro">{game.summary || copy.introEmpty}</p>
        <div className="lib-res-tags">
          {tagLabels.slice(0, 4).map((tag) => (
            <span key={tag} className="lib-chip is-tag">
              {tag}
            </span>
          ))}
          {game.updatedAt && (
            <span className="lib-chip">{f(copy.metaUpdated, { date: formatTime(game.updatedAt) })}</span>
          )}
          {game.links.slice(0, 2).map((link, index) => (
            <ProviderPill
              key={`${link.provider}-${index}-${link.url}`}
              provider={link.provider}
              kind={link.kind}
            />
          ))}
          {extraLinks > 0 && (
            <span className="lib-chip">{f(copy.moreLinks, { count: extraLinks })}</span>
          )}
        </div>
      </div>
      <div className="lib-res-side">
        <div className="lib-res-meta">
          <span>{f(copy.linksCount, { count: game.links.length })}</span>
        </div>
        <button
          className="button compact primary lib-res-install"
          type="button"
          data-testid="era-card-install"
          disabled={active || autoIndex === null}
          data-tip={autoIndex === null ? copy.noAutoLink : undefined}
          onClick={(event) => {
            stop(event);
            if (autoIndex !== null) onAction(game, autoIndex);
          }}
        >
          {primaryLabel}
        </button>
        {task && (
          <div onClick={(event) => event.stopPropagation()}>
            <KoujouTaskStatus
              task={task}
              compact
              onCancel={() => onCancelTask(task.id)}
              onRetry={() => onRetryTask(task.id)}
            />
          </div>
        )}
        <div className="lib-res-act">
          <button
            className="button compact ghost"
            type="button"
            disabled={!game.sourceUrl}
            data-tip={copy.openSource}
            onClick={(event) => {
              stop(event);
              onOpenSource(game);
            }}
          >
            {copy.detailSource}
          </button>
        </div>
      </div>
    </article>
  );
});

/* ------------------------------ 游戏详情 ------------------------------ */

function EraLinkRow({
  link,
  index,
  copiedKey,
  copyKey,
  onCopy,
  onAction,
  disabled,
}: {
  link: KoujouLink;
  index: number;
  copiedKey: string | null;
  copyKey: string;
  onCopy: (key: string, text: string) => void;
  onAction: (index: number) => void;
  disabled: boolean;
}) {
  const copy = libraryCopy.eraGames;
  const support = linkSupport(link);
  const hasUrl = Boolean(link.url && link.url.trim());
  const kindLabel =
    support === 'direct'
      ? copy.kindLabelDirect
      : support === 'helper'
        ? eraInstall
          ? copy.kindLabelHelper
          : copy.kindLabelNetdisk
        : copy.kindLabelExternal;
  const primary =
    support === 'unsupported' || !hasUrl
      ? copy.openExternal
      : support === 'helper' && eraInstall
        ? copy.helperDownload
        : copy.directOpen;
  return (
    <li className={`lib-link-row lib-era-link${!hasUrl ? ' is-unsupported' : ''}`}>
      <div className="lib-link-info">
        <div className="lib-link-head">
          <ProviderPill provider={link.provider || copy.linkFallback} kind={link.kind} />
          <span className={`lib-link-kind is-${support}`}>{kindLabel}</span>
          <span className="lib-link-url" data-tip={link.url}>
            {link.url || copy.linkDisabled}
          </span>
        </div>
        {(link.codes.length > 0 || link.floor != null) && (
          <div className="lib-link-meta">
            {link.codes.length > 0 && (
              <span className="lib-link-code">
                {copy.codeLabel}：
                {link.codes.map((code) => {
                  const key = `${copyKey}:${code}`;
                  return (
                    <button
                      key={code}
                      type="button"
                      className="lib-code-btn"
                      data-tip={copy.copyCode}
                      onClick={() => onCopy(key, code)}
                    >
                      {code}
                      <small>{copiedKey === key ? copy.copied : copy.copyCode}</small>
                    </button>
                  );
                })}
              </span>
            )}
            {link.floor != null && (
              <span className="muted">{f(copy.floor, { floor: link.floor })}</span>
            )}
          </div>
        )}
      </div>
      <div className="lib-link-actions">
        <button
          className="button compact primary"
          type="button"
          data-testid="era-link-action"
          disabled={disabled || !hasUrl}
          data-tip={!hasUrl ? copy.linkDisabled : undefined}
          onClick={() => onAction(index)}
        >
          {primary}
        </button>
        {hasUrl && eraInstall && support !== 'unsupported' && (
          <button
            className="button compact"
            type="button"
            aria-label={f(copy.openLinkLabel, { provider: link.provider || copy.linkFallback })}
            onClick={() => void openExternal(link.url)}
          >
            {copy.open}
          </button>
        )}
      </div>
    </li>
  );
}

function EraGameDetail({
  game,
  taxonomy,
  copiedKey,
  onCopy,
  onClose,
  task,
  onAction,
  onCancelTask,
  onRetryTask,
}: {
  game: EraGame;
  taxonomy: EraGamesCatalog['taxonomy'];
  copiedKey: string | null;
  onCopy: (key: string, text: string) => void;
  onClose: () => void;
  task: TaskDto | null;
  onAction: (index: number) => void;
  onCancelTask: (taskId: string) => void;
  onRetryTask: (taskId: string) => void;
}) {
  const copy = libraryCopy.eraGames;
  const activeTask = task !== null && (task.state === 'queued' || task.state === 'running');
  const statusText = game.status || copy.statusUnknown;
  const gameIdText = optionLabel(taxonomy.gameIds, game.gameId, copy.gameIdUnknown);
  const seriesText = optionLabel(taxonomy.series, game.series, copy.seriesUnknown);
  const langText = optionLabel(taxonomy.langs, game.lang, copy.langUnknown);
  const passwordKey = `era-pwd:${game.id}`;
  const rows: Array<[string, string]> = [
    [copy.infoVersion, game.version || copy.infoUntitled],
    [copy.infoGameId, gameIdText],
    [copy.infoSeries, seriesText],
    [copy.infoLang, langText],
    [copy.infoStatus, statusText],
    [copy.infoUpdatedAt, game.updatedAt ? formatTime(game.updatedAt) : copy.infoUntitled],
  ];
  return (
    <Modal className="lib-detail-dialog" label={game.name} onClose={onClose}>
      <div className="install-head">
        <h2>{game.name}</h2>
        <button className="button ghost tiny" type="button" onClick={onClose}>
          {copy.close}
        </button>
      </div>
      <div className="lib-detail-sub">
        <span className={`lib-flag${statusTone(game.status)}`}>{statusText}</span>
        <span className="lib-flag is-meta">{gameIdText}</span>
        <AuthorTag game={game} />
        {game.version && <span>{f(copy.metaVersion, { version: game.version })}</span>}
      </div>

      <div className="lib-detail-block">
        <span className="lib-detail-label">{copy.introLabel}</span>
        <p>{game.summary || copy.introEmpty}</p>
      </div>

      {game.description && game.description !== game.summary && (
        <div className="lib-detail-block">
          <span className="lib-detail-label">{copy.descriptionLabel}</span>
          <p>{game.description}</p>
        </div>
      )}

      <div className="lib-detail-block">
        <span className="lib-detail-label">{copy.detailInfo}</span>
        <div className="lib-info-grid">
          {rows.map(([label, value]) => (
            <div key={label} className="lib-info-item">
              <span>{label}</span>
              <b>{value}</b>
            </div>
          ))}
          <div className="lib-info-item">
            <span>{copy.infoUnpackPassword}</span>
            {game.unpackPassword ? (
              <b>
                <button
                  type="button"
                  className="lib-code-btn"
                  data-tip={copy.copyPassword}
                  onClick={() => onCopy(passwordKey, game.unpackPassword as string)}
                >
                  {game.unpackPassword}
                  <small>{copiedKey === passwordKey ? copy.copied : copy.copyPassword}</small>
                </button>
              </b>
            ) : (
              <b>{copy.passwordNone}</b>
            )}
          </div>
        </div>
      </div>

      {game.tags.length > 0 && (
        <div className="lib-detail-block">
          <span className="lib-detail-label">{copy.tagsLabel}</span>
          <div className="lib-detail-tags">
            {game.tags.map((tag) => (
              <span key={tag} className="lib-chip is-tag">
                {tag}
              </span>
            ))}
          </div>
        </div>
      )}

      <div className="lib-detail-block">
        <span className="lib-detail-label">{copy.detailLinks}</span>
        {game.links.length === 0 ? (
          <p>{copy.noLinks}</p>
        ) : (
          <ul className="lib-link-list">
            {game.links.map((link, index) => (
              <EraLinkRow
                key={`${link.provider}-${index}-${link.url}`}
                link={link}
                index={index}
                copiedKey={copiedKey}
                copyKey={`${game.id}:${index}:${link.url}`}
                onCopy={onCopy}
                onAction={onAction}
                disabled={activeTask}
              />
            ))}
          </ul>
        )}
      </div>

      {task && (
        <div className="lib-detail-block">
          <KoujouTaskStatus
            task={task}
            onCancel={() => onCancelTask(task.id)}
            onRetry={() => onRetryTask(task.id)}
          />
        </div>
      )}

      <div className="lib-detail-actions">
        <button
          className="button"
          type="button"
          disabled={!game.sourceUrl}
          onClick={() => void openExternal(game.sourceUrl)}
        >
          {copy.openSource}
        </button>
      </div>
    </Modal>
  );
}

/* ------------------------------ 网盘游戏面板 ------------------------------ */

function EraGamesPanel({ open }: { open: boolean }) {
  const copy = libraryCopy.eraGames;
  const [supported, setSupported] = useState(true);
  const [games, setGames] = useState<EraGame[]>([]);
  const [counts, setCounts] = useState<EraGamesCatalog['counts'] | null>(null);
  const [taxonomy, setTaxonomy] = useState<EraGamesCatalog['taxonomy']>({
    tags: [],
    gameIds: [],
    series: [],
    langs: [],
    statuses: [],
    linkKinds: [],
    excludeReasons: [],
  });
  const [generatedAt, setGeneratedAt] = useState('');
  const [source, setSource] = useState('bundled');
  const [stale, setStale] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [refreshing, setRefreshing] = useState(false);

  const [query, setQuery] = useState('');
  const [gameIdFilter, setGameIdFilter] = useState('');
  const [tagFilter, setTagFilter] = useState('');
  const [sort, setSort] = useState<SortKey>('default');
  const [layout, setLayout] = useState<LayoutKey>('list');
  const [resOpen, setResOpen] = useState(true);
  const [loadedCount, setLoadedCount] = useState(BATCH_SIZE);
  const [loadingMore, setLoadingMore] = useState(false);
  const [detailId, setDetailId] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const { all: tasks } = useTasks();
  const taskByGame = useMemo(() => {
    const map = new Map<string, TaskDto>();
    for (const game of games) {
      const task = pickEraTask(tasks, game.id);
      if (task) map.set(game.id, task);
    }
    return map;
  }, [tasks, games]);

  const resBodyId = useId();
  const resScrollRef = useRef<HTMLDivElement>(null);
  const loadTimer = useRef<number | null>(null);
  const copyTimer = useRef<number | null>(null);
  const loadSeq = useRef(0);
  const tasksRef = useRef(tasks);
  tasksRef.current = tasks;
  const panelMountedRef = useRef(true);
  const panelOpenRef = useRef(open);
  panelOpenRef.current = open;
  const gatedTaskRef = useRef<Set<string>>(new Set());
  const inflightRef = useRef<Set<string>>(new Set());

  useEffect(() => {
    panelMountedRef.current = true;
    return () => {
      panelMountedRef.current = false;
    };
  }, []);

  const load = useCallback(async (force = false) => {
    const seq = ++loadSeq.current;
    if (force) setRefreshing(true);
    else setFailed(false);
    try {
      const catalog = await eraGamesApi.list(force);
      if (seq !== loadSeq.current) return;
      setSupported(catalog.supported);
      setGames(catalog.games);
      setCounts(catalog.counts);
      setTaxonomy(catalog.taxonomy);
      setGeneratedAt(catalog.generatedAt);
      setSource(catalog.source);
      setStale(catalog.stale);
      setLoaded(true);
      setFailed(false);
    } catch {
      if (seq !== loadSeq.current) return;
      setFailed(true);
    } finally {
      if (seq === loadSeq.current) setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    if (!open) return;
    void load(false);
    return () => {
      loadSeq.current += 1;
    };
  }, [open, load]);

  useEffect(() => {
    if (!open) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    import('@tauri-apps/api/event')
      .then(({ listen }) =>
        listen(ERA_GAMES_EVENT, (event: { payload?: { ok?: boolean } }) => {
          if (!disposed && event.payload?.ok) void load(false);
        }),
      )
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [open, load]);

  useEffect(
    () => () => {
      if (loadTimer.current !== null) window.clearTimeout(loadTimer.current);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    },
    [],
  );

  const deferredQuery = useDeferredValue(query);

  const tagOptions = useMemo(() => {
    const used = new Set(games.flatMap((game) => game.tags));
    return taxonomy.tags.filter((tag) => used.has(tag.label) || used.has(tag.id));
  }, [taxonomy.tags, games]);

  const gameIdOptions = useMemo(() => {
    const used = new Set(games.map((game) => game.gameId));
    return taxonomy.gameIds.filter((item) => used.has(item.value));
  }, [taxonomy.gameIds, games]);

  const visible = useMemo(() => {
    const needle = deferredQuery.trim().toLowerCase();
    return games
      .filter((game) => {
        if (gameIdFilter && game.gameId !== gameIdFilter) return false;
        if (tagFilter && !game.tags.includes(tagFilter)) return false;
        if (!needle) return true;
        return [
          game.name,
          game.author,
          game.summary,
          game.description,
          game.version,
          game.gameId,
          game.series,
          game.lang,
          game.status,
          game.forum,
          ...game.tags,
          ...game.links.map((link) => `${link.provider} ${link.kind}`),
        ]
          .join(' ')
          .toLowerCase()
          .includes(needle);
      })
      .sort((left, right) => {
        if (sort === 'name') return left.name.localeCompare(right.name, 'zh-Hans-CN');
        if (sort === 'links') return right.links.length - left.links.length;
        if (sort === 'updated') return right.updatedAt.localeCompare(left.updatedAt);
        return 0;
      });
  }, [games, deferredQuery, gameIdFilter, tagFilter, sort]);

  useEffect(() => {
    if (loadTimer.current !== null) {
      window.clearTimeout(loadTimer.current);
      loadTimer.current = null;
    }
    setLoadingMore(false);
    setLoadedCount(BATCH_SIZE);
    if (resScrollRef.current) resScrollRef.current.scrollTop = 0;
  }, [deferredQuery, gameIdFilter, tagFilter, sort]);

  const shown = visible.slice(0, loadedCount);
  const hasMore = shown.length < visible.length;
  const visibleLenRef = useRef(visible.length);
  visibleLenRef.current = visible.length;
  const loadedCountRef = useRef(loadedCount);
  loadedCountRef.current = loadedCount;

  const loadMore = useCallback(() => {
    if (loadingMore || loadTimer.current !== null) return;
    setLoadingMore(true);
    loadTimer.current = window.setTimeout(() => {
      loadTimer.current = null;
      startTransition(() => {
        setLoadedCount((count) => Math.min(visibleLenRef.current, count + BATCH_SIZE));
        setLoadingMore(false);
      });
    }, 320);
  }, [loadingMore]);

  useEffect(() => {
    if (!resOpen || loadingMore || !hasMore) return;
    const box = resScrollRef.current;
    if (box && box.scrollHeight <= box.clientHeight + 44) loadMore();
  }, [shown.length, visible.length, resOpen, loadingMore, hasMore, layout, loadMore]);

  const onResScroll = (event: React.UIEvent<HTMLDivElement>) => {
    const box = event.currentTarget;
    if (box.scrollTop + box.clientHeight >= box.scrollHeight - 120) loadMore();
  };

  const openDetail = useCallback((game: EraGame) => setDetailId(game.id), []);
  const openSource = useCallback((game: EraGame) => {
    void openExternal(game.sourceUrl);
  }, []);

  const handleCopy = useCallback((key: string, text: string) => {
    void copyText(text).then((ok) => {
      if (!ok) {
        reportFrom(new Error(libraryCopy.koujou.copyFailed));
        return;
      }
      setCopiedKey(key);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        copyTimer.current = null;
        setCopiedKey(null);
      }, 1500);
    });
  }, []);

  const resetFilters = useCallback(() => {
    setQuery('');
    setGameIdFilter('');
    setTagFilter('');
  }, []);

  const doInstall = useCallback(async (game: EraGame, index: number) => {
    if (!eraInstall) {
      await openExternal(game.links[index]?.url ?? '');
      return;
    }
    await eraInstall(game.id, [index]);
    await refreshTasks();
  }, []);

  /** 无真实安装命令时，所有链接只打开网页：绝不查助手、绝不弹门控。 */
  const runLinkAction = useCallback(
    async (game: EraGame, index: number) => {
      const link = game.links[index];
      if (!link || !link.url) return;
      if (!eraInstall) {
        await openExternal(link.url);
        return;
      }
      const key = `${game.id}:${index}`;
      if (inflightRef.current.has(key)) return;
      inflightRef.current.add(key);
      try {
        const helperId = helperIdForLink(link);
        if (!helperId) {
          // 直链 / 蓝奏绝不查助手、不弹窗。
          await doInstall(game, index);
          return;
        }
        const status = await sourcesApi.status();
        const helper = status.helpers.find((item) => item.id === helperId);
        const ready = helper?.available === true;
        if (!ready) {
          const required: HelperRequirement = {
            id: helperId,
            requiredVersion: helper?.requiredVersion ?? '',
            installedVersion: helper?.version ?? null,
            state: helper?.state ?? 'missing',
            ready: false,
          };
          openHelperGate([required], () => doInstall(game, index));
          return;
        }
        await doInstall(game, index);
      } catch (raw) {
        reportFrom(raw);
      } finally {
        inflightRef.current.delete(key);
      }
    },
    [doInstall],
  );

  const cancelTask = useCallback(async (taskId: string) => {
    try {
      await taskApi.cancel(taskId);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    }
  }, []);

  const retryTask = useCallback(
    async (taskId: string) => {
      try {
        const task = tasksRef.current.find((item) => item.id === taskId);
        if (task && isHelperError(task.error?.code) && eraInstall) {
          const gameId = task.koujouIntent?.resourceId ?? '';
          const linkIndices = task.koujouIntent?.linkIndices ?? [];
          const game = games.find((item) => item.id === gameId);
          const link = game?.links[linkIndices[0] ?? -1];
          const helperId = link ? helperIdForLink(link) : null;
          if (helperId && !gatedTaskRef.current.has(taskId)) {
            gatedTaskRef.current.add(taskId);
            const status = await sourcesApi.status();
            const helper = status.helpers.find((item) => item.id === helperId);
            if (helper?.available !== true) {
              const required: HelperRequirement = {
                id: helperId,
                requiredVersion: helper?.requiredVersion ?? '',
                installedVersion: helper?.version ?? null,
                state: helper?.state ?? 'missing',
                ready: false,
              };
              openHelperGate([required], async () => {
                await taskApi.retry(taskId);
                await refreshTasks();
              });
              return;
            }
          }
        }
        await taskApi.retry(taskId);
        await refreshTasks();
      } catch (raw) {
        reportFrom(raw);
      }
    },
    [games],
  );

  const detail = detailId ? games.find((item) => item.id === detailId) ?? null : null;
  const sourceLabel =
    source === 'remote'
      ? copy.sourceRemote
      : source === 'cache'
        ? copy.sourceCache
        : copy.sourceBundled;
  const sourceMeta = generatedAt
    ? f(copy.sourceMeta, { source: sourceLabel, time: formatTime(generatedAt) })
    : sourceLabel;
  const countsMeta = counts
    ? f(copy.countsMeta, { games: counts.games, links: counts.links })
    : '';

  if (!loaded && !failed) {
    return (
      <section className="lib-res-section lib-era-section" aria-label={copy.title}>
        <div className="lib-res-loading">{copy.loading}</div>
      </section>
    );
  }

  if (!loaded && failed) {
    return (
      <section className="lib-res-section lib-era-section" aria-label={copy.title}>
        <div className="lib-inline-error" role="alert">
          <span>{copy.failed}</span>
          <button type="button" className="button tiny ghost" onClick={() => void load(false)}>
            {appCopy.actions.retry}
          </button>
        </div>
      </section>
    );
  }

  if (loaded && !supported) return null;

  return (
    <section className="lib-res-section lib-era-section" aria-label={copy.title}>
      <div className="lib-res-section-head">
        <h3 className="lib-sub-title">{copy.title}</h3>
        <span className="muted">
          {countsMeta ? `${countsMeta} · ` : ''}
          {sourceMeta}
          {stale ? ` · ${copy.stale}` : ''}
        </span>
        <span className="lib-res-count">{f(copy.count, { count: visible.length })}</span>
        <button
          type="button"
          className={`lib-res-collapse${resOpen ? ' is-open' : ''}`}
          aria-expanded={resOpen}
          aria-controls={resBodyId}
          onClick={() => setResOpen((value) => !value)}
        >
          <span>{resOpen ? copy.collapse : copy.expand}</span>
          <IconChevron size={14} />
        </button>
      </div>
      <div
        id={resBodyId}
        className={`lib-res-body${resOpen ? ' is-open' : ''}`}
        aria-hidden={!resOpen}
        inert={!resOpen}
      >
        <div className="lib-res-body-inner">
          {failed && (
            <div className="lib-inline-error" role="alert">
              <span>{copy.failed}</span>
              <button type="button" className="button tiny ghost" onClick={() => void load(false)}>
                {appCopy.actions.retry}
              </button>
            </div>
          )}
          <div className="lib-res-tools">
            <input
              className="install-search lib-res-search"
              placeholder={copy.searchPlaceholder}
              aria-label={copy.searchLabel}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
            <label className="lib-sort-wrap">
              <span className="muted">{copy.filterGameIdLabel}</span>
              <select
                className="lib-sort"
                aria-label={copy.filterGameIdLabel}
                value={gameIdFilter}
                onChange={(event) => setGameIdFilter(event.target.value)}
              >
                <option value="">{copy.filterGameIdAll}</option>
                {gameIdOptions.map((item) => (
                  <option key={item.value || 'unknown'} value={item.value}>
                    {item.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="lib-sort-wrap">
              <span className="muted">{copy.sortLabel}</span>
              <select
                className="lib-sort"
                aria-label={copy.sortLabel}
                value={sort}
                onChange={(event) => {
                  const next = event.target.value;
                  setSort(
                    next === 'name' || next === 'links' || next === 'updated' ? next : 'default',
                  );
                }}
              >
                <option value="default">{copy.sortDefault}</option>
                <option value="updated">{copy.sortUpdated}</option>
                <option value="name">{copy.sortName}</option>
                <option value="links">{copy.sortLinks}</option>
              </select>
            </label>
            <button
              type="button"
              className="button tiny ghost lib-res-refresh"
              disabled={refreshing}
              onClick={() => void load(true)}
            >
              {refreshing ? copy.refreshing : copy.refresh}
            </button>
            <div className="lib-view-switch" role="group" aria-label={copy.layoutList}>
              <button
                type="button"
                className={layout === 'list' ? 'is-active' : ''}
                aria-pressed={layout === 'list'}
                aria-label={copy.layoutList}
                data-tip={copy.layoutList}
                onClick={() => setLayout('list')}
              >
                <ListViewIcon />
              </button>
              <button
                type="button"
                className={layout === 'grid' ? 'is-active' : ''}
                aria-pressed={layout === 'grid'}
                aria-label={copy.layoutGrid}
                data-tip={copy.layoutGrid}
                onClick={() => setLayout('grid')}
              >
                <GridViewIcon />
              </button>
            </div>
          </div>

          {tagOptions.length > 0 && (
            <div className="lib-era-tagbar" role="group" aria-label={copy.filterTagLabel}>
              <button
                type="button"
                className={`lib-era-tag${tagFilter === '' ? ' is-active' : ''}`}
                aria-pressed={tagFilter === ''}
                onClick={() => setTagFilter('')}
              >
                {copy.filterTagAll}
              </button>
              {tagOptions.map((tag) => (
                <button
                  key={tag.id}
                  type="button"
                  className={`lib-era-tag${tagFilter === tag.label ? ' is-active' : ''}`}
                  aria-pressed={tagFilter === tag.label}
                  data-tip={tag.description}
                  onClick={() => setTagFilter((value) => (value === tag.label ? '' : tag.label))}
                >
                  {tag.label}
                </button>
              ))}
            </div>
          )}

          {visible.length === 0 ? (
            <div className="lib-empty">
              <span>{games.length === 0 ? copy.empty : copy.noMatch}</span>
              {games.length > 0 && (
                <button type="button" className="button tiny ghost" onClick={resetFilters}>
                  {copy.showAll}
                </button>
              )}
            </div>
          ) : (
            <>
              <div
                ref={resScrollRef}
                className="lib-res-scroll lib-era-scroll"
                tabIndex={0}
                role="region"
                aria-label={f(copy.listLabel, {
                  shown: shown.length,
                  total: visible.length,
                })}
                onScroll={onResScroll}
              >
                <div className={layout === 'grid' ? 'lib-res-grid' : 'lib-res-list'}>
                  {shown.map((game) => (
                    <EraGameCard
                      key={game.id}
                      game={game}
                      taxonomy={taxonomy}
                      task={taskByGame.get(game.id) ?? null}
                      onOpen={openDetail}
                      onOpenSource={openSource}
                      onAction={(item, index) => void runLinkAction(item, index)}
                      onCancelTask={cancelTask}
                      onRetryTask={retryTask}
                    />
                  ))}
                </div>
                <div
                  className={`lib-res-more${loadingMore ? ' is-loading' : ''}`}
                  role="status"
                  aria-live="polite"
                >
                  {loadingMore ? (
                    <>
                      <span className="lib-res-spinner" aria-hidden="true" />
                      {copy.loadingMore}
                    </>
                  ) : hasMore ? (
                    f(copy.loadMore, { shown: shown.length, total: visible.length })
                  ) : (
                    f(copy.allLoaded, { count: visible.length })
                  )}
                </div>
              </div>
              <p className="install-note lib-res-note">{copy.note}</p>
            </>
          )}
        </div>
      </div>

      {detail && (
        <EraGameDetail
          key={detail.id}
          game={detail}
          taxonomy={taxonomy}
          copiedKey={copiedKey}
          onCopy={handleCopy}
          onClose={() => setDetailId(null)}
          task={taskByGame.get(detail.id) ?? null}
          onAction={(index) => void runLinkAction(detail, index)}
          onCancelTask={cancelTask}
          onRetryTask={retryTask}
        />
      )}
    </section>
  );
}

export default memo(EraGamesPanel);