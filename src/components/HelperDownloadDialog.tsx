/**
 * 来源助手下载框：用到助手时才弹（唯一入口 `ensureHelpers()`）。
 *
 * 「后台下载」= 直接关掉/点「后台下载」：下载线程在引擎里，不随这张框卸载而取消；
 * 下次 `ensureHelpers()` 会重新打开这张框并接着显示实时进度。
 */
import { useEffect } from 'react';

import { copy, errorDetail, errorHeadline, f } from '../copy';
import { useProgressChase } from '../effects/chase';
import {
  closeHelperDialog,
  ensureHelpers,
  refreshHelperDownloads,
  useHelperDownloads,
} from '../lib/helperDownload';
import type { HelperDownload } from '../api/types';
import Modal from './Modal';

function helperName(id: string): string {
  const labels = copy.netdisk.helpers as Record<string, string>;
  return labels[id] ?? id;
}

function percentOf(item: HelperDownload): number | null {
  if (item.total <= 0) return null;
  return Math.max(0, Math.min(100, Math.round((item.done / item.total) * 100)));
}

function HelperRow({ item }: { item: HelperDownload }) {
  const percent = item.state === 'downloading' ? percentOf(item) : null;
  const barRef = useProgressChase(percent);

  let status: string;
  if (item.state === 'done') {
    status = copy.helperDownload.ready;
  } else if (item.state === 'failed') {
    status = item.error?.code
      ? errorHeadline(item.error)
      : copy.helperDownload.failed;
  } else if (item.state === 'downloading') {
    status = percent === null
      ? copy.helperDownload.connecting
      : f(copy.helperDownload.downloading, { percent });
  } else if (item.state === 'cancelled') {
    status = copy.helperDownload.cancelled;
  } else {
    status = copy.helperDownload.waiting;
  }

  return (
    <li className="helper-row">
      <div className="helper-row-head">
        <span className="helper-row-name">{helperName(item.id)}</span>
        <span className={item.state === 'failed' ? 'helper-row-state bad' : 'helper-row-state'}>
          {status}
        </span>
      </div>
      {item.state === 'downloading' && (
        <span className="update-track helper-row-track" aria-hidden="true">
          <span className="update-bar" ref={barRef} />
        </span>
      )}
      {item.state === 'failed' && item.error && (
        <details className="detail helper-row-detail">
          <summary>{copy.misc.details}</summary>
          <pre>{errorDetail(item.error)}</pre>
        </details>
      )}
    </li>
  );
}

export default function HelperDownloadDialog() {
  const { open, items } = useHelperDownloads();

  // 打开时对一次宿主快照：事件负责增量，命令负责补齐（比如重开设置页前就在跑的下载）。
  useEffect(() => {
    if (!open) return;
    void refreshHelperDownloads().catch(() => {});
  }, [open]);

  if (!open) return null;

  const downloading = items.some((item) => item.state === 'downloading');
  const needsRetry = items.some((item) => item.state === 'failed' || item.state === 'cancelled');
  const allDone = items.length > 0 && items.every((item) => item.state === 'done');

  const footer = () => {
    if (allDone) {
      return (
        <button type="button" className="button primary" onClick={closeHelperDialog}>
          {copy.helperDownload.done}
        </button>
      );
    }
    if (needsRetry && !downloading) {
      return (
        <>
          <button type="button" className="button primary" onClick={() => void ensureHelpers()}>
            {copy.helperDownload.retry}
          </button>
          <button type="button" className="button ghost" onClick={closeHelperDialog}>
            {copy.actions.close}
          </button>
        </>
      );
    }
    return (
      <button type="button" className="button ghost" onClick={closeHelperDialog}>
        {copy.helperDownload.background}
      </button>
    );
  };

  return (
    <Modal
      variant="ask"
      className="helper-download"
      label={copy.helperDownload.title}
      onClose={closeHelperDialog}
    >
      <p className="update-title">{copy.helperDownload.title}</p>
      <p className="update-line muted">{copy.helperDownload.hint}</p>
      <ul className="helper-list">
        {items.map((item) => (
          <HelperRow key={item.id} item={item} />
        ))}
      </ul>
      {downloading && <p className="helper-download-note muted">{copy.helperDownload.backgroundHint}</p>}
      <div className="ask-actions">{footer()}</div>
    </Modal>
  );
}