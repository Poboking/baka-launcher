/**
 * 内容包：列表 / 启停 / 排序 / 卸载 / 安装（先计划后落盘）/ 诊断。
 *
 * 冲突决议只在计划里出现；默认 `abort`，玩家点「覆盖冲突并安装」才给 `overwrite`/`replace`。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { content as contentApi, pick, workshop as shopApi } from '../../api/client';
import type {
  ContentIssue,
  ContentPlan,
  InstalledContent,
  WorkshopLockPackage,
} from '../../api/types';
import { useAsk } from '../../components/Ask';
import Loading from '../../components/Loading';
import Modal from '../../components/Modal';
import { copy, f } from '../../copy';
import { conflictKindText, contentCopy, detailCopy } from '../../copy/detail';
import { supportsKoujou } from '../../lib/era';
import { formatBytes, formatDate } from '../../lib/format';
import { refreshTasks, reportFrom } from '../../store/launcher';

export default function ContentPanel({
  instanceId,
  revision,
  running,
  fileBusy,
  gameId,
  onOpenLibrary,
}: {
  instanceId: string;
  revision: string;
  running: boolean;
  /** 同一实例上另有任务在写文件（修复/复制/切版本/移除）：内容变更必须等它结束。 */
  fileBusy: boolean;
  /** 口上资源只对 eraTW 开放；其它游戏不显示相关提示。 */
  gameId: string;
  onOpenLibrary?: () => void;
}) {
  const [packs, setPacks] = useState<InstalledContent[] | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [lock, setLock] = useState<WorkshopLockPackage[]>([]);
  const [issues, setIssues] = useState<ContentIssue[] | null>(null);
  const [plan, setPlan] = useState<ContentPlan | null>(null);
  const [busy, setBusy] = useState(false);
  const loadSeq = useRef(0);
  const ask = useAsk();
  // 锁里只留了源 id；玩家认得的是源名，取不到就退回 id。
  const [sourceNames, setSourceNames] = useState<Record<string, string>>({});

  const load = useCallback(async () => {
    const seq = ++loadSeq.current;
    try {
      const [list, locked] = await Promise.all([
        contentApi.list(instanceId),
        shopApi.lock(instanceId).catch(() => null),
      ]);
      if (seq !== loadSeq.current) return;
      setPacks(list);
      setLoadFailed(false);
      setIssues(null);
      setLock(locked?.packages ?? []);
    } catch {
      if (seq !== loadSeq.current) return;
      // 这一页自己写着「内容包读不出来」并给着重试；不再弹第二张失败卡。
      // 读失败不能退化成「没有内容包」：玩家会以为自己的包被删了。
      setPacks(null);
      setLoadFailed(true);
    }
  }, [instanceId]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  useEffect(() => {
    void shopApi
      .sources()
      .then((list) =>
        setSourceNames(Object.fromEntries(list.map((source) => [source.id, source.name]))),
      )
      .catch(() => setSourceNames({}));
  }, []);

  const blocked = busy || running || fileBusy;

  const install = async () => {
    if (blocked) return;
    try {
      const archive = await pick.archive(copy.dialog.pickArchiveTitle);
      if (!archive) return;
      setBusy(true);
      setPlan(await contentApi.plan(instanceId, archive));
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  /**
   * 落盘。冲突必须**逐条**给决定：宿主 `match_decisions` 是"漏一条即整包拒绝"，
   * 传空决议不会自动跳过，只会报「还有冲突没有决断」。所以两条路都要把
   * 每一条冲突显式写出来——skip 也是决定。
   */
  const apply = async (mode: 'skip' | 'overwrite') => {
    if (!plan || blocked) return;
    setBusy(true);
    try {
      const resolutions = plan.conflicts.map((conflict) => ({
        rootId: conflict.rootId,
        path: conflict.path,
        action:
          mode === 'skip'
            ? 'skip'
            : conflict.kind === 'other-pack' || conflict.existingPackId
              ? 'replace'
              : 'overwrite',
      }));
      await contentApi.apply(plan.planId, resolutions.length > 0 ? resolutions : undefined);
      setPlan(null);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const toggle = async (pack: InstalledContent) => {
    if (blocked) return;
    setBusy(true);
    try {
      await contentApi.setEnabled(instanceId, pack.manifest.id, !pack.enabled);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const move = async (index: number, delta: number) => {
    if (!packs || blocked) return;
    const ordered = [...packs].sort((a, b) => a.order - b.order);
    const target = index + delta;
    if (target < 0 || target >= ordered.length) return;
    const ids = ordered.map((pack) => pack.manifest.id);
    [ids[index], ids[target]] = [ids[target], ids[index]];
    setBusy(true);
    try {
      await contentApi.setOrder(instanceId, ids);
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const uninstall = async (pack: InstalledContent) => {
    if (blocked) return;
    if (
      !(await ask.confirm(f(contentCopy.confirmUninstall, { name: pack.manifest.name }), {
        danger: true,
      }))
    )
      return;
    setBusy(true);
    try {
      // 列表不回传文件明细；后端以 ownership 为权威，缺省 files 即卸载全部归属文件。
      await contentApi.uninstall(instanceId, pack.manifest.id);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const diagnose = async () => {
    if (blocked) return;
    setBusy(true);
    try {
      const result = await contentApi.diagnose(instanceId);
      setIssues(result.issues);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const ordered = packs ? [...packs].sort((a, b) => a.order - b.order) : [];
  // 计数来自列表；「检查冲突」只在列表已经报出问题时才需要展开细节。
  const issueTotal = packs?.reduce((sum, pack) => sum + pack.issueCount, 0) ?? 0;

  // 只有从工坊装的包才在锁里；手装的包没有来源可写，也就不编。
  const lockById = useMemo(() => {
    const map = new Map<string, WorkshopLockPackage>();
    for (const entry of lock) map.set(entry.id, entry);
    return map;
  }, [lock]);

  return (
    <div className="stack">
      <div className="toolbar">
        <button className="button primary" onClick={() => void install()} disabled={blocked}>
          {copy.actions.installPack}
        </button>
        {issueTotal > 0 && (
          <button className="button ghost" onClick={() => void diagnose()} disabled={blocked}>
            {copy.actions.diagnose}
          </button>
        )}
        {issues && (
          <span className="muted">
            {issues.length === 0
              ? contentCopy.diagnoseClean
              : f(contentCopy.issues, { count: issues.length })}
          </span>
        )}
        {/* 跑着的时候装包会撞上被占用的文件：先说明，再让按钮自己灰着。 */}
        {running && <span className="muted">{detailCopy.stopFirst}</span>}
        {!running && fileBusy && <span className="muted">{detailCopy.busyWait}</span>}
      </div>
      <p className="install-note">{contentCopy.subtitle}</p>

      {issues && issues.length > 0 && (
        <ul className="findings">
          {issues.map((issue) => (
            <li key={`${issue.packId}:${issue.code}:${issue.path ?? ''}`}>
              <span className="mono">{issue.packId}</span>
              <span className="muted"> · {issue.message}</span>
            </li>
          ))}
        </ul>
      )}

      {packs === null &&
        (loadFailed ? (
          <div className="empty-inline">
            <div>{contentCopy.readFailed}</div>
            <button className="button ghost tiny" onClick={() => void load()}>
              {copy.actions.retry}
            </button>
          </div>
        ) : (
          <Loading />
        ))}

      {packs !== null && ordered.length === 0 && (
        <div className="empty-inline">
          <div>{contentCopy.empty}</div>
          <div className="muted">{contentCopy.hint}</div>
        </div>
      )}

      {ordered.length > 0 && (
        <ul className={ordered.length > 60 ? 'rows long' : 'rows'}>
          {ordered.map((pack, index) => (
            <li key={pack.manifest.id} className={pack.enabled ? 'row-item' : 'row-item is-off'}>
              <div className="row-main">
                <div className="row-title">
                  <span>{pack.manifest.name || pack.manifest.id}</span>
                  <span className="mono muted">{pack.manifest.version}</span>
                  {pack.issueCount > 0 && (
                    <span className="pill state-failed">
                      {f(contentCopy.issues, { count: pack.issueCount })}
                    </span>
                  )}
                </div>
                <div className="row-sub">
                  {/* 顺序就是覆盖先后：↑↓ 按了之后要看得见"现在是第几个"，否则是无反馈的挪动。 */}
                  <span>{f(contentCopy.order, { order: index + 1 })}</span>
                  <span>{pack.manifest.id}</span>
                  {lockById.get(pack.manifest.id) && (
                    <span className="pill">
                      {f(contentCopy.fromWorkshop, {
                        source: sourceNames[lockById.get(pack.manifest.id)!.sourceId] ??
                          lockById.get(pack.manifest.id)!.sourceId,
                      })}
                    </span>
                  )}
                  <span>
                    {f(contentCopy.files, { count: pack.fileCount })} ·{' '}
                    {formatBytes(pack.totalBytes)}
                  </span>
                  <span>{f(contentCopy.installedAt, { date: formatDate(pack.installedAt) })}</span>
                </div>
              </div>
              <div className="row-actions">
                <button
                  className="button tiny"
                  onClick={() => void move(index, -1)}
                  disabled={blocked || index === 0}
                  aria-label={copy.actions.moveUp}
                >
                  ↑
                </button>
                <button
                  className="button tiny"
                  onClick={() => void move(index, 1)}
                  disabled={blocked || index === ordered.length - 1}
                  aria-label={copy.actions.moveDown}
                >
                  ↓
                </button>
                <button
                  className="button tiny"
                  onClick={() => void toggle(pack)}
                  disabled={blocked}
                >
                  {pack.enabled ? copy.actions.disable : copy.actions.enable}
                </button>
                <button
                  className="button tiny danger"
                  onClick={() => void uninstall(pack)}
                  disabled={blocked}
                >
                  {copy.actions.uninstall}
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}

      {supportsKoujou(gameId) && (
        <div className="install-note moved-note">
          <span>{contentCopy.koujouMoved}</span>
          {onOpenLibrary && (
            <button type="button" className="button tiny ghost" onClick={onOpenLibrary}>
              {contentCopy.goLibrary}
            </button>
          )}
        </div>
      )}

      {plan && (
        <Modal
          wide
          label={f(contentCopy.planTitle, { name: plan.manifest.name || plan.manifest.id })}
          onClose={() => {
            if (!blocked) setPlan(null);
          }}
        >
          <h2>{f(contentCopy.planTitle, { name: plan.manifest.name || plan.manifest.id })}</h2>
          <div className="plan">
            <div>{f(contentCopy.planAdd, { count: plan.additions.length })}</div>
            <div>{f(contentCopy.planOverwrite, { count: plan.overwrites.length })}</div>
            {plan.merges.length > 0 && (
              <div>{f(contentCopy.planMerge, { count: plan.merges.length })}</div>
            )}
            {plan.conflicts.length > 0 && (
              <div className="bad">{f(contentCopy.planConflict, { count: plan.conflicts.length })}</div>
            )}
            {plan.missingRequirements.length > 0 && (
              <div className="bad">
                {f(contentCopy.planMissing, { list: plan.missingRequirements.join('、') })}
              </div>
            )}
          </div>

          {plan.conflicts.length > 0 && (
            <ul className="findings scroll">
              {plan.conflicts.slice(0, 40).map((conflict) => (
                <li key={`${conflict.rootId}/${conflict.path}`}>
                  <span className="mono">
                    {conflict.rootId}/{conflict.path}
                  </span>
                  <span className="muted">
                    {' '}
                    · {conflictKindText(conflict.kind)}
                    {conflict.existingPackId ? ` · ${conflict.existingPackId}` : ''}
                  </span>
                </li>
              ))}
              {plan.conflicts.length > 40 && (
                <li className="muted">
                  {f(detailCopy.findingsMore, {
                    shown: 40,
                    total: plan.conflicts.length,
                  })}
                </li>
              )}
            </ul>
          )}

          {plan.warnings.length > 0 && (
            <ul className="findings">
              {plan.warnings.map((warning) => (
                <li key={warning} className="muted">
                  {warning}
                </li>
              ))}
            </ul>
          )}

          <div className="row">
            {plan.conflicts.length > 0 ? (
              <>
                {/* 冲突时给两条路：跳过是默认（保住别人的文件），覆盖要明说。以前只有一颗
                    "覆盖冲突并安装"，等于替玩家做了最危险的那个决定。 */}
                <button
                  className="button primary"
                  onClick={() => void apply('skip')}
                  disabled={blocked || plan.missingRequirements.length > 0}
                >
                  {contentCopy.applySkip}
                </button>
                <button
                  className="button danger"
                  onClick={() => void apply('overwrite')}
                  disabled={blocked || plan.missingRequirements.length > 0}
                >
                  {contentCopy.applyOverwrite}
                </button>
              </>
            ) : (
              <button
                className="button primary"
                onClick={() => void apply('skip')}
                disabled={blocked || plan.missingRequirements.length > 0}
              >
                {contentCopy.apply}
              </button>
            )}
            <button
              className="button ghost"
              onClick={() => setPlan(null)}
              disabled={busy}
            >
              {copy.actions.cancel}
            </button>
          </div>
        </Modal>
      )}
      {ask.node}
    </div>
  );
}
