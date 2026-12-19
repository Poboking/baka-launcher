/**
 * 工坊：签名源 → 索引 → 装进实例。
 *
 * 一个屏幕只有一个主操作：有源时是「搜索 + 安装」，没有源时是「添加源」。
 * 签名与依赖全部由宿主判定，这里只显示结论（已安装 / 可更新 / 缺依赖），
 * 不在前端复算一遍版本语义——两套判定迟早会说出不同的话。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { content as contentApi, workshop as shopApi } from '../api/client';
import type {
  InstalledContent,
  InstanceSummary,
  WorkshopPackage,
  WorkshopSource,
  WorkshopUpdate,
} from '../api/types';
import { useAsk } from '../components/Ask';
import Pick from '../components/Pick';
import { copy, f } from '../copy';
import brand from '../assets/brand.png';
import { formatBytes } from '../lib/format';
import {
  notify,
  refreshTasks,
  reportError,
  reportFrom,
  useLibrary,
  useProcess,
  useTasks,
} from '../store/launcher';
import {
  markWorkshopUpdatesSeen,
  useWorkshopUpdateDot,
  useWorkshopUpdates,
  type WorkshopPackageUpdate,
} from '../store/workshopUpdates';

type Busy = 'add' | 'sync' | 'search' | 'install' | null;

const SOURCE_KINDS: WorkshopSource['kind'][] = ['dir', 'https', 'git'];

/** 与 `engine/workshop/install.rs::STALE_INDEX_AFTER` 同一条口径。 */
const STALE_INDEX_DAYS = 7;

function kindLabel(kind: string): string {
  if (kind === 'dir') return copy.workshop.kindDir;
  if (kind === 'https') return copy.workshop.kindHttps;
  if (kind === 'git') return copy.workshop.kindGit;
  return kind;
}

/**
 * 加一个签名源。
 *
 * 提交键在信息不全时是灰的，但灰键不会说话：下面那行提示当场列出"还差什么"、
 * 公钥形状不对就直接说形状——不让玩家对着一个按不动的按钮猜。
 */
function SourceForm({
  onDone,
  onCancel,
}: {
  /** 传回新源的 id：列表顺序由宿主决定，"最后一条"不一定是刚加的那条。 */
  onDone: (sourceId: string) => void;
  onCancel: () => void;
}) {
  const [id, setId] = useState('');
  const [name, setName] = useState('');
  const [kind, setKind] = useState<WorkshopSource['kind']>('dir');
  const [location, setLocation] = useState('');
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);

  const trimmed = { id: id.trim(), name: name.trim(), location: location.trim(), key: key.trim() };
  const keyOk = /^[0-9a-f]{64}$/i.test(trimmed.key);
  const missing: string[] = [];
  if (!trimmed.id) missing.push(copy.workshop.fields.id);
  if (!trimmed.location) missing.push(copy.workshop.fields.location);
  if (!trimmed.key) missing.push(copy.workshop.fields.key);
  const ready = missing.length === 0 && keyOk;

  const submit = async () => {
    if (!ready) return;
    setBusy(true);
    try {
      const created = await shopApi.addSource({
        id: trimmed.id,
        name: trimmed.name || trimmed.id,
        kind,
        location: trimmed.location,
        publicKey: trimmed.key,
      });
      onDone(created.id);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="form-grid"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      <label className="field">
        <span>{copy.workshop.fields.id}</span>
        <input
          className="mono"
          value={id}
          onChange={(event) => setId(event.target.value)}
          placeholder="era-community"
          autoComplete="off"
          spellCheck={false}
        />
      </label>
      <label className="field">
        <span>{copy.workshop.fields.name}</span>
        <input value={name} onChange={(event) => setName(event.target.value)} />
      </label>
      <div className="field">
        <span>{copy.workshop.fields.kind}</span>
        <div className="segmented" role="group" aria-label={copy.workshop.fields.kind}>
          {SOURCE_KINDS.map((option) => (
            <button
              key={option}
              type="button"
              className={option === kind ? 'seg is-active' : 'seg'}
              aria-pressed={option === kind}
              onClick={() => setKind(option)}
            >
              {kindLabel(option)}
            </button>
          ))}
        </div>
      </div>
      <label className="field">
        <span>{copy.workshop.fields.location}</span>
        <input
          className="mono"
          value={location}
          onChange={(event) => setLocation(event.target.value)}
          placeholder={
            kind === 'dir'
              ? 'D:\\era-workshop'
              : kind === 'git'
                ? 'https://…/repo.git'
                : 'https://…/index.json'
          }
          autoComplete="off"
          spellCheck={false}
        />
      </label>
      <label className="field">
        <span>{copy.workshop.fields.key}</span>
        <input
          className="mono"
          value={key}
          onChange={(event) => setKey(event.target.value)}
          placeholder={copy.workshop.keyHint}
          autoComplete="off"
          spellCheck={false}
          aria-invalid={trimmed.key.length > 0 && !keyOk}
        />
      </label>
      <p className={trimmed.key.length > 0 && !keyOk ? 'form-hint is-bad' : 'form-hint'}>
        {trimmed.key.length > 0 && !keyOk
          ? copy.workshop.keyBad
          : missing.length > 0
            ? f(copy.workshop.needFields, { list: missing.join('、') })
            : copy.workshop.keyHint}
      </p>
      <div className="view-actions">
        <button className="button primary" type="submit" disabled={!ready || busy}>
          {copy.workshop.addSource}
        </button>
        <button className="button ghost" type="button" onClick={onCancel} disabled={busy}>
          {copy.actions.cancel}
        </button>
      </div>
    </form>
  );
}

