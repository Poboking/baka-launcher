/**
 * 库页底部的数据目录条：当前根、占用、清理与迁移。
 *
 * 之所以放在这里而不是设置页：一个实例动辄几百 MB，玩家第一次觉得"盘怎么少了"
 * 时就该看见它在哪、能搬走。迁移用原生目录对话框，搬完宿主自己重启。
 */
import { useCallback, useEffect, useState } from 'react';

import { storage as storageApi } from '../api/client';
import type { StorageState } from '../api/types';
import { copy, f } from '../copy';
import { formatBytes } from '../lib/format';
import { reportFrom } from '../store/launcher';
import { useAsk } from './Ask';

export default function StorageBar() {
  const [data, setData] = useState<StorageState | null>(null);
  const [busy, setBusy] = useState<'clean' | 'migrate' | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const ask = useAsk();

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
    if (!(await ask.confirm(copy.storage.cleanConfirm))) return;
    setBusy('clean');
    setNote(null);
    try {
      const result = await storageApi.clean();
      setNote(f(copy.storage.cleanDone, { size: formatBytes(result.bytes) }));
      setData(await storageApi.state());
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(null);
    }
  };

  const migrate = async () => {
    if (!(await ask.confirm(copy.storage.migrateConfirm))) return;
    setBusy('migrate');
    setNote(null);
    try {
      const result = await storageApi.migrate();
      if (result) setNote(f(copy.storage.migrateDone, { path: result.dataRoot }));
    } catch (raw) {
      reportFrom(raw);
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
        <span className="storage-path" title={data.dataRoot}>
          {data.dataRoot}
        </span>
        <span className="storage-size">{formatBytes(data.totalBytes)}</span>
        {data.onSystemDrive && <span className="storage-tag danger">{copy.storage.systemDrive}</span>}
        {data.legacy && <span className="storage-tag danger">{copy.storage.legacy}</span>}
      </div>
      <div className="storage-actions">
        <button
          className={risky ? 'button' : 'button ghost'}
          onClick={() => void migrate()}
          disabled={busy !== null}
        >
          {busy === 'migrate' ? copy.storage.migrating : copy.storage.migrate}
        </button>
        <button className="button ghost" onClick={() => void clean()} disabled={busy !== null}>
          {busy === 'clean' ? copy.storage.cleaning : copy.storage.clean}
        </button>
      </div>
      <div className="storage-breakdown">
        {f(copy.storage.breakdown, {
          instances: formatBytes(bytesOf('instances')),
          games: formatBytes(bytesOf('games')),
          other: formatBytes(bytesOf('other') + bytesOf('trash') + bytesOf('cache')),
        })}
        {note && <span className="storage-note">{note}</span>}
      </div>
      {ask.node}
    </footer>
  );
}
