/**
 * 工坊：签名源 → 索引 → 装进实例。
 *
 * 一个屏幕只有一个主操作：有源时是「搜索 + 安装」，没有源时是「添加源」。
 * 签名与依赖全部由宿主判定，这里只显示结论（已安装 / 可更新 / 缺依赖），
 * 不在前端复算一遍版本语义——两套判定迟早会说出不同的话。
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import { content as contentApi, workshop as shopApi } from '../api/client';
import type {
  InstalledContent,
  InstanceDto,
  WorkshopPackage,
  WorkshopSource,
  WorkshopUpdate,
} from '../api/types';
import { useAsk } from '../components/Ask';
import { copy, f } from '../copy';
import brand from '../assets/brand.png';
import { formatBytes } from '../lib/format';
import { refreshTasks, reportFrom, reportError, useLibrary } from '../store/launcher';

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

function SourceForm({ onDone }: { onDone: () => void }) {
  const [id, setId] = useState('');
  const [name, setName] = useState('');
  const [kind, setKind] = useState<WorkshopSource['kind']>('dir');
  const [location, setLocation] = useState('');
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    setBusy(true);
    try {
      await shopApi.addSource({ id, name, kind, location, publicKey: key });
      onDone();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const ready = id.trim() && location.trim() && key.trim().length === 64;

  return (
    <form
      className="form-grid"
      onSubmit={(event) => {
        event.preventDefault();
        if (ready) void submit();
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
        />
      </label>
      <label className="field">
        <span>{copy.workshop.fields.name}</span>
        <input value={name} onChange={(event) => setName(event.target.value)} />
      </label>
      <div className="segmented">
        {SOURCE_KINDS.map((option) => (
          <button
            key={option}
            type="button"
            className={option === kind ? 'seg is-active' : 'seg'}
            onClick={() => setKind(option)}
          >
            {kindLabel(option)}
          </button>
        ))}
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
        />
      </label>
      <label className="field">
        <span>{copy.workshop.fields.key}</span>
        <input
          className="mono"
          value={key}
          onChange={(event) => setKey(event.target.value)}
          placeholder="64 位十六进制"
          autoComplete="off"
        />
      </label>
      <div className="view-actions">
        <button className="button primary" type="submit" disabled={!ready || busy}>
          {copy.workshop.addSource}
        </button>
      </div>
    </form>
  );
}

function PackageRow({
  item,
  installed,
  update,
  canInstall,
  onInstall,
  onUninstall,
  busy,
}: {
  item: WorkshopPackage;
  installed?: InstalledContent;
  update?: WorkshopUpdate;
  canInstall: boolean;
  onInstall: () => void;
  onUninstall: () => void;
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
        <button
          className="button tiny"
          onClick={onInstall}
          disabled={busy || !canInstall || (installed !== undefined && update === undefined)}
        >
          {update ? copy.actions.apply : copy.actions.installPack}
        </button>
      </div>
    </li>
  );
}

const VISIBLE_STEP = 60;

export default function WorkshopView() {
  const { items: instances } = useLibrary();
  const [sources, setSources] = useState<WorkshopSource[]>([]);
  const [activeId, setActiveId] = useState<string>('');
  const [adding, setAdding] = useState(false);
  const [packages, setPackages] = useState<WorkshopPackage[] | null>(null);
  const [query, setQuery] = useState('');
  const [instanceId, setInstanceId] = useState('');
  const [installed, setInstalled] = useState<InstalledContent[]>([]);
  const [updates, setUpdates] = useState<WorkshopUpdate[]>([]);
  const [busy, setBusy] = useState<Busy>(null);
  // 索引里可能上千个包：先画 60 行，玩家要更多再给他。200 行一次铺满只在拖慢首帧。
  const [visible, setVisible] = useState(VISIBLE_STEP);
  const ask = useAsk();

  const active = sources.find((source) => source.id === activeId) ?? sources[0];
  // 实例清单被改（装完包/卸完包）就是「已安装」该重取的信号；
  // 任务终态只刷库，不刷这里的药丸，切页才会变——那正是这条要治的病。
  const revision = instances.find((item) => item.id === instanceId)?.updatedAt ?? '';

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
    return list;
  }, []);

  /** 加完源就地刷新并同步一次：玩家不该为了看见刚才那行去重开页面。 */
  const afterSourceAdded = useCallback(async () => {
    setAdding(false);
    try {
      const list = await loadSources();
      const added = list[list.length - 1];
      if (!added) return;
      setActiveId(added.id);
      await shopApi.sync(added.id);
      setPackages(await shopApi.search(added.id, ''));
      await loadSources();
    } catch (raw) {
      reportFrom(raw);
    }
  }, [loadSources]);

  useEffect(() => {
    void (async () => {
      try {
        const list = await shopApi.sources();
        setSources(list);
        if (list.length > 0) setActiveId(list[0].id);
      } catch (raw) {
        reportFrom(raw);
      }
    })();
  }, []);

  useEffect(() => {
    if (!instanceId && instances.length > 0) setInstanceId(instances[0].id);
  }, [instances, instanceId]);

  const reloadInstalled = useCallback(async () => {
    if (!instanceId) {
      setInstalled([]);
      setUpdates([]);
      return;
    }
    try {
      setInstalled(await contentApi.list(instanceId));
      if (active) setUpdates(await shopApi.updates(instanceId, active.id));
      else setUpdates([]);
    } catch (raw) {
      reportFrom(raw);
    }
  }, [instanceId, active]);

  useEffect(() => {
    void reloadInstalled();
  }, [reloadInstalled, revision]);

  const runSearch = useCallback(
    async (sourceId: string, text: string) => {
      if (!sourceId) return;
      setBusy('search');
      try {
        setPackages(await shopApi.search(sourceId, text));
      } catch (raw) {
        reportFrom(raw);
      } finally {
        setBusy(null);
      }
    },
    [],
  );

  useEffect(() => {
    setVisible(VISIBLE_STEP);
  }, [packages]);

  useEffect(() => {
    if (!active) {
      setPackages(null);
      return;
    }
    void runSearch(active.id, '');
    // 只在切源时重载一次；输入框的搜索走 onSubmit。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active?.id]);

  const sync = async () => {
    if (!active) return;
    setBusy('sync');
    try {
      const index = await shopApi.sync(active.id);
      setPackages(index.packages);
      setSources((list) =>
        list.map((source) =>
          source.id === active.id
            ? {
                ...source,
                packageCount: index.packages.length,
                // 同步成功就地消掉"索引已过期"那句：否则要重开页面才更新。
                lastSyncAt: new Date().toISOString(),
              }
            : source,
        ),
      );
      await reloadInstalled();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const removeSource = async () => {
    if (!active) return;
    if (!(await ask.confirm(f(copy.workshop.removeSourceConfirm, { name: active.name })))) return;
    try {
      await shopApi.removeSource(active.id);
      const list = await shopApi.sources();
      setSources(list);
      setActiveId(list[0]?.id ?? '');
      setPackages(null);
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const install = async (item: WorkshopPackage) => {
    if (!instanceId) {
      reportError({ message: copy.workshop.noInstance });
      return;
    }
    setBusy('install');
    try {
      await shopApi.install(instanceId, active.id, [item.id]);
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
    if (!active || !instanceId || updatableIds.length === 0) return;
    setBusy('install');
    try {
      await shopApi.install(instanceId, active.id, updatableIds);
      await Promise.all([refreshTasks(), reloadInstalled()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const uninstall = async (item: WorkshopPackage) => {
    if (!instanceId) return;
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

  return (
    <div className="view">
      <header className="view-head">
        <span className="view-sub">
          {f(copy.workshop.sourceCount, { count: sources.length })}
        </span>
        <div className="view-actions">
          {instances.length > 0 && (
            <select
              className="button ghost"
              value={instanceId}
              onChange={(event) => setInstanceId(event.target.value)}
              aria-label={copy.workshop.pickInstance}
            >
              {instances.map((item: InstanceDto) => (
                <option key={item.id} value={item.id}>
                  {item.name}
                </option>
              ))}
            </select>
          )}
          {active && (
            <button className="button ghost" onClick={() => void sync()} disabled={busy !== null}>
              {busy === 'sync' ? copy.workshop.syncing : copy.workshop.sync}
            </button>
          )}
          {active && (
            <button className="button ghost tiny" onClick={() => void removeSource()}>
              {copy.workshop.removeSource}
            </button>
          )}
          {active && instanceId && updatableIds.length > 0 && (
            <button
              className="button ghost"
              onClick={() => void updateAll()}
              disabled={busy !== null}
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

      {adding && <SourceForm onDone={() => void afterSourceAdded()} />}

      {sources.length > 1 && (
        <div className="segmented">
          {sources.map((source) => (
            <button
              key={source.id}
              className={source.id === active?.id ? 'seg is-active' : 'seg'}
              onClick={() => setActiveId(source.id)}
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
          onSubmit={(event) => {
            event.preventDefault();
            void runSearch(active.id, query);
          }}
        >
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={copy.workshop.search}
            aria-label={copy.workshop.search}
          />
          <button className="button tiny" type="submit" disabled={busy !== null}>
            {copy.workshop.search}
          </button>
        </form>
      )}

      {active && staleDays > 0 && (
        <div className="empty-inline">
          {f(copy.workshop.staleIndex, { days: staleDays })}
        </div>
      )}

      {active && packages !== null && packages.length === 0 && (
        <div className="empty-inline">
          {active.packageCount == null && !query.trim()
            ? copy.workshop.noIndex
            : copy.workshop.noResults}
        </div>
      )}

      {active && packages !== null && packages.length > 0 && instances.length === 0 && (
        <div className="empty-inline">{copy.workshop.noInstance}</div>
      )}

      {active && packages !== null && packages.length > 0 && (
        <ul className={packages.length > VISIBLE_STEP ? 'rows long' : 'rows'}>
          {packages.slice(0, visible).map((item) => (
            <PackageRow
              key={`${item.id}@${item.version}`}
              item={item}
              installed={installedById.get(item.id)}
              update={updatesById.get(item.id)}
              canInstall={Boolean(instanceId)}
              busy={busy !== null}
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
