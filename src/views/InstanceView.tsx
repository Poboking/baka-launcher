/**
 * 实例详情：一个实例一个舞台，四区（概览 / 内容包 / 存档 / 日志）平铺。
 *
 * 只认 `instanceId`；所有动作回宿主命令，前端不拼路径。
 */
import { useCallback, useEffect, useState } from 'react';
import { library as libraryApi, process as processApi, tasks as taskApi } from '../api/client';
import type { BaseVersion, DiskUsage, Inspection, VerifyResult } from '../api/types';
import { useAsk } from '../components/Ask';
import Loading from '../components/Loading';
import { copy, exitReasonText, f, stateText } from '../copy';
import { detailCopy, isolationText, overlayModeText } from '../copy/detail';
import { formatBytes, formatDate, shortHash } from '../lib/format';
import { usePlatformCaps } from '../lib/caps';
import {
  refreshLibrary,
  refreshProcesses,
  refreshTasks,
  reportFrom,
  useLibrary,
  useProcess,
  useTasks,
} from '../store/launcher';
import ContentPanel from './instance/ContentPanel';
import LogsPanel from './instance/LogsPanel';
import SavesPanel from './instance/SavesPanel';

type Tab = 'overview' | 'content' | 'saves' | 'logs';

const TABS: Tab[] = ['overview', 'content', 'saves', 'logs'];

