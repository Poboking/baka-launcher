/**
 * 更新面板：一件事一条主操作 —— 有新版就「下载并安装」，装完就「重启」。
 * 关闭方式与其它浮层一致：点背板、按 Esc。
 */
import { useEffect, useState } from 'react';

import { copy, f } from '../copy';
import { useProgressChase } from '../effects/chase';
import { checkForUpdate, downloadUpdate, restartForUpdate } from '../lib/updater';
import type { UpdateInfo, UpdateOutcome } from '../lib/updater';

interface Props {
  onClose: () => void;
  /** 静默检查已经找到的版本：直接用，不再多打一次网络请求。 */
  initial?: UpdateInfo | null;
}

export default function UpdateDialog({ onClose, initial }: Props) {
  const [state, setState] = useState<UpdateOutcome>(() =>
    initial ? { phase: 'available', info: initial } : { phase: 'checking' },
  );
  const [busy, setBusy] = useState(false);
  // 下载进度：宿主只给整百分比，条还要自己追过去（口径同任务中心）。
  const barRef = useProgressChase(state.percent ?? null);

  useEffect(() => {
    if (initial) return;
    let alive = true;
    void (async () => {
      try {
        const outcome = await checkForUpdate();
        if (alive) setState(outcome);
      } catch (raw) {
        if (alive) {
          setState({ phase: 'failed', message: raw instanceof Error ? raw.message : String(raw) });
        }
      }
    })();
    return () => {
      alive = false;
    };
  }, [initial]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  const install = async () => {
    setBusy(true);
    setState({ phase: 'downloading', percent: 0, info: state.info });
    try {
      const outcome = await downloadUpdate((percent) =>
        setState((current) =>
          current.phase === 'downloading' ? { ...current, percent } : current,
        ),
      );
      setState((current) => ({ ...outcome, info: current.info }));
    } catch (raw) {
      setState({
        phase: 'failed',
        info: state.info,
        message: raw instanceof Error ? raw.message : String(raw),
      });
    } finally {
      setBusy(false);
    }
  };

  const body = () => {
    switch (state.phase) {
      case 'checking':
        return <p className="update-line muted">{copy.update.checking}</p>;
      case 'current':
        return <p className="update-line">{copy.update.current}</p>;
      case 'available':
        return (
          <>
            <p className="update-line">
              {f(copy.update.available, { version: state.info?.version ?? '' })}
            </p>
            {state.info?.notes && (
              <pre className="update-notes">{state.info.notes}</pre>
            )}
          </>
        );
      case 'downloading':
        return (
          <>
            <p className="update-line">
              {state.percent === undefined
                ? copy.update.downloadingUnknown
                : f(copy.update.downloading, { percent: state.percent })}
            </p>
            <span className="update-track" aria-hidden="true">
              <span className="update-bar" ref={barRef} />
            </span>
          </>
        );
      case 'ready':
        return <p className="update-line">{copy.update.ready}</p>;
      case 'failed':
        return (
          <>
            <p className="update-line bad">{copy.update.failed}</p>
            {state.message && <pre className="update-notes">{state.message}</pre>}
          </>
        );
      default:
        return null;
    }
  };

  const action = () => {
    if (state.phase === 'available') {
      return (
        <button className="button primary" onClick={() => void install()} disabled={busy}>
          {copy.update.install}
        </button>
      );
    }
    if (state.phase === 'ready') {
      return (
        <button className="button primary" onClick={() => void restartForUpdate()}>
          {copy.update.restart}
        </button>
      );
    }
    return null;
  };

  return (
    <div className="ask-backdrop" onClick={onClose}>
      <div
        className="ask update"
        role="dialog"
        aria-modal="true"
        onClick={(event) => event.stopPropagation()}
      >
        <p className="update-title">{copy.update.title}</p>
        {body()}
        <div className="ask-actions">
          <button className="button ghost" onClick={onClose}>
            {state.phase === 'available' || state.phase === 'ready'
              ? copy.update.later
              : copy.dialog.cancel}
          </button>
          {action()}
        </div>
      </div>
    </div>
  );
}
