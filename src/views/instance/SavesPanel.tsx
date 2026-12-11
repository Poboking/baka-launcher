/**
 * 存档：当前条目 / 备份时间线 / 导入导出。
 *
 * 「恢复」永远先自动备份当前存档（宿主保证），所以这里只弹一句确认。
 */
import { useCallback, useEffect, useState } from 'react';
import { pick, saves as saveApi } from '../../api/client';
import type { SaveBackup, SaveImportPlan, SaveListing } from '../../api/types';
import { useAsk } from '../../components/Ask';
import { copy, f } from '../../copy';
import { backupReasonText, savesCopy } from '../../copy/detail';
import { formatBytes, formatDate } from '../../lib/format';
import { refreshTasks, reportFrom } from '../../store/launcher';

export default function SavesPanel({
  instanceId,
  revision,
  running,
}: {
  instanceId: string;
  revision: string;
  running: boolean;
}) {
  const [listing, setListing] = useState<SaveListing | null>(null);
  const [backups, setBackups] = useState<SaveBackup[] | null>(null);
  const [plan, setPlan] = useState<SaveImportPlan | null>(null);
  const [busy, setBusy] = useState(false);
  const ask = useAsk();

  const load = useCallback(async () => {
    try {
      const [nextListing, nextBackups] = await Promise.all([
        saveApi.list(instanceId),
        saveApi.backups(instanceId),
      ]);
      setListing(nextListing);
      setBackups(nextBackups);
    } catch (raw) {
      reportFrom(raw);
      setListing({ entries: [], roots: [], warnings: [], sourcePending: 0 });
      setBackups([]);
    }
  }, [instanceId]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  const backup = async () => {
    setBusy(true);
    try {
      await saveApi.backup(instanceId);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const restore = async (backupItem: SaveBackup) => {
    if (!(await ask.confirm(f(savesCopy.restoreConfirm, { label: backupItem.label })))) return;
    setBusy(true);
    try {
      await saveApi.restore(instanceId, backupItem.id);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const remove = async (backupItem: SaveBackup) => {
    if (!(await ask.confirm(f(savesCopy.deleteConfirm, { label: backupItem.label })))) return;
    setBusy(true);
    try {
      await saveApi.deleteBackup(instanceId, backupItem.id);
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const startImport = async () => {
    try {
      const archive = await pick.archive(copy.dialog.pickSaveArchiveTitle);
      if (!archive) return;
      setBusy(true);
      setPlan(await saveApi.planImport(instanceId, archive));
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const applyImport = async () => {
    if (!plan) return;
    setBusy(true);
    try {
      await saveApi.applyImport(plan.planId);
      setPlan(null);
      await refreshTasks();
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const exportAll = async () => {
    setBusy(true);
    try {
      await saveApi.export(instanceId);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const adoptSource = async () => {
    const count = listing?.sourcePending ?? 0;
    if (!(await ask.confirm(f(savesCopy.adoptConfirm, { count })))) return;
    setBusy(true);
    try {
      await saveApi.adoptSource(instanceId);
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const entries = listing?.entries ?? [];
  const totalBytes = entries.reduce((sum, entry) => sum + entry.bytes, 0);

  return (
    <div className="stack">
      <div className="toolbar">
        <button className="button primary" onClick={() => void backup()} disabled={busy || running}>
          {savesCopy.backupAll}
        </button>
        <button className="button ghost" onClick={() => void startImport()} disabled={busy || running}>
          {copy.actions.import}
        </button>
        <button className="button ghost" onClick={() => void exportAll()} disabled={busy}>
          {copy.actions.export}
        </button>
        {(listing?.sourcePending ?? 0) > 0 && (
          <button className="button ghost" onClick={() => void adoptSource()} disabled={busy || running}>
            {f(savesCopy.adoptSource, { count: listing?.sourcePending ?? 0 })}
          </button>
        )}
        <span className="muted">
          {f(savesCopy.entries, { count: entries.length })} · {formatBytes(totalBytes)}
        </span>
      </div>

      {listing && listing.warnings.length > 0 && (
        <ul className="findings">
          {listing.warnings.map((warning) => (
            <li key={warning} className="muted">
              {warning}
            </li>
          ))}
        </ul>
      )}

      {entries.length === 0 && <div className="empty-inline">{savesCopy.empty}</div>}

      {entries.length > 0 && (
        <ul className={entries.length > 60 ? 'rows long' : 'rows'}>
          {entries.slice(0, 200).map((entry) => (
            <li key={`${entry.rootId}/${entry.path}`} className="row-item">
              <div className="row-main">
                <div className="row-title">
                  <span>{entry.name}</span>
                </div>
                <div className="row-sub">
                  <span>{formatBytes(entry.bytes)}</span>
                  <span>{formatDate(new Date(entry.mtimeMs).toISOString())}</span>
                </div>
              </div>
            </li>
          ))}
          {entries.length > 200 && (
            <li className="row-item">
              <div className="row-sub">
                <span>
                  {f(savesCopy.filesMore, { shown: 200, total: entries.length })}
                </span>
              </div>
            </li>
          )}
        </ul>
      )}

      <h3 className="section-title">
        {savesCopy.backups}
        {backups !== null && backups.length > 0 && (
          <span className="muted">
            {f(savesCopy.backupsSummary, {
              count: backups.length,
              size: formatBytes(backups.reduce((sum, item) => sum + item.bytes, 0)),
            })}
          </span>
        )}
      </h3>

      {backups !== null && backups.length === 0 && (
        <div className="empty-inline">{savesCopy.noBackups}</div>
      )}

      {backups !== null && backups.length > 0 && (
        <ul className={backups.length > 60 ? 'rows long' : 'rows'}>
          {backups.map((backupItem) => (
            <li key={backupItem.id} className="row-item">
              <div className="row-main">
                <div className="row-title">
                  <span>{backupItem.label || backupItem.id}</span>
                  <span className="muted">{backupReasonText(backupItem.reason)}</span>
                </div>
                <div className="row-sub">
                  <span>{formatDate(backupItem.createdAt)}</span>
                  <span>
                    {f(savesCopy.entries, { count: backupItem.entryCount })} ·{' '}
                    {formatBytes(backupItem.bytes)}
                  </span>
                </div>
              </div>
              <div className="row-actions">
                <button
                  className="button tiny"
                  onClick={() => void restore(backupItem)}
                  disabled={busy || running}
                >
                  {copy.actions.restore}
                </button>
                <button
                  className="button tiny danger"
                  onClick={() => void remove(backupItem)}
                  disabled={busy}
                >
                  {copy.actions.delete}
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}

      {plan && (
        <div className="overlay" role="dialog" aria-modal="true">
          <div className="dialog">
            <h2>{savesCopy.importTitle}</h2>
            <div className="plan">
              <div>
                {f(savesCopy.importPlan, {
                  count: plan.entryCount,
                  size: formatBytes(plan.totalBytes),
                })}
              </div>
              {plan.overwrites.length > 0 && (
                <div className="bad">
                  {f(savesCopy.importOverwrite, { count: plan.overwrites.length })}
                </div>
              )}
            </div>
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
              <button className="button primary" onClick={() => void applyImport()} disabled={busy}>
                {copy.actions.import}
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
