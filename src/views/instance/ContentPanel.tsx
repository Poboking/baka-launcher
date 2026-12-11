/**
 * 内容包：列表 / 启停 / 排序 / 卸载 / 安装（先计划后落盘）/ 诊断。
 *
 * 冲突决议只在计划里出现；默认 `abort`，玩家点「覆盖冲突并安装」才给 `overwrite`/`replace`。
 */
import { useCallback, useEffect, useMemo, useState } from 'react';
import { content as contentApi, pick, workshop as shopApi } from '../../api/client';
import type {
  ContentIssue,
  ContentPlan,
  InstalledContent,
  WorkshopLockPackage,
} from '../../api/types';
import { useAsk } from '../../components/Ask';
import { copy, f } from '../../copy';
import { conflictKindText, contentCopy, detailCopy } from '../../copy/detail';
import { formatBytes, formatDate } from '../../lib/format';
import { refreshTasks, reportFrom } from '../../store/launcher';

export default function ContentPanel({
  instanceId,
  revision,
  running,
}: {
  instanceId: string;
  revision: string;
  running: boolean;
}) {
  const [packs, setPacks] = useState<InstalledContent[] | null>(null);
  const [lock, setLock] = useState<WorkshopLockPackage[]>([]);
  const [issues, setIssues] = useState<ContentIssue[] | null>(null);
  const [plan, setPlan] = useState<ContentPlan | null>(null);
  const [busy, setBusy] = useState(false);
  const ask = useAsk();
  // 锁里只留了源 id；玩家认得的是源名，取不到就退回 id。
  const [sourceNames, setSourceNames] = useState<Record<string, string>>({});

  const load = useCallback(async () => {
    try {
      const [list, locked] = await Promise.all([
        contentApi.list(instanceId),
        shopApi.lock(instanceId).catch(() => null),
      ]);
      setPacks(list);
      setIssues(null);
      setLock(locked?.packages ?? []);
    } catch (raw) {
      reportFrom(raw);
      setPacks([]);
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

  const install = async () => {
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

  const apply = async (overwrite: boolean) => {
    if (!plan) return;
    setBusy(true);
    try {
      const resolutions = overwrite
        ? plan.conflicts.map((conflict) => ({
            rootId: conflict.rootId,
            path: conflict.path,
            action:
              conflict.kind === 'other-pack' || conflict.existingPackId ? 'replace' : 'overwrite',
          }))
        : undefined;
      await contentApi.apply(plan.planId, resolutions);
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
    if (!packs) return;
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
    if (!(await ask.confirm(f(contentCopy.confirmUninstall, { name: pack.manifest.name }))))
      return;
    setBusy(true);
    try {
      await contentApi.uninstall(instanceId, pack.manifest.id, pack.ownedFiles);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const diagnose = async () => {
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
        <button className="button primary" onClick={() => void install()} disabled={busy || running}>
          {copy.actions.installPack}
        </button>
        {issueTotal > 0 && (
          <button className="button ghost" onClick={() => void diagnose()} disabled={busy}>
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
      </div>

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
                    {f(contentCopy.files, { count: pack.ownedFiles.length })} ·{' '}
                    {formatBytes(
                      pack.manifest.files.reduce((sum, file) => sum + file.size, 0),
                    )}
                  </span>
                  <span>{f(contentCopy.installedAt, { date: formatDate(pack.installedAt) })}</span>
                </div>
              </div>
              <div className="row-actions">
                <button
                  className="button tiny"
                  onClick={() => void move(index, -1)}
                  disabled={busy || index === 0}
                  aria-label={copy.actions.moveUp}
                >
                  ↑
                </button>
                <button
                  className="button tiny"
                  onClick={() => void move(index, 1)}
                  disabled={busy || index === ordered.length - 1}
                  aria-label={copy.actions.moveDown}
                >
                  ↓
                </button>
                <button
                  className="button tiny"
                  onClick={() => void toggle(pack)}
                  disabled={busy || running}
                >
                  {pack.enabled ? copy.actions.disable : copy.actions.enable}
                </button>
                <button
                  className="button tiny danger"
                  onClick={() => void uninstall(pack)}
                  disabled={busy || running}
                >
                  {copy.actions.uninstall}
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}

      {plan && (
        <div className="overlay" role="dialog" aria-modal="true">
          <div className="dialog wide">
            <h2>
              {f(contentCopy.planTitle, {
                name: plan.manifest.name || plan.manifest.id,
              })}
            </h2>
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
              <button
                className="button primary"
                onClick={() => void apply(plan.conflicts.length > 0)}
                disabled={busy}
              >
                {plan.conflicts.length > 0 ? contentCopy.applyOverwrite : contentCopy.apply}
              </button>
              <button className="button ghost" onClick={() => setPlan(null)}>
                {copy.actions.cancel}
              </button>
            </div>
          </div>
        </div>
      )}
      {ask.node}
    </div>
  );
}
