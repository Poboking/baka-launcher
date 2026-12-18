/**
 * 存档：当前条目 / 备份时间线 / 导入导出。
 *
 * 「恢复」永远先自动备份当前存档（宿主保证），所以这里只弹一句确认。
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { library as libraryApi, pick, saves as saveApi } from '../../api/client';
import type { SaveBackup, SaveImportPlan, SaveListing } from '../../api/types';
import { useAsk } from '../../components/Ask';
import Loading from '../../components/Loading';
import Modal from '../../components/Modal';
import { copy, f } from '../../copy';
import { backupReasonText, detailCopy, savesCopy } from '../../copy/detail';
import { formatBytes, formatDate, formatMtime } from '../../lib/format';
import { notify, refreshTasks, reportFrom } from '../../store/launcher';

export default function SavesPanel({
  instanceId,
  revision,
  running,
  canReveal,
}: {
  instanceId: string;
  revision: string;
  running: boolean;
  canReveal: boolean;
}) {
  const [listing, setListing] = useState<SaveListing | null>(null);
  const [listingFailed, setListingFailed] = useState(false);
  const [backups, setBackups] = useState<SaveBackup[] | null>(null);
  const [backupsFailed, setBackupsFailed] = useState(false);
  const [plan, setPlan] = useState<SaveImportPlan | null>(null);
  const [busy, setBusy] = useState(false);
  const loadSeq = useRef(0);
  const ask = useAsk();

  const load = useCallback(async () => {
    const seq = ++loadSeq.current;
    // 两半分开算：备份读失败不该把"当前存档"一起改写成"没有存档"——那是在撒谎。
    const [listingResult, backupsResult] = await Promise.allSettled([
      saveApi.list(instanceId),
      saveApi.backups(instanceId),
    ]);
    if (seq !== loadSeq.current) return;
    if (listingResult.status === 'fulfilled') {
      setListing(listingResult.value);
      setListingFailed(false);
    } else {
      // 不弹错误条：这一页自己就写着「存档读不出来」并给着重试，
      // 右下角再飘一张同样的失败卡，等于同一件事报两遍。
      setListing(null);
      setListingFailed(true);
    }
    if (backupsResult.status === 'fulfilled') {
      setBackups(backupsResult.value);
      setBackupsFailed(false);
    } else {
      setBackups(null);
      setBackupsFailed(true);
    }
  }, [instanceId]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  const backup = async () => {
    if (busy || running) return;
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
    if (busy || running) return;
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
    if (
      !(await ask.confirm(f(savesCopy.deleteConfirm, { label: backupItem.label }), {
        danger: true,
      }))
    )
      return;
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
    if (busy || running) return;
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
    if (!plan || busy || running) return;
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
    // 游戏写档途中导出会得到半截存档：与备份/恢复一样只在停止时允许。
    if (busy || running) return;
    setBusy(true);
    try {
      // 导出成功 = 磁盘上多了一个文件。不把路径说出来，玩家点完只有"什么都没发生"。
      const path = await saveApi.export(instanceId);
      if (path) notify('ok', f(savesCopy.exported, { path }));
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const openBackups = async () => {
    try {
      await libraryApi.openFolder(instanceId, 'backups');
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const adoptSource = async () => {
    if (busy || running) return;
    const count = listing?.sourcePending ?? 0;
    if (!(await ask.confirm(f(savesCopy.adoptConfirm, { count })))) return;
    setBusy(true);
    try {
      const result = await saveApi.adoptSource(instanceId);
      // 静默完成等于没反馈：告诉玩家实际取回了几份（跳过的是内容已一致的）。
      if (result.adopted > 0) notify('ok', f(savesCopy.adopted, { count: result.adopted }));
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const entries = listing?.entries ?? [];
  // 工具栏汇总用后端分页前的 totalBytes；当前页条目只用于渲染列表。
  const totalBytes =
    listing?.totalBytes ?? entries.reduce((sum, entry) => sum + entry.bytes, 0);
  return (
    <div className="stack">
      {listing === null ? (
        listingFailed ? (
          // 读失败 ≠ 没有存档。前者要给重试，后者才配一句「没有存档」。
          <div className="empty-inline">
            <div>{savesCopy.readFailed}</div>
            <button className="button ghost tiny" onClick={() => void load()}>
              {copy.actions.retry}
            </button>
          </div>
        ) : (
          <Loading />
        )
      ) : (
        <>
      <div className="toolbar">
        <button
          className="button primary"
          onClick={() => void backup()}
          disabled={busy || running || entries.length === 0}
        >
          {savesCopy.backupAll}
        </button>
        <button className="button ghost" onClick={() => void startImport()} disabled={busy || running}>
          {copy.actions.import}
        </button>
        <button
          className="button ghost"
          onClick={() => void exportAll()}
          disabled={busy || running || entries.length === 0}
        >
          {copy.actions.export}
        </button>
        {(listing.sourcePending ?? 0) > 0 && (
          <button className="button ghost" onClick={() => void adoptSource()} disabled={busy || running}>
            {f(savesCopy.adoptSource, { count: listing.sourcePending })}
          </button>
        )}
        {canReveal && (
          <button className="button ghost" onClick={() => void openBackups()} disabled={busy}>
            {copy.actions.openBackups}
          </button>
        )}
        <span className="muted">
          {f(savesCopy.entries, { count: listing.total ?? entries.length })} ·{' '}
          {formatBytes(totalBytes)}
        </span>
        {running && <span className="muted">{detailCopy.stopFirst}</span>}
      </div>

      {listing.warnings.length > 0 && (
        <ul className="findings">
          {listing.warnings.map((warning, index) => (
            <li key={`${index}:${warning}`} className="muted">
              {warning}
            </li>
          ))}
        </ul>
      )}

      {entries.length === 0 && <div className="empty-inline">{savesCopy.empty}</div>}

      {entries.length > 0 && (
        <ul className={entries.length > 60 ? 'rows long' : 'rows'}>
          {entries.map((entry) => (
            <li key={`${entry.rootId}/${entry.path}`} className="row-item">
              <div className="row-main">
                <div className="row-title">
                  <span>{entry.name}</span>
                </div>
                <div className="row-sub">
                  <span>{formatBytes(entry.bytes)}</span>
                  <span>{formatMtime(entry.mtimeMs)}</span>
                </div>
              </div>
            </li>
          ))}
          {listing.hasMore && (
            <li className="row-item">
              <div className="row-sub">
                <span>
                  {f(savesCopy.filesMore, { shown: entries.length, total: listing.total })}
                </span>
              </div>
            </li>
          )}
        </ul>
      )}
        </>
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

      {backupsFailed ? (
        <div className="empty-inline">
          <span>{savesCopy.backupsFailed}</span>
          <button className="button tiny" onClick={() => void load()} disabled={busy}>
            {copy.actions.retry}
          </button>
        </div>
      ) : (
        backups !== null &&
        backups.length === 0 && <div className="empty-inline">{savesCopy.noBackups}</div>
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
        <Modal
          label={savesCopy.importTitle}
          onClose={() => {
            if (!busy) setPlan(null);
          }}
        >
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
            <button className="button primary" onClick={() => void applyImport()} disabled={busy || running}>
              {copy.actions.import}
            </button>
            <button className="button ghost" onClick={() => setPlan(null)} disabled={busy}>
              {copy.actions.cancel}
            </button>
          </div>
        </Modal>
      )}
      {ask.node}
    </div>
  );
}
