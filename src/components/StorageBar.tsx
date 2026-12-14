/**
 * 库页底部的数据目录条：当前根、占用、清理与迁移。
 *
 * 之所以放在这里而不是设置页：一个实例动辄几百 MB，玩家第一次觉得"盘怎么少了"
 * 时就该看见它在哪、能搬走。迁移用原生目录对话框，搬盘走后台任务，完成后宿主重启。
 */
import { useCallback, useEffect, useState } from 'react';

import { storage as storageApi } from '../api/client';
import type { StorageClean, StorageState } from '../api/types';
import { copy, f } from '../copy';
import { formatBytes } from '../lib/format';
import { refreshTasks, reportFrom, useAnyRunning, useStorageMigrating, useTasks } from '../store/launcher';
import { useAsk } from './Ask';

/** 明细先摊这么多条：清理一次通常只有几项，摊满一屏反而看不清总数。 */
const CLEAN_LIST_MAX = 12;

export default function StorageBar() {
  const [data, setData] = useState<StorageState | null>(null);
  const [busy, setBusy] = useState<'clean' | 'migrate' | null>(null);
  const [note, setNote] = useState<string | null>(null);
  /** 上一次清理的逐条回执：玩家要能核对"到底删了哪个目录"，而不是只有一个总字节数。 */
  const [cleaned, setCleaned] = useState<StorageClean | null>(null);
  /** 中断回滚横幅可被玩家手动收起；重新迁移或重启后复位。 */
  const [recoveryDismissed, setRecoveryDismissed] = useState(false);
  const ask = useAsk();
  const migrating = useStorageMigrating();
  const running = useAnyRunning();
  const { all } = useTasks();
  // 迁移是唯一会把整个数据目录搬走的动作：几百 MB 的搬运必须看得见百分比，
  // 否则「迁移中…」四个字会押着玩家等上几分钟而不知道它是否还活着。
  const migrateTask = all.find(
    (task) =>
      task.kind === 'storage-migrate' && (task.state === 'queued' || task.state === 'running'),
  );
  const migratePercent =
    migrateTask?.progress && migrateTask.progress.total > 0
      ? Math.min(99, Math.floor((migrateTask.progress.done / migrateTask.progress.total) * 100))
      : null;
  // 上次迁移中途被杀、本次启动已自动搬回原根：给一句结果 + 重新迁移的动作。
  const recovery =
    data?.recovery?.kind === 'rolledBack' && !recoveryDismissed ? data.recovery : null;

  useEffect(() => {
    let alive = true;
    void storageApi
      .state()
      .then((state) => {
        if (alive) setData(state);
      })
      .catch(() => undefined);
    return () => {
      alive = false;
    };
  }, []);

  const bytesOf = useCallback(
    (id: string) => data?.areas.find((area) => area.id === id)?.bytes ?? 0,
    [data],
  );

  const clean = async () => {
    if (!(await ask.confirm(copy.storage.cleanConfirm, { danger: true }))) return;
    setBusy('clean');
    setNote(null);
    setCleaned(null);
    try {
      const result = await storageApi.clean();
      setCleaned(result.entries.length > 0 ? result : null);
      setNote(
        result.entries.length > 0
          ? f(copy.storage.cleanDone, { size: formatBytes(result.bytes) })
          : copy.storage.cleanNone,
      );
      setData(await storageApi.state());
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  // 返回是否真正发起迁移：恢复横幅只在任务启动后收起，玩家在确认框取消时横幅必须保留。
  const migrate = async (): Promise<boolean> => {
    if (!(await ask.confirm(copy.storage.migrateConfirm))) return false;
    setBusy('migrate');
    setNote(null);
    try {
      const task = await storageApi.migrate();
      if (task) {
        setNote(copy.storage.migrateStarted);
        await refreshTasks();
        return true;
      }
      return false;
    } catch (raw) {
      reportFrom(raw);
      return false;
    } finally {
      setBusy(null);
    }
  };

  if (!data) return null;
  const risky = data.onSystemDrive || data.legacy;

  return (
    <footer className="storage-bar">
      <div className="storage-main">
        <span className="storage-label">{copy.storage.label}</span>
        <span className="storage-path" data-tip={data.dataRoot}>
          {data.dataRoot}
        </span>
        <span className="storage-size">{formatBytes(data.totalBytes)}</span>
        {data.onSystemDrive && <span className="storage-tag danger">{copy.storage.systemDrive}</span>}
        {data.legacy && <span className="storage-tag danger">{copy.storage.legacy}</span>}
        {!data.chosenByUser && <span className="storage-tag">{copy.storage.auto}</span>}
      </div>
      <div className="storage-actions">
        <button
          className={risky ? 'button' : 'button ghost'}
          onClick={() => void migrate()}
          disabled={busy !== null || migrating || running}
        >
          {busy === 'migrate' || migrating
            ? migratePercent !== null
              ? f(copy.storage.migratePercent, { percent: migratePercent })
              : copy.storage.migrating
            : data.chosenByUser
              ? copy.storage.migrate
              : copy.storage.change}
        </button>
        <button
          className="button ghost"
          onClick={() => void clean()}
          disabled={busy !== null || migrating}
        >
          {busy === 'clean' ? copy.storage.cleaning : copy.storage.clean}
        </button>
      </div>
      <div className="storage-breakdown">
        {f(copy.storage.breakdown, {
          instances: formatBytes(bytesOf('instances')),
          games: formatBytes(bytesOf('games')),
          other: formatBytes(bytesOf('other') + bytesOf('trash') + bytesOf('cache')),
        })}
        {note && (
          <span className="storage-note" role="status">
            {note}
          </span>
        )}
      </div>
      {recovery && (
        <div className="storage-recovery" role="status">
          <span className="storage-recovery-text">{copy.storage.recoveredRollback}</span>
          <span className="storage-recovery-actions">
            <button
              className="button primary"
              onClick={() => {
                void migrate().then((started) => {
                  if (started) setRecoveryDismissed(true);
                });
              }}
            >
              {copy.storage.recoveredRemigrate}
            </button>
            <button className="button ghost" onClick={() => setRecoveryDismissed(true)}>
              {copy.storage.recoveredDismiss}
            </button>
          </span>
        </div>
      )}
      {cleaned && (
        <details className="detail">
          <summary>{f(copy.storage.cleanEntries, { count: cleaned.entries.length })}</summary>
          <ul className="kv tight mono">
            {cleaned.entries.slice(0, CLEAN_LIST_MAX).map((entry) => (
              <li key={`${entry.kind}:${entry.name}`}>
                {entry.name} · {formatBytes(entry.bytes)}
              </li>
            ))}
            {cleaned.entries.length > CLEAN_LIST_MAX && (
              <li className="muted">
                {f(copy.storage.cleanMore, { count: cleaned.entries.length - CLEAN_LIST_MAX })}
              </li>
            )}
          </ul>
        </details>
      )}
      {running && <div className="storage-hint">{copy.storage.running}</div>}
      {!data.chosenByUser && !risky && !running && (
        <div className="storage-hint">{copy.storage.autoHint}</div>
      )}
      {ask.node}
    </footer>
  );
}