function PackageRow({
  item,
  installed,
  update,
  globalUpdate,
  canInstall,
  onInstall,
  onUninstall,
  target,
  busy,
}: {
  item: WorkshopPackage;
  installed?: InstalledContent;
  update?: WorkshopUpdate;
  /** 跨实例全局检查结论：命中当前行时给琥珀点标记，与库页 is-update 同一套语言。 */
  globalUpdate?: WorkshopPackageUpdate;
  canInstall: boolean;
  onInstall: () => void;
  onUninstall: () => void;
  /** 装到哪个实例。写进安装键的提示里：装错实例是这类列表最容易犯的错。 */
  target?: string;
  busy: boolean;
}) {
  return (
    <li className="row-item">
      <div className="row-main">
        <div className="row-title">
          <span>{item.name || item.id}</span>
          <span className="mono muted">v{item.version}</span>
          {item.kind && <span className="pill">{item.kind}</span>}
          {installed && !update && (
            <span className="pill state-succeeded">
              {f(copy.workshop.installed, { version: installed.manifest.version })}
            </span>
          )}
          {update && (
            <span className="pill state-running">
              {f(copy.workshop.update, { version: update.availableVersion })}
            </span>
          )}
          {globalUpdate && (
            <span className="inst-state is-update" data-tip={copy.library.updateAvailableTip}>
              {copy.library.updateAvailable}
            </span>
          )}
        </div>
        {item.description && <div className="row-sub">{item.description}</div>}
        <div className="row-sub muted">
          {item.author && <span>{item.author}</span>}
          {item.size > 0 && <span>{formatBytes(item.size)}</span>}
          {item.requires.length > 0 && (
            <span>
              {f(copy.workshop.requires, {
                list: item.requires.map((need) => need.id).join('、'),
              })}
            </span>
          )}
          {item.conflicts.length > 0 && (
            <span>
              {f(copy.workshop.conflicts, { list: item.conflicts.join('、') })}
            </span>
          )}
        </div>
        {/* 信任要看得到出处：包 ID、哈希、下载地址都摊在这里，不给"神秘包"。 */}
        <details className="detail">
          <summary>{copy.workshop.fieldLabels}</summary>
          <dl className="kv tight">
            <dt>{copy.workshop.fields.id}</dt>
            <dd className="mono">{item.id}</dd>
            <dt>{copy.workshop.fieldOrder}</dt>
            <dd className="mono">{item.loadOrder}</dd>
            <dt>{copy.workshop.fieldSha}</dt>
            <dd className="mono">{item.sha256}</dd>
            <dt>{copy.workshop.fieldUrl}</dt>
            <dd className="mono">{item.downloadUrl}</dd>
            {item.license && (
              <>
                <dt>{copy.workshop.fieldLicense}</dt>
                <dd>{item.license}</dd>
              </>
            )}
            {item.homepage && (
              <>
                <dt>{copy.workshop.fieldHomepage}</dt>
                <dd className="mono">{item.homepage}</dd>
              </>
            )}
            {item.tags.length > 0 && (
              <>
                <dt>{copy.workshop.fieldTags}</dt>
                <dd>{item.tags.join('、')}</dd>
              </>
            )}
          </dl>
        </details>
      </div>
      <div className="row-actions">
        {installed && (
          <button className="button ghost tiny" onClick={onUninstall} disabled={busy}>
            {copy.actions.uninstall}
          </button>
        )}
        {/* 已经是最新就不放一颗永远按不动的「安装」：那颗灰键只会制造疑问。 */}
        {canInstall && !(installed && !update) && (
          <button
            className="button tiny"
            onClick={onInstall}
            disabled={busy}
            data-tip={target ? f(copy.workshop.installToName, { name: target }) : undefined}
          >
            {update ? copy.actions.apply : copy.actions.installPack}
          </button>
        )}
      </div>
    </li>
  );
}

