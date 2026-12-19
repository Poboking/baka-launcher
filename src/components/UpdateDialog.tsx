/**
 * 更新面板：一件事一条主操作。
 *
 * 状态全部来自宿主（`useUpdateStore`）：下载中关面板再打开，进度仍在；
 * 下载 / 校验阶段只有「取消」，可下载阶段是「下载并安装 + 跳过此版本」，
 * 失败只有「继续下载 / 重试」。安装器接管进程后不再给假的重启按钮，
 * 只留一句收尾说明，窗口随安装器的实际生命周期收敛。
 *
 * 关闭方式与其它浮层一致：点背板、按 Esc；下载在后台继续，不随面板关闭而取消。
 */
import { useEffect, useState } from 'react';

import { copy, errorDetail, errorText, f } from '../copy';
import { useProgressChase } from '../effects/chase';
import {
  cancelUpdate,
  checkForUpdate,
  downloadUpdate,
  installUpdate,
  markUpdateSeen,
  normalizeUpdateError,
  refreshUpdateState,
  rollbackUpdate,
  skipUpdate,
  useUpdateStore,
} from '../lib/updater';
import type { UpdateError } from '../lib/updater';
import Modal from './Modal';

interface Props {
  onClose: () => void;
}

type DialogView =
  | { kind: 'checking' }
  | { kind: 'current' }
  | { kind: 'available'; version: string; notes?: string }
  | { kind: 'downloading'; percent?: number }
  | { kind: 'verifying' }
  | { kind: 'ready' }
  | { kind: 'installing' }
  | { kind: 'failed'; error: UpdateError | null; resume: boolean }
  | { kind: 'blocked'; error: UpdateError | null };

type RetryKind = 'download' | 'install' | 'rollback' | 'skip' | 'check';