export default function InstanceView({
  instanceId,
  onBack,
}: {
  instanceId: string;
  onBack: () => void;
}) {
  const { items, loaded } = useLibrary();
  // 平台能力位：只用来决定入口出不出现，不参与任何业务判断。
  const caps = usePlatformCaps();
  const item = items.find((entry) => entry.id === instanceId);
  const status = useProcess(instanceId);
  const { all } = useTasks();

  const [tab, setTab] = useState<Tab>('overview');
  const [inspection, setInspection] = useState<Inspection | null>(null);
  const [verify, setVerify] = useState<VerifyResult | null>(null);
  const [verifyBusy, setVerifyBusy] = useState<'quick' | 'deep' | null>(null);
  const [verifyMs, setVerifyMs] = useState<number | null>(null);
  const [bases, setBases] = useState<BaseVersion[] | null>(null);
  const [usage, setUsage] = useState<DiskUsage | null>(null);
  const [busy, setBusy] = useState(false);
  /** 哪个长操作在跑：按钮上要写清楚，别让界面看起来像卡死。 */
  const [pending, setPending] = useState<'restore' | 'duplicate' | null>(null);
  const ask = useAsk();

  // 面板重取的信号：任务结束（任务中心是唯一进度源）+ 实例清单被改。
  // 只用任务不行——启停不是任务，退出后存档/日志变了却不重取，玩家看到的是启动前的读数。
  const revision = `${item?.updatedAt ?? ''}|${all.find((task) => task.instanceId === instanceId)?.endedAt ?? ''}`;
  const state = status?.state ?? item?.state ?? 'idle';
  const running = state === 'running' || state === 'starting' || state === 'stopping';

  const load = useCallback(async () => {
    try {
      setInspection(await libraryApi.get(instanceId));
    } catch (raw) {
      reportFrom(raw);
    }
  }, [instanceId]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  // 占用单独取：它要遍历实例目录，不该把详情页首帧一起拖住。
  useEffect(() => {
    let alive = true;
    setUsage(null);
    void libraryApi
      .usage(instanceId)
      .then((value) => {
        if (alive) setUsage(value);
      })
      .catch(() => {
        if (alive) setUsage(null);
      });
    return () => {
      alive = false;
    };
  }, [instanceId, revision]);

  // 换实例就把上一台的校验结论摘掉：那是别人的文件。
  useEffect(() => {
    setVerify(null);
    setVerifyMs(null);
  }, [instanceId]);

  const toggle = async () => {
    setBusy(true);
    try {
      if (running) await processApi.stop(instanceId);
      else await processApi.start(instanceId);
      await Promise.all([refreshProcesses(), refreshLibrary(), refreshTasks()]);
      await load();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const runVerify = async (deep: boolean) => {
    setBusy(true);
    setVerifyBusy(deep ? 'deep' : 'quick');
    const startedAt = performance.now();
    try {
      setVerify(await libraryApi.verify(instanceId, deep));
      setVerifyMs(performance.now() - startedAt);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setVerifyBusy(null);
    }
  };

  const openFolder = async (which: 'game' | 'logs' | 'backups') => {
    try {
      await libraryApi.openFolder(instanceId, which);
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const openBases = async () => {
    setBusy(true);
    try {
      setBases(await libraryApi.bases(instanceId));
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const switchBase = async (baseId: string) => {
    setBases(null);
    try {
      await libraryApi.switchBase(instanceId, baseId);
      await refreshTasks();
    } catch (raw) {
      reportFrom(raw);
    }
  };

  const restore = async () => {
    if (!(await ask.confirm(copy.confirm.restore))) return;
    setBusy(true);
    setPending('restore');
    try {
      const points = await libraryApi.restorePoints(instanceId);
      if (points.length === 0) {
        reportFrom({ message: copy.errors.noRestorePoint });
        return;
      }
      await libraryApi.restoreLast(instanceId);
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setPending(null);
    }
  };

  const duplicate = async () => {
    setBusy(true);
    setPending('duplicate');
    try {
      await libraryApi.duplicate(instanceId);
      await Promise.all([refreshLibrary(), refreshTasks()]);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
      setPending(null);
    }
  };

  const rename = async () => {
    if (!item) return;
    const next = await ask.prompt(detailCopy.renamePrompt, item.name);
    if (next === null) return;
    const name = next.trim();
    if (!name || name === item.name) return;
    setBusy(true);
    try {
      await libraryApi.update(instanceId, { name });
      await refreshLibrary();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  // 上次准备被打断的实例：唯一出路是按基座重建。重建会丢手工塞进 overlay 的文件，
  // 所以先问一句，再交给任务中心（可能要搬一两万个文件）。
  const repair = async () => {
    if (!item) return;
    if (!(await ask.confirm(f(detailCopy.repairConfirm, { name: item.name })))) return;
    setBusy(true);
    try {
      await libraryApi.repair(instanceId);
      await refreshTasks();
      await refreshLibrary();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    if (!item) return;
    if (!(await ask.confirm(f(detailCopy.removeConfirm, { name: item.name })))) return;
    setBusy(true);
    try {
      const active = all.find(
        (task) =>
          task.instanceId === instanceId &&
          (task.state === 'queued' || task.state === 'running'),
      );
      if (active) await taskApi.cancel(active.id);
      await libraryApi.remove(instanceId, true);
      await refreshLibrary();
      onBack();
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setBusy(false);
    }
  };

  if (!item) {
    return (
      <div className="view">
        <header className="view-head">
          <button className="button ghost" onClick={onBack}>
            {copy.actions.back}
          </button>
        </header>
        {loaded ? (
          <div className="empty-inline">{copy.errors.LAUNCHER_INSTANCE_NOT_FOUND}</div>
        ) : (
          <Loading variant="detail" />
        )}
      </div>
    );
  }

  return (
    <div className="view">
      <header className="detail-head">
        <button className="button ghost icon" onClick={onBack} aria-label={copy.actions.back}>
          ←
        </button>
        <div className="detail-title">
          <h1>
            {item.name}
            <button
              className="button ghost tiny name-edit"
              onClick={() => void rename()}
              disabled={busy}
              aria-label={detailCopy.rename}
              title={detailCopy.rename}
            >
              ✎
            </button>
          </h1>
          <span className="detail-sub">{item.executable.relativePath}</span>
        </div>
        <span className={`pill state-${state}`}>{stateText(state)}</span>
        {item.state === 'incomplete' && !running ? (
          <button className="button primary launch" onClick={() => void repair()} disabled={busy}>
            {busy ? detailCopy.repairing : detailCopy.repair}
          </button>
        ) : (
          <button
            className={running ? 'button' : 'button primary launch'}
            onClick={() => void toggle()}
            disabled={busy || (item.state !== 'ready' && !running)}
          >
            {running ? copy.actions.stop : copy.actions.start}
          </button>
        )}
      </header>

      <nav className="tabs" role="tablist">
        {TABS.map((entry) => (
          <button
            key={entry}
            role="tab"
            aria-selected={tab === entry}
            className={tab === entry ? 'tab is-active' : 'tab'}
            onClick={() => setTab(entry)}
          >
            {detailCopy.tabs[entry]}
          </button>
        ))}
      </nav>

      <div className="tab-body">
        {tab === 'overview' && (
          <div className="stack">
            {item.state === 'incomplete' && (
              <ul className="warns">
                <li>{detailCopy.incompleteHint}</li>
              </ul>
            )}

            {inspection && inspection.warnings.length > 0 && (
              <ul className="warns">
                {inspection.warnings.map((warning) => (
                  <li key={warning}>{warning}</li>
                ))}
              </ul>
            )}

            <dl className="kv">
              <dt>{detailCopy.section.state}</dt>
              <dd>
                {isolationText(item.isolation)} · {overlayModeText(item.overlayMode)}
                {item.baseId ? ` · ${shortHash(item.baseId, 8)}` : ''}
              </dd>

              <dt>{detailCopy.section.paths}</dt>
              <dd>
                {caps.revealInFolder ? (
                  <button className="link" onClick={() => void openFolder('game')}>
                    {inspection?.paths.gameRoot ?? item.gameRoot}
                  </button>
                ) : (
                  <span className="mono">{inspection?.paths.gameRoot ?? item.gameRoot}</span>
                )}
              </dd>

              <dt>{detailCopy.section.executable}</dt>
              <dd>
                {item.executable.relativePath}
                {inspection?.executable.sha256 ? (
                  <span className="mono"> · {shortHash(inspection.executable.sha256, 12)}</span>
                ) : null}
              </dd>

              <dt>{detailCopy.section.runtime}</dt>
              <dd>
                {item.runtime
                  ? inspection?.runtime.capabilities
                    ? `${detailCopy.runtimeEmuera} · ${item.runtime.id}`
                    : detailCopy.runtimeBundled
                  : detailCopy.runtimeDirect}
              </dd>

              <dt>{detailCopy.section.disk}</dt>
              <dd title={detailCopy.section.diskHint}>
                {usage ? formatBytes(usage.bytes) : '—'}
                <span className="mono"> · {f(copy.library.launchCount, { count: item.launchCount })}</span>
              </dd>

              <dt>{detailCopy.section.lastExit}</dt>
              <dd>
                {item.lastExit
                  ? `${exitReasonText(item.lastExit.reason)} · ${formatDate(item.lastExit.endedAt)}`
                  : '—'}
              </dd>

              <dt>{copy.actions.verify}</dt>
              <dd>
                {verify ? (
                  verify.ok ? (
                    <>
                      <span className="ok">{detailCopy.verifyOk}</span>
                      {verifyMs !== null && (
                        <span className="muted"> · {(verifyMs / 1000).toFixed(1)} s</span>
                      )}
                    </>
                  ) : (
                    <span className="bad">
                      {f(detailCopy.verifyBad, { count: verify.findings.length })}
                    </span>
                  )
                ) : (
                  '—'
                )}
              </dd>
            </dl>

            {verify && verify.findings.length > 0 && (
              <ul className="findings">
                {verify.findings.slice(0, 20).map((finding) => (
                  <li key={`${finding.kind}:${finding.path}`}>
                    <span className="mono">{finding.path}</span>
                    <span className="muted">
                      {' · '}
                      {detailCopy.finding[finding.kind as keyof typeof detailCopy.finding] ??
                        finding.kind}
                    </span>
                  </li>
                ))}
                {verify.findings.length > 20 && (
                  <li className="muted">
                    {f(detailCopy.findingsMore, {
                      shown: 20,
                      total: verify.findings.length,
                    })}
                  </li>
                )}
              </ul>
            )}

            <div className="row">
              <button className="button" onClick={() => void runVerify(false)} disabled={busy}>
                {verifyBusy === 'quick' ? detailCopy.verifying : copy.actions.verify}
              </button>
              <button className="button" onClick={() => void runVerify(true)} disabled={busy}>
                {verifyBusy === 'deep' ? detailCopy.verifying : copy.actions.verifyDeep}
              </button>
              <button className="button" onClick={() => void openBases()} disabled={busy || running}>
                {copy.actions.versions}
              </button>
              <button className="button" onClick={() => void restore()} disabled={busy || running}>
                {pending === 'restore' ? copy.actions.restoring : copy.actions.restore}
              </button>
              <button className="button ghost" onClick={() => void duplicate()} disabled={busy}>
                {pending === 'duplicate' ? copy.actions.duplicating : copy.actions.duplicate}
              </button>
              {caps.revealInFolder ? (
                <button className="button ghost" onClick={() => void openFolder('logs')}>
                  {copy.actions.openLogs}
                </button>
              ) : null}
              <button className="button danger" onClick={() => void remove()} disabled={busy}>
                {copy.actions.remove}
              </button>
            </div>
          </div>
        )}

        {tab === 'content' && <ContentPanel instanceId={instanceId} revision={revision} running={running} />}
        {tab === 'saves' && <SavesPanel instanceId={instanceId} revision={revision} running={running} />}
        {tab === 'logs' && <LogsPanel instanceId={instanceId} revision={revision} />}
      </div>

      {bases && (
        <div className="overlay" role="dialog" aria-modal="true">
          <div className="dialog">
            <h2>{copy.dialog.baseVersion}</h2>
            <div className="options">
              {bases.length === 0 && <div className="muted">{copy.errors.noRestorePoint}</div>}
              {bases.map((base) => (
                <button
                  key={base.id}
                  className="option"
                  disabled={base.current}
                  onClick={() => void switchBase(base.id)}
                >
                  <span>{f(copy.misc.version, { version: base.version })}</span>
                  <small>
                    <span>{formatDate(base.createdAt)}</span>
                    {base.current && <span>{copy.dialog.currentVersion}</span>}
                    {base.usedBy > 1 && (
                      <span>{f(copy.dialog.usedBy, { count: base.usedBy })}</span>
                    )}
                  </small>
                </button>
              ))}
            </div>
            <button className="button ghost" onClick={() => setBases(null)}>
              {copy.actions.cancel}
            </button>
          </div>
        </div>
      )}
      {ask.node}
    </div>
  );
}