const VISIBLE_STEP = 60;
/** 边打边查的防抖窗口。索引在本地、一次查询是毫秒级，180 ms 只用来压住连打。 */
const SEARCH_DEBOUNCE_MS = 180;

/**
 * 工坊页上一次的投影（模块级，跨挂载存活）。
 *
 * 工坊的数据全在本地索引里，但取它要两次 IPC（源列表 + 当前源的包），中间那几十毫秒
 * 页面是空的 —— 玩家读到的就是"进工坊先卡一下"。这里把上次的源、上次选中的源、
 * 每个源上次的结果都留着：进页面立刻画出来，同时后台照常对一次；对完不一样才换。
 *
 * 只缓存**只读投影**，不缓存忙闲与错误：那些必须现场重新判定。
 */
const paint: {
  sources: WorkshopSource[];
  activeId: string;
  packages: Map<string, WorkshopPackage[]>;
} = { sources: [], activeId: '', packages: new Map() };

function remember(key: 'sources' | 'activeId', value: WorkshopSource[] | string) {
  if (key === 'sources') paint.sources = value as WorkshopSource[];
  else paint.activeId = value as string;
}

function rememberPackages(sourceId: string, list: WorkshopPackage[]) {
  if (!sourceId) return;
  paint.packages.set(sourceId, list);
}

/** 根错误面「打开工坊」的跳转意图：nonce 保证每次点击都重新应用一次。 */
export interface WorkshopIntent {
  nonce: number;
  instanceId?: string;
  sourceId?: string;
  query?: string;
}

