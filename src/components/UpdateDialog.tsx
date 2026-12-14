/**
 * 更新面板：一件事一条主操作 —— 有新版就「下载并安装」，装完就「重启」。
 * 关闭方式与其它浮层一致：点背板、按 Esc。
 */
import { useEffect, useState } from 'react';

import { copy, f } from '../copy';
import { useProgressChase } from '../effects/chase';
import { checkForUpdate, downloadUpdate, restartForUpdate } from '../lib/updater';
import type { UpdateInfo, UpdateOutcome } from '../lib/updater';
import Modal from './Modal';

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

  // Esc 与点背板由 Modal 统一处理；这一层只负责"检查/下载"。
  const check = async () => {
    setState({ phase: 'checking' });
    try {
      setState(await checkForUpdate());
    } catch (raw) {
      setState({ phase: 'failed', message: raw instanceof Error ? raw.message : String(raw) });
    }
  };

  useEffect(() => {
    if (!initial) void check();
    // 只在挂载时自动查一次；重查走面板里的「重试」。
  }, []);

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
    if (state.phase === 'failed') {
      // 下载失败的 `info` 还在：重试即重下；检查失败的重新查一遍。
      return (
        <button
          className="button primary"
          onClick={() => void (state.info ? install() : check())}
          disabled={busy}
        >
          {copy.actions.retry}
        </button>
      );
    }
    if (state.phase === 'available') {
      return (
        <button className="button primary" onClick={() => void install()} disabled={busy}>
          {copy.update.install}
        </button>
      );
    }
    if (state.phase === 'ready') {
      return (
        <button
          className="button primary"
          onClick={() => {
            // 安装器已经接管进程时 relaunch 会失败（正常路径）；不接住就是一条
            // unhandled rejection 落在控制台，看起来像崩了一次。
            void restartForUpdate().catch(() => undefined);
          }}
        >
          {copy.update.restart}
        </button>
      );
    }
    return null;
  };

  return (
    <Modal variant="ask" className="update" label={copy.update.title} onClose={onClose}>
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
    </Modal>
  );
}