export default function UpdateDialog({ onClose }: Props) {
  const { runtime, check, installing } = useUpdateStore();
  const [actionError, setActionError] = useState<UpdateError | null>(null);
  const [busy, setBusy] = useState(false);
  const [retryKind, setRetryKind] = useState<RetryKind>('check');
  const barRef = useProgressChase(runtime?.percent ?? null);

  const candidate = runtime?.version ?? check?.version ?? null;

  // 挂载先恢复宿主状态：有进行中 / 待装 / 失败状态就不重复检查，避免覆盖进度；
  // 否则按玩家手动打开处理，force 检查不受 24h 限频。
  useEffect(() => {
    let alive = true;
    void (async () => {
      const state = await refreshUpdateState();
      if (!alive) return;
      if (!state || state.phase === 'idle') {
        await checkForUpdate(true);
      }
    })();
    return () => {
      alive = false;
    };
  }, []);

  // 面板展示过的版本即视为已读：红点消失，出现更高版本才再亮。
  useEffect(() => {
    if (candidate) markUpdateSeen(candidate);
  }, [candidate]);

  const phase = runtime?.phase ?? 'idle';

  let view: DialogView;
  if (installing) {
    view = { kind: 'installing' };
  } else if (phase === 'downloading') {
    view = { kind: 'downloading', percent: runtime?.percent };
  } else if (phase === 'verifying') {
    view = { kind: 'verifying' };
  } else if (phase === 'failed') {
    view = { kind: 'failed', error: runtime?.error ?? actionError, resume: true };
  } else if (actionError) {
    // 任一用户动作（安装 / 回滚 / 下载）被拒：进失败面，重试按 retryKind 走原动作。
    // 不限定 phase：回滚主入口在 current 视图，限定 ready 会把回滚失败静默吞掉。
    view = { kind: 'failed', error: actionError, resume: false };
  } else if (phase === 'ready') {
    view = { kind: 'ready' };
  } else if (check?.phase === 'available' && check.version) {
    view = { kind: 'available', version: check.version, notes: check.notes };
  } else if (check?.phase === 'current') {
    view = { kind: 'current' };
  } else if (check?.phase === 'blocked') {
    view = { kind: 'blocked', error: check.error ?? actionError };
  } else {
    view = { kind: 'checking' };
  }

  const run = async (kind: RetryKind, action: () => Promise<unknown>) => {
    setBusy(true);
    setActionError(null);
    setRetryKind(kind);
    try {
      await action();
    } catch (raw) {
      setActionError(normalizeUpdateError(raw));
    } finally {
      setBusy(false);
    }
  };

  const runCheck = () => run('check', () => checkForUpdate(true));
  const startDownload = () => run('download', () => downloadUpdate());
  const install = () => run('install', () => installUpdate());
  const rollback = () => run('rollback', () => rollbackUpdate());

  const cancelDownload = async () => {
    setBusy(true);
    try {
      await cancelUpdate();
    } catch (raw) {
      setActionError(normalizeUpdateError(raw));
    } finally {
      setBusy(false);
    }
  };

  const skip = async () => {
    if (!candidate) return;
    setBusy(true);
    setRetryKind('skip');
    try {
      await skipUpdate(candidate);
      onClose();
    } catch (raw) {
      setActionError(normalizeUpdateError(raw));
      setBusy(false);
    }
  };

  const retry = () => {
    if (view.kind === 'failed' && view.resume) {
      void startDownload();
    } else if (retryKind === 'download') {
      void startDownload();
    } else if (retryKind === 'install') {
      void install();
    } else if (retryKind === 'rollback') {
      void rollback();
    } else if (retryKind === 'skip' && candidate) {
      void skip();
    } else {
      void runCheck();
    }
  };

  const headline = (error: UpdateError | null | undefined): string =>
    error?.code ? errorText(error.code) : copy.update.failed;

  const body = () => {
    switch (view.kind) {
      case 'checking':
        return <p className="update-line muted">{copy.update.checking}</p>;
      case 'current':
        return <p className="update-line">{copy.update.current}</p>;
      case 'available':
        return (
          <>
            <p className="update-line">
              {f(copy.update.available, { version: view.version })}
            </p>
            {view.notes && <pre className="update-notes">{view.notes}</pre>}
          </>
        );
      case 'downloading':
        return (
          <>
            <p className="update-line">
              {view.percent === undefined
                ? copy.update.downloadingUnknown
                : f(copy.update.downloading, { percent: view.percent })}
            </p>
            <span className="update-track" aria-hidden="true">
              <span className="update-bar" ref={barRef} />
            </span>
          </>
        );
      case 'verifying':
        return <p className="update-line">{copy.update.verifying}</p>;
      case 'ready':
        return <p className="update-line">{copy.update.ready}</p>;
      case 'installing':
        return <p className="update-line">{copy.update.installing}</p>;
      case 'failed':
      case 'blocked':
        return (
          <>
            <p className="update-line bad">{headline(view.error)}</p>
            {view.error && (
              <details className="detail update-detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(view.error)}</pre>
              </details>
            )}
          </>
        );
      default:
        return null;
    }
  };

  const footer = () => {
    if (view.kind === 'downloading' || view.kind === 'verifying') {
      return (
        <>
          <button className="button primary" onClick={() => void cancelDownload()} disabled={busy}>
            {copy.actions.cancel}
          </button>
          <button className="button ghost" onClick={onClose}>
            {copy.actions.close}
          </button>
        </>
      );
    }
    if (view.kind === 'available') {
      return (
        <>
          <button className="button primary" onClick={() => void startDownload()} disabled={busy}>
            {copy.update.install}
          </button>
          <button className="button ghost" onClick={() => void skip()} disabled={busy}>
            {copy.update.skip}
          </button>
        </>
      );
    }
    if (view.kind === 'ready') {
      return (
        <>
          <button className="button primary" onClick={() => void install()} disabled={busy}>
            {copy.update.installNow}
          </button>
          {runtime?.canRollback && (
            <button className="button ghost" onClick={() => void rollback()} disabled={busy}>
              {copy.update.rollback}
            </button>
          )}
          <button className="button ghost" onClick={onClose}>
            {copy.update.later}
          </button>
        </>
      );
    }
    if (view.kind === 'installing') {
      return (
        <button className="button ghost" onClick={onClose}>
          {copy.actions.close}
        </button>
      );
    }
    if (view.kind === 'failed' || view.kind === 'blocked') {
      return (
        <>
          <button className="button primary" onClick={retry} disabled={busy}>
            {view.kind === 'failed' && view.resume ? copy.update.resume : copy.actions.retry}
          </button>
          <button className="button ghost" onClick={onClose}>
            {copy.actions.close}
          </button>
        </>
      );
    }
    // checking / current：仅关闭；宿主支持回滚时给一个次级入口。
    return (
      <>
        {runtime?.canRollback && (
          <button className="button ghost" onClick={() => void rollback()} disabled={busy}>
            {copy.update.rollback}
          </button>
        )}
        <button className="button ghost" onClick={onClose}>
          {copy.actions.close}
        </button>
      </>
    );
  };

  return (
    <Modal variant="ask" className="update" label={copy.update.title} onClose={onClose}>
      <p className="update-title">{copy.update.title}</p>
      {body()}
      {/* 下载 / 校验中点了取消、面板被宿主的实时阶段盖住时，就地补一行错误，别让失败静默。 */}
      {actionError && view.kind !== 'failed' && view.kind !== 'blocked' && (
          <>
            <p className="update-line bad">{headline(actionError)}</p>
            <details className="detail update-detail">
              <summary>{copy.misc.details}</summary>
              <pre>{errorDetail(actionError)}</pre>
            </details>
          </>
        )}
      <div className="ask-actions">{footer()}</div>
    </Modal>
  );
}