export default function WorkshopView({
  onGoLibrary,
  intent,
  recheckNonce = 0,
  onIntentConsumed,
}: {
  onGoLibrary: () => void;
  intent?: WorkshopIntent | null;
  recheckNonce?: number;
  onIntentConsumed?: (nonce: number) => void;
}) {
  const { items: instances } = useLibrary();
  // 上一次的投影：进页面先画它，后台再对一次（stale-while-revalidate）。
  // 没有它时每次进工坊都是"空白 → 取源 → 再取包"两跳，看着像卡了两下。
  const [sources, setSources] = useState<WorkshopSource[]>(paint.sources);
  const [activeId, setActiveId] = useState<string>(paint.activeId);
  const [adding, setAdding] = useState(false);
  const [packages, setPackages] = useState<WorkshopPackage[] | null>(
    paint.packages.get(paint.activeId) ?? null,
  );
  /** `packages` 这一份列表属于哪个源：切源时必须换掉，不能把旧源的包挂在新源下面。 */
  const packagesSourceRef = useRef<string>(paint.activeId);
  const installedSeq = useRef(0);
  const [query, setQuery] = useState('');
  const [instanceId, setInstanceId] = useState('');
  const [installed, setInstalled] = useState<InstalledContent[]>([]);
  const [updates, setUpdates] = useState<WorkshopUpdate[]>([]);
  const [busy, setBusy] = useState<Busy>(null);
  // 索引里可能上千个包：先画 60 行，玩家要更多再给他。200 行一次铺满只在拖慢首帧。
  const [visible, setVisible] = useState(VISIBLE_STEP);
  const ask = useAsk();

  // 跨实例全局更新结论（宿主落盘 + 事件）：工坊页据此列出具体可更新包，不做轮询。
  const workshopState = useWorkshopUpdates();
  const workshopDot = useWorkshopUpdateDot();
  const globalUpdates = useMemo(
    () => (workshopState?.updates ?? []).filter((update) => update.status === 'update_available'),
    [workshopState],
  );

  // 目标实例在跑的时候装包 = 往正被进程占用的目录里写文件。内容包页早就拦了，这里不能放行。
  const targetProcess = useProcess(instanceId || null);
  const targetLive =
    targetProcess?.state === 'running' ||
    targetProcess?.state === 'starting' ||
    targetProcess?.state === 'stopping';

  const active = sources.find((source) => source.id === activeId) ?? sources[0];
  // 实例清单被改（装完包/卸完包）就是「已安装」该重取的信号；
  // 任务终态只刷库，不刷这里的药丸，切页才会变——那正是这条要治的病。
  const revision = instances.find((item) => item.id === instanceId)?.updatedAt ?? '';
  const { all: tasks } = useTasks();
  /**
   * 第二路信号：内容任务的终态。实例的 `updatedAt` 不一定因为装包而变，
   * 只认它就会出现"明明装好了，药丸还写着可安装，切一页才更新"。
   */
  const taskRevision = tasks
    .filter(
      (task) =>
        task.instanceId === instanceId &&
        (task.kind.startsWith('content-') || task.kind === 'workshop-install'),
    )
    .map((task) => `${task.id}:${task.state}`)
    .join('|');

  /**
   * 远端源多久没同步成功了。宿主在装包前会按同一条 7 天口径拒绝，
   * 界面先说一句，玩家就不会走到"点安装 → 报错"这条路。
   */
  const staleDays = useMemo(() => {
    if (!active || active.kind === 'dir' || !active.lastSyncAt) return 0;
    const syncedAt = Date.parse(active.lastSyncAt);
    if (Number.isNaN(syncedAt)) return 0;
    const days = Math.floor((Date.now() - syncedAt) / 86_400_000);
    return days >= STALE_INDEX_DAYS ? days : 0;
  }, [active]);

  const loadSources = useCallback(async () => {
    const list = await shopApi.sources();
    setSources(list);
    remember('sources', list);
    return list;
  }, []);

  /** 加完源就地刷新并同步一次：玩家不该为了看见刚才那行去重开页面。 */
  const afterSourceAdded = useCallback(
    async (sourceId: string) => {
      setAdding(false);
      try {
        await loadSources();
        setActiveId(sourceId);
        remember('activeId', sourceId);
        await shopApi.sync(sourceId);
        const fresh = await shopApi.search(sourceId, '');
        rememberPackages(sourceId, fresh);
        packagesSourceRef.current = sourceId;
        setPackages(fresh);
        await loadSources();
      } catch (raw) {
        reportFrom(raw);
      }
    },
    [loadSources],
  );

  useEffect(() => {
    void (async () => {
      try {
        const list = await shopApi.sources();
        setSources(list);
        remember('sources', list);
        if (list.length > 0 && !paint.activeId) remember('activeId', list[0].id);
        if (list.length > 0) setActiveId((current) => current || list[0].id);
      } catch (raw) {
        reportFrom(raw);
      }
    })();
  }, []);

  useEffect(() => {
    // 选中的实例被删掉时，`instanceId` 会停在一个已经不存在的 id 上；下拉框却按
    // `options[0]` 显示，看起来选着 A，实际把包装向一个死 id。跟着库一起纠正。
    if (instances.length === 0) {
      if (instanceId) setInstanceId('');
      return;
    }
    if (!instances.some((item: InstanceSummary) => item.id === instanceId)) {
      setInstanceId(instances[0].id);
    }
  }, [instances, instanceId]);

  const activeSourceId = active?.id ?? '';
  const reloadInstalled = useCallback(async () => {
    const seq = ++installedSeq.current;
    if (!instanceId) {
      setInstalled([]);
      setUpdates([]);
      return;
    }
    try {
      const list = await contentApi.list(instanceId);
      if (seq !== installedSeq.current) return;
      setInstalled(list);
      if (!activeSourceId) {
        if (seq === installedSeq.current) setUpdates([]);
        return;
      }
      const nextUpdates = await shopApi.updates(instanceId, activeSourceId);
      if (seq !== installedSeq.current) return;
      setUpdates(nextUpdates);
    } catch (raw) {
      if (seq !== installedSeq.current) return;
      // 实例/源切换后旧结论不能继续挂在新的目标上。
      setInstalled([]);
      setUpdates([]);
      reportFrom(raw);
    }
  }, [instanceId, activeSourceId]);

  useEffect(() => {
    void reloadInstalled();
  }, [reloadInstalled, revision, taskRevision]);

  /** 后发的那次搜索为准：连着打字会有多条请求在飞，慢的那条后到就是"关键词已经改了，屏幕上却是旧结果"。 */
  const searchSeq = useRef(0);
  /** 防抖那颗定时器：回车要能一脚踩掉它，否则一次提交会发两条 IPC。 */
  const searchTimer = useRef(0);

  const runSearch = useCallback(
    async (sourceId: string, text: string) => {
      if (!sourceId) return;
      const seq = ++searchSeq.current;
      // 搜索不抢别人手里的锁：安装/同步还在这时候按一下搜索，一收工就把 `busy`
      // 清成 null，安装键又亮起来——同一包能被排两次。
      setBusy((current) => (current === null ? 'search' : current));
      try {
        const found = await shopApi.search(sourceId, text);
        // 已经被更新的一次覆盖：这条结果属于上一个关键词，落到屏幕上就是错的结果。
        if (seq !== searchSeq.current) return;
        rememberPackages(sourceId, found);
        packagesSourceRef.current = sourceId;
        setPackages(found);
      } catch (raw) {
        if (seq === searchSeq.current) reportFrom(raw);
      } finally {
        if (seq === searchSeq.current) {
          setBusy((current) => (current === 'search' ? null : current));
        }
      }
    },
    [],
  );

  useEffect(() => {
    setVisible(VISIBLE_STEP);
  }, [packages]);

  // 边打边出结果：索引在本地，让玩家先回车再看结果没有任何理由。
  // 切源、清空、改关键词都走这一条；回车在提交处踩掉防抖，立刻查。
  // 切源不防抖：那次不是"打字"，玩家盯着的是空列表，多等 180 ms 纯属迟钝。
  const lastSource = useRef('');
  useEffect(() => {
    if (!active) {
      lastSource.current = '';
      packagesSourceRef.current = '';
      setPackages(null);
      setBusy((current) => (current === 'search' ? null : current));
      return;
    }
    const delay = lastSource.current === active.id ? SEARCH_DEBOUNCE_MS : 0;
    lastSource.current = active.id;
    // 切源先把列表换成新源的缓存/空态；不能沿用上一个源的包，否则搜索失败时会一直挂错源。
    if (packagesSourceRef.current !== active.id) {
      packagesSourceRef.current = active.id;
      setPackages(paint.packages.get(active.id) ?? null);
    }
    window.clearTimeout(searchTimer.current);
    searchTimer.current = window.setTimeout(
      () => void runSearch(active.id, query),
      delay,
    );
    return () => {
      window.clearTimeout(searchTimer.current);
      // 防抖窗口或卸载时立刻作废在途查询：旧关键词的回包不能盖住当前界面。
      searchSeq.current += 1;
    };
  }, [active, query, runSearch]);

  const sync = async () => {
    if (!active || busy !== null) return;
    setBusy('sync');
    try {
      const index = await shopApi.sync(active.id);
      rememberPackages(active.id, index.packages);
      packagesSourceRef.current = active.id;
      setPackages(index.packages);
      setSources((list) => {
        const next = list.map((source) =>
          source.id === active.id
            ? {
                ...source,
                packageCount: index.packages.length,
                // 同步成功就地消掉"索引已过期"那句：否则要重开页面才更新。
                lastSyncAt: new Date().toISOString(),
              }
            : source,
        );
        remember('sources', next);
        return next;
      });
      await reloadInstalled();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy((current) => (current === 'sync' ? null : current));
    }
  };

  // 根错误面「打开工坊」：落到工坊页后预选目标实例/源/搜索词；应用完即清，
  // 避免离开再回来时旧意图覆盖玩家手动选择。
  useEffect(() => {
    if (!intent) return;
    if (intent.instanceId) setInstanceId(intent.instanceId);
    if (intent.sourceId) {
      setActiveId(intent.sourceId);
      remember('activeId', intent.sourceId);
    }
    if (intent.query !== undefined) setQuery(intent.query);
    onIntentConsumed?.(intent.nonce);
  }, [intent, onIntentConsumed]);

  // 根错误面「重新检查」：工坊页内重跑当前源同步，与头栏「同步」走同一个 handler。
  const syncRef = useRef<() => void>(() => {});
  syncRef.current = () => {
    void sync();
  };
  const lastRecheckNonce = useRef(recheckNonce);
  useEffect(() => {
    if (recheckNonce === lastRecheckNonce.current) return;
    lastRecheckNonce.current = recheckNonce;
    syncRef.current();
  }, [recheckNonce]);

  const removeSource = async () => {
    if (!active || busy !== null) return;
    if (
      !(await ask.confirm(f(copy.workshop.removeSourceConfirm, { name: active.name }), {
        danger: true,
      }))
    )
      return;
    try {
      const removingId = active.id;
      await shopApi.removeSource(removingId);
      const list = await shopApi.sources();
      paint.packages.delete(removingId);
      packagesSourceRef.current = '';
      searchSeq.current += 1;
      setSources(list);
      remember('sources', list);
      setActiveId(list[0]?.id ?? '');
      remember('activeId', list[0]?.id ?? '');
      setPackages(null);
      setUpdates([]);
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const install = async (item: WorkshopPackage) => {
    if (!instanceId) {
      reportError({ message: copy.workshop.noInstance });
      return;
    }
    if (!active || targetLive || busy !== null) return;
    setBusy('install');
    try {
      await shopApi.install(instanceId, active.id, [item.id]);
      notify('info', copy.workshop.queued);
      await Promise.all([refreshTasks(), reloadInstalled()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  // 只更新「当前源里确实有的」那些包：别的源的包得回到它自己的源去更新。
  const updatableIds = useMemo(
    () =>
      updates
        .filter((update) => packages?.some((item) => item.id === update.id))
        .map((update) => update.id),
    [updates, packages],
  );

  const updateAll = async () => {
    if (!active || !instanceId || updatableIds.length === 0 || targetLive || busy !== null) return;
    setBusy('install');
    try {
      await shopApi.install(instanceId, active.id, updatableIds);
      notify('info', copy.workshop.queued);
      await Promise.all([refreshTasks(), reloadInstalled()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const uninstall = async (item: WorkshopPackage) => {
    if (!instanceId || targetLive || busy !== null) return;
    // 卸载会还原它覆盖过的文件：和详情页的卸载同一个门槛，别让工坊这条捷径绕过确认。
    if (
      !(await ask.confirm(f(copy.workshop.uninstallConfirm, { name: item.name || item.id }), {
        danger: true,
      }))
    )
      return;
    setBusy('install');
    try {
      await shopApi.uninstall(instanceId, item.id);
      await Promise.all([refreshTasks(), reloadInstalled()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const installedById = useMemo(() => {
    const map = new Map<string, InstalledContent>();
    for (const pack of installed) map.set(pack.manifest.id, pack);
    return map;
  }, [installed]);

  const updatesById = useMemo(() => {
    const map = new Map<string, WorkshopUpdate>();
    for (const update of updates) map.set(update.id, update);
    return map;
  }, [updates]);

  const globalById = useMemo(() => {
    const map = new Map<string, WorkshopPackageUpdate>();
    for (const update of globalUpdates) map.set(update.packageId, update);
    return map;
  }, [globalUpdates]);

  /**
   * 全局结论里的包，只有在当前「实例 + 源 + 搜索结果 + 单实例更新结论」都对得上时
   * 才给一键更新；对不上就只给明确下一步，不造一颗按不动的按钮。
   */
  const actionableGlobal = useCallback(
    (packageId: string): WorkshopPackage | undefined => {
      if (!instanceId || !active) return undefined;
      const pkg = packages?.find((item) => item.id === packageId);
      if (!pkg || !updatesById.has(packageId)) return undefined;
      return pkg;
    },
    [instanceId, active, packages, updatesById],
  );

  /** 全局结论跨实例、不带源/实例归属；当前上下文接不上时给玩家一句能照做的下一步。 */
  const globalNextStep = useCallback((): string => {
    if (!instanceId) return copy.workshop.globalPickInstance;
    if (!active) return copy.workshop.globalPickSource;
    return copy.workshop.globalSwitchContext;
  }, [instanceId, active]);

  return (
    <div className="view">
      <header className="view-head">
        <span className="view-sub">
          {f(copy.workshop.sourceCount, { count: sources.length })}
        </span>
        <div className="view-actions">
          {/* 源都没装，选“装到哪个实例”没有任何意义；留着只会让人以为这是源选择器。 */}
          {sources.length > 0 && instances.length > 0 && (
            <>
              <span className="muted">{copy.workshop.installTo}</span>
              <Pick
                value={instanceId}
                label={copy.workshop.pickInstance}
                options={instances.map((item: InstanceSummary) => ({ value: item.id, label: item.name }))}
                onChange={setInstanceId}
              />
            </>
          )}
          {active && (
            <button className="button ghost" onClick={() => void sync()} disabled={busy !== null}>
              {busy === 'sync' ? copy.workshop.syncing : copy.workshop.sync}
            </button>
          )}
          {active && (
            <button
              className="button ghost tiny"
              onClick={() => void removeSource()}
              disabled={busy !== null}
            >
              {copy.workshop.removeSource}
            </button>
          )}
          {active && instanceId && updatableIds.length > 0 && (
            <button
              className="button ghost"
              onClick={() => void updateAll()}
              disabled={busy !== null || targetLive}
            >
              {f(copy.workshop.updateAll, { count: updatableIds.length })}
            </button>
          )}
          {/* 一个屏幕只有一个主操作：没有源时主操作在空态里，头栏不再重复一遍。 */}
          {sources.length > 0 && (
            <button className="button ghost" onClick={() => setAdding((open) => !open)}>
              {copy.workshop.addSource}
            </button>
          )}
        </div>
      </header>

      {adding && (
        <SourceForm
          onDone={(sourceId) => void afterSourceAdded(sourceId)}
          onCancel={() => setAdding(false)}
        />
      )}

      {globalUpdates.length > 0 && (
        <section
          className="workshop-updates"
          aria-label={f(copy.workshop.globalUpdatesTitle, { count: globalUpdates.length })}
        >
          <div className="workshop-updates-head">
            <span className="inst-state is-update">
              {f(copy.workshop.globalUpdatesTitle, { count: globalUpdates.length })}
            </span>
            {workshopDot && (
              <button
                type="button"
                className="button ghost tiny"
                onClick={() => markWorkshopUpdatesSeen()}
              >
                {copy.workshop.ackKnown}
              </button>
            )}
          </div>
          <ul className="workshop-updates-list">
            {globalUpdates.map((update) => {
              const matched = actionableGlobal(update.packageId);
              return (
                <li key={update.packageId} className="workshop-update-row">
                  <span className="inst-state is-update" aria-hidden="true" />
                  <span className="mono workshop-update-id">{update.packageId}</span>
                  <span className="muted">
                    {update.installedVersion}
                    {update.latestVersion ? ` → ${update.latestVersion}` : ''}
                  </span>
                  <span className="workshop-update-action">
                    {matched ? (
                      <button
                        type="button"
                        className="button tiny"
                        disabled={busy !== null || targetLive}
                        onClick={() => void install(matched)}
                      >
                        {copy.actions.apply}
                      </button>
                    ) : (
                      <span className="muted">{globalNextStep()}</span>
                    )}
                  </span>
                </li>
              );
            })}
          </ul>
        </section>
      )}

      {sources.length > 1 && (
        <div className="segmented" role="group" aria-label={copy.workshop.title}>
          {sources.map((source) => (
            <button
              key={source.id}
              type="button"
              className={source.id === active?.id ? 'seg is-active' : 'seg'}
              aria-pressed={source.id === active?.id}
              onClick={() => {
                    setActiveId(source.id);
                    remember('activeId', source.id);
                  }}
            >
              {source.name}
            </button>
          ))}
        </div>
      )}

      {!active && !adding && (
        <div className="empty">
          <div className="empty-mark"><img src={brand} alt="" width={40} height={40} /></div>
          <div className="empty-title">{copy.workshop.empty}</div>
          <div className="empty-hint">{copy.workshop.emptyHint}</div>
          <div className="empty-actions">
            <button className="button primary" onClick={() => setAdding(true)}>
              {copy.workshop.addSource}
            </button>
          </div>
        </div>
      )}

      {active && (
        <form
          className="workshop-search"
          role="search"
          onSubmit={(event) => {
            event.preventDefault();
            // 回车是"现在就要"：踩掉防抖那颗，别再让它在 180 ms 后补一枪。
            window.clearTimeout(searchTimer.current);
            void runSearch(active.id, query);
          }}
        >
          <div className="search-wrap">
            <input
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Escape' && query) {
                  event.preventDefault();
                  event.stopPropagation();
                  setQuery('');
                }
              }}
              placeholder={copy.workshop.search}
              aria-label={copy.workshop.search}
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
          <button className="button tiny" type="submit" disabled={busy !== null}>
            {copy.workshop.search}
          </button>
          {/* 结果条数用 live 区播报：搜索是异步的，键盘/读屏玩家需要一个"结果变了"的信号。 */}
          {packages !== null && (
            <span className="found" aria-live="polite">
              {f(copy.workshop.found, { count: packages.length })}
            </span>
          )}
        </form>
      )}

      {active && staleDays > 0 && (
        <div className="warn-line">
          <span>{f(copy.workshop.staleIndex, { days: staleDays })}</span>
          <button
            className="button tiny ghost"
            onClick={() => void sync()}
            disabled={busy !== null}
          >
            {busy === 'sync' ? copy.workshop.syncing : copy.workshop.sync}
          </button>
        </div>
      )}

      {active && targetLive && <div className="warn-line">{copy.workshop.stopFirst}</div>}

      {active && packages === null && (
        <div className="empty-inline">{copy.workshop.loading}</div>
      )}

      {active && packages !== null && instances.length === 0 && (
        <div className="warn-line">
          <span>{copy.workshop.noInstance}</span>
          <button type="button" className="button tiny ghost" onClick={onGoLibrary}>
            {copy.workshop.goCreate}
          </button>
        </div>
      )}

      {active && packages !== null && packages.length === 0 && (
        <div className="empty-inline">
          {active.packageCount == null && !query.trim()
            ? copy.workshop.noIndex
            : copy.workshop.noResults}
        </div>
      )}

      {active && packages !== null && packages.length > 0 && (
        <ul className={packages.length > VISIBLE_STEP ? 'rows long' : 'rows'}>
          {packages.slice(0, visible).map((item) => (
            <PackageRow
              key={`${item.id}@${item.version}`}
              item={item}
              installed={installedById.get(item.id)}
              update={updatesById.get(item.id)}
              globalUpdate={globalById.get(item.id)}
              canInstall={Boolean(instanceId)}
              target={instances.find((item: InstanceSummary) => item.id === instanceId)?.name}
              busy={busy !== null || targetLive}
              onInstall={() => void install(item)}
              onUninstall={() => void uninstall(item)}
            />
          ))}
          {packages.length > visible && (
            <li className="row-item">
              <div className="row-main">
                <button
                  className="button ghost"
                  onClick={() => setVisible((count) => count + VISIBLE_STEP)}
                >
                  {f(copy.workshop.more, { total: packages.length - visible })}
                </button>
              </div>
            </li>
          )}
        </ul>
      )}

      {active && (
        <div className="view-sub muted">
          {/* 玩家认得源名；目录名只是我们内部的落点。 */}
          {active.name}
          {active.packageCount != null
            ? ` · ${f(copy.workshop.packageCount, { count: active.packageCount })}`
            : ''}
        </div>
      )}
      {ask.node}
    </div>
  );
}
