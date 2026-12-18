/**
 * 安装前「网盘助手门控」弹窗（在线安装 / 口上资源共用）。
 *
 * 与 HelperDownloadDialog 的区别：
 * - 只处理门控给出的那一个 helperId，绝不「安装全部助手」；
 * - 助手就绪后由 helperGate 控制器自动续跑被中断的原始安装 / 失败任务重试；
 * - 直链 / 蓝奏来源根本不会打开本窗（调用方先判 needsInstall === true）。
 */
import { useEffect, useRef } from 'react';
import Modal from './Modal';
import { copy, f, errorHeadline, errorDetail } from '../copy';
import { sources } from '../api/client';
import { useHelperDownloads, downloadHelper, refreshHelperDownloads } from '../lib/helperDownload';
import {
  useHelperGate,
  cancelHelperGate,
  setHelperGatePhase,
  completeHelperGate,
} from '../lib/helperGate';

function helperName(id: string): string {
  return (copy.netdisk.helpers as Record<string, string>)[id] ?? id;
}

export default function HelperRequiredDialog() {
  const gate = useHelperGate();
  const { items } = useHelperDownloads();
  const finishingRef = useRef(false);

  const target = gate.helperId ? items.find((item) => item.id === gate.helperId) ?? null : null;
  const requirement = gate.requirements.find((item) => item.id === gate.helperId) ?? null;

  // 开窗时拉一次权威状态（事件可能在弹窗挂载前就到了）。
  useEffect(() => {
    if (gate.open) {
      finishingRef.current = false;
      void refreshHelperDownloads();
    }
  }, [gate.open]);

  // 下载事件驱动：done → 复核可用 → 自动关窗续跑；failed → 失败面。
  useEffect(() => {
    if (!gate.open || gate.phase !== 'working' || !target) return;
    if (target.state === 'done') {
      if (finishingRef.current) return;
      finishingRef.current = true;
      void (async () => {
        try {
          const status = await sources.status();
          const ready = status.helpers.find((item) => item.id === gate.helperId)?.available;
          // 宿主快照若明确仍不可用，不续跑，等下一次事件；否则信任 done 事件。
          if (ready === false) {
            finishingRef.current = false;
            return;
          }
        } catch {
          // 复核命令不可用时信任下载 done 事件，避免卡死。
        }
        await completeHelperGate();
      })();
    } else if (target.state === 'failed') {
      setHelperGatePhase('failed', target.error ?? null);
    }
  }, [gate.open, gate.phase, gate.helperId, target]);

  if (!gate.open || !gate.helperId) return null;

  const name = helperName(gate.helperId);
  const working = gate.phase === 'working';
  const failed = gate.phase === 'failed';
  const percent =
    target && target.total > 0 ? Math.min(100, Math.round((target.done / target.total) * 100)) : null;

  const primaryLabel =
    requirement?.state === 'outdated'
      ? copy.helperGate.update
      : gate.helperId === 'mega'
        ? copy.helperGate.enable
        : copy.helperGate.install;

  const note =
    gate.helperId === 'yunx'
      ? copy.helperGate.yunxNote
      : gate.helperId === 'mega'
        ? copy.helperGate.megaNote
        : null;

  const start = () => {
    setHelperGatePhase('working');
    void downloadHelper(gate.helperId as string);
  };

  return (
    <Modal
      variant="ask"
      className="helper-gate"
      label={copy.helperGate.title}
      onClose={working ? undefined : cancelHelperGate}
    >
      <h2 className="helper-gate-title">{copy.helperGate.title}</h2>
      <p className="ask-text">{f(copy.helperGate.reason, { name })}</p>

      <div className="helper-row helper-gate-row">
        <div className="helper-row-head">
          <span className="helper-row-name">{name}</span>
          <span className="helper-row-state">
            {working
              ? percent != null
                ? f(copy.helperGate.downloading, { percent })
                : copy.helperGate.connecting
              : failed
                ? copy.helperGate.failed
                : requirement?.state === 'outdated'
                  ? copy.helperGate.update
                  : copy.helperGate.install}
          </span>
        </div>
        {working && (
          <div className="progress-track helper-row-track">
            <div className="progress-fill" style={{ width: `${percent ?? 0}%` }} />
          </div>
        )}
        {note && <p className="helper-row-detail helper-download-note">{note}</p>}
        {failed && gate.error && (
          <details className="update-detail">
            <summary>{errorHeadline(gate.error)}</summary>
            <pre className="error-detail">{errorDetail(gate.error)}</pre>
          </details>
        )}
      </div>

      <div className="ask-actions">
        {!working && (
          <button type="button" className="button compact ghost" onClick={cancelHelperGate}>
            {copy.helperGate.cancel}
          </button>
        )}
        <button
          type="button"
          className="button compact primary"
          data-testid="helper-gate-confirm"
          disabled={working}
          onClick={start}
        >
          {working ? copy.helperGate.downloadingShort : primaryLabel}
        </button>
      </div>
    </Modal>
  );
}
