/**
 * 设置页「网盘与下载助手」。
 *
 * 三层信息：免登录源（开箱可用）、登录网盘（逐项状态 + 唯一主操作）、下载助手（按需启用）。
 * 助手下载状态归 `helperDownload`；每张助手卡自己订阅单条下载进度，10 Hz 事件不会重渲染整个设置页。
 */
import { useEffect, useRef, useState, useId } from 'react';
import { sources as sourcesApi } from '../api/client';
import type {
  HelperDownload,
  SourceHelperStatus,
  SourceProviderStatus,
  SourceStatus,
} from '../api/types';
import { copy, errorDetail, errorHeadline, f } from '../copy';
import { useProgressChase } from '../effects/chase';
import { formatBytes } from '../lib/format';
import {
  cancelHelperDownload,
  downloadHelper,
  refreshHelperDownloads,
  useHelperDownloadItem,
  useHelperStates,
} from '../lib/helperDownload';
import {
  IconAlert,
  IconCheck,
  IconCloud,
  IconDownload,
  IconKey,
  IconLink,
  IconRefresh,
} from './icons';

type HelperId = 'mega' | 'yunx';
type HelperPhase =
  | 'ready'
  | 'missing'
  | 'outdated'
  | 'downloading'
  | 'failed'
  | 'cancelled'
  | 'starting';

function normalizeError(raw: unknown): {
  code?: string;
  message?: string;
  detail?: string | null;
} {
  if (raw && typeof raw === 'object') {
    return raw as { code?: string; message?: string; detail?: string | null };
  }
  return { message: String(raw) };
}

function providerLabel(id: string): string {
  const labels = copy.netdisk.providers as Record<string, string>;
  return labels[id] ?? id;
}

function helperLabel(id: string): string {
  const labels = copy.netdisk.helpers as Record<string, string>;
  return labels[id] ?? id;
}

const PROVIDER_MARKS: Record<string, string> = {
  lanzou: '蓝',
  quark: '夸',
  uc: 'UC',
  pan123: '123',
  baidu: '百',
  xunlei: '迅',
  c139: '139',
  pan115: '115',
  guangya: '光',
  ilanzou: '优',
};

function providerMark(id: string): string {
  return PROVIDER_MARKS[id] ?? Array.from(providerLabel(id))[0] ?? '·';
}

function markClass(mark: string): string {
  return `netdisk-mark${mark.length >= 3 ? ' is-cramped' : ''}`;
}

function phaseOf(
  helper: SourceHelperStatus | undefined,
  item: HelperDownload | null,
): HelperPhase {
  const status = helper?.state ?? (helper?.available ? 'ready' : 'missing');
  if (helper?.available || status === 'ready') return 'ready';
  if (item?.state === 'downloading') return 'downloading';
  if (item?.state === 'failed') return 'failed';
  if (item?.state === 'cancelled') return 'cancelled';
  if (item?.state === 'done') return 'starting';
  return status === 'outdated' ? 'outdated' : 'missing';
}

function helperBadgeClass(phase: HelperPhase): string {
  switch (phase) {
    case 'ready':
      return 'pill netdisk-status state-succeeded';
    case 'outdated':
      return 'pill netdisk-status state-warning';
    case 'downloading':
    case 'starting':
      return 'pill netdisk-status state-preparing';
    case 'failed':
      return 'pill netdisk-status state-failed';
    default:
      return 'pill netdisk-status';
  }
}

function helperBadgeLabel(phase: HelperPhase): string {
  switch (phase) {
    case 'ready':
      return copy.netdisk.helperReady;
    case 'outdated':
      return copy.netdisk.helperOutdated;
    case 'downloading':
      return copy.netdisk.helperDownloading;
    case 'failed':
      return copy.netdisk.helperFailed;
    case 'cancelled':
      return copy.netdisk.helperCancelled;
    case 'starting':
      return copy.netdisk.helperStarting;
    default:
      return copy.netdisk.helperMissing;
  }
}

function Spinner({ className = '' }: { className?: string }) {
  return <span className={`spinner${className ? ` ${className}` : ''}`} aria-hidden="true" />;
}

function HelperCard({
  id,
  helper,
  launching,
  cancelling,
  onDownload,
  onCancel,
}: {
  id: HelperId;
  helper: SourceHelperStatus | undefined;
  launching: boolean;
  cancelling: boolean;
  onDownload: (id: HelperId) => void;
  onCancel: (id: HelperId) => void;
}) {
  const headingId = useId();
  const item = useHelperDownloadItem(id);
  const phase = phaseOf(helper, item);
  const downloading = phase === 'downloading';
  const percent =
    downloading && item && item.total > 0
      ? Math.max(0, Math.min(100, Math.round((item.done / item.total) * 100)))
      : null;
  const barRef = useProgressChase(downloading ? percent : null);
  const isYunx = id === 'yunx';
  const name = helperLabel(id);
  const purpose = isYunx ? copy.netdisk.yunxHint : copy.netdisk.megaHint;
  const meta = isYunx ? copy.netdisk.yunxMeta : copy.netdisk.megaMeta;
  const version = helper?.version ?? null;

  const actionLabel =
    phase === 'outdated'
      ? copy.netdisk.helperUpdate
      : phase === 'failed'
        ? copy.netdisk.helperRetry
        : phase === 'cancelled'
          ? copy.netdisk.helperRedownload
          : isYunx
            ? copy.netdisk.helperInstall
            : copy.netdisk.helperRepair;
  const showAction =
    phase === 'missing' || phase === 'outdated' || phase === 'failed' || phase === 'cancelled';

  const errorText =
    phase === 'failed'
      ? item?.error
        ? errorHeadline(item.error)
        : copy.netdisk.helperFailed
      : null;

  return (
    <article
      className={`helper-card is-${phase}`}
      data-helper={id}
      aria-labelledby={headingId}
    >
      <div className="helper-card-head">
        <span className="helper-card-icon" aria-hidden="true">
          {isYunx ? <IconCloud size={19} /> : <IconDownload size={19} />}
        </span>
        <div className="helper-card-heading">
          <div className="helper-card-title-row">
            <h4 className="helper-card-title" id={headingId}>
              {name}
            </h4>
            <span className={helperBadgeClass(phase)}>{helperBadgeLabel(phase)}</span>
          </div>
          <p className="helper-card-purpose">{purpose}</p>
        </div>
      </div>

      {phase === 'outdated' && version && helper?.requiredVersion && (
        <p className="helper-card-note">
          {f(copy.netdisk.helperOutdatedHint, {
            current: f(copy.netdisk.helperVersionTag, { version }),
            required: f(copy.netdisk.helperVersionTag, { version: helper.requiredVersion }),
          })}
        </p>
      )}

      {downloading && (
        <div className="helper-progress">
          <div className="helper-progress-head">
            <span>{percent === null ? copy.netdisk.helperConnecting : copy.netdisk.helperDownloadingSize}</span>
            <span className="helper-progress-value mono">
              {percent === null ? '—' : f(copy.netdisk.helperDownloadPercent, { percent })}
            </span>
          </div>
          {percent === null ? (
            <span className="helper-progress-track is-indeterminate" aria-hidden="true">
              <span className="helper-progress-sweep" />
            </span>
          ) : (
            <span
              className="update-track helper-progress-track"
              role="progressbar"
              aria-label={name}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={percent}
            >
              <span className="update-bar" ref={barRef} />
            </span>
          )}
          <div className="helper-progress-foot">
            <span className="helper-progress-bytes mono">
              {item && item.total > 0
                ? f(copy.netdisk.helperDownloadBytes, {
                    done: formatBytes(item.done),
                    total: formatBytes(item.total),
                  })
                : copy.netdisk.helperConnecting}
            </span>
          </div>
        </div>
      )}

      {phase === 'starting' && (
        <div className="helper-starting" role="status" aria-live="polite">
          <Spinner />
          <span>{copy.netdisk.helperStarting}</span>
        </div>
      )}

      {phase === 'failed' && (
        <div className="helper-card-failure" role="alert">
          <p className="helper-card-error">
            <IconAlert size={15} />
            <span>{errorText}</span>
          </p>
          {item?.error && (
            <details className="detail helper-card-detail">
              <summary>{copy.misc.details}</summary>
              <pre>{errorDetail(item.error)}</pre>
            </details>
          )}
        </div>
      )}

      {phase === 'cancelled' && (
        <p className="helper-card-note" role="status" aria-live="polite">
          {copy.netdisk.helperCancelledHint}
        </p>
      )}

      <div className="helper-card-foot">
        <span className="helper-card-meta">
          {meta}
          {phase === 'ready' && version && (
            <span className="helper-version mono">
              {f(copy.netdisk.helperVersionTag, { version })}
            </span>
          )}
        </span>
        {showAction && (
          <button
            type="button"
            className="button compact primary helper-card-action"
            onClick={() => onDownload(id)}
            disabled={launching}
            aria-busy={launching}
          >
            {launching && <Spinner />}
            {actionLabel}
          </button>
        )}
        {downloading && (
          <button
            type="button"
            className="button compact ghost helper-card-action"
            onClick={() => onCancel(id)}
            disabled={cancelling}
            aria-busy={cancelling}
          >
            {cancelling && <Spinner />}
            {cancelling ? copy.netdisk.helperCancelling : copy.netdisk.helperCancel}
          </button>
        )}
      </div>
    </article>
  );
}

export default function NetdiskPanel() {
  const [sourceStatus, setSourceStatus] = useState<SourceStatus | null>(null);
  const [sourceLoading, setSourceLoading] = useState(true);
  const [sourceRefreshing, setSourceRefreshing] = useState(false);
  const [sourceNotice, setSourceNotice] = useState<string | null>(null);
  const [sourceError, setSourceError] = useState<{
    code?: string;
    message?: string;
    detail?: string | null;
  } | null>(null);
  const [sourceBusyProvider, setSourceBusyProvider] = useState<string | null>(null);
  const [pendingHelper, setPendingHelper] = useState<HelperId | null>(null);
  const [cancellingHelper, setCancellingHelper] = useState<HelperId | null>(null);
  const helperStates = useHelperStates();
  const sourceSeq = useRef(0);
  const sourceErrorRef = useRef<HTMLDivElement | null>(null);
  const lastDoneRefreshRef = useRef('');
  const titleId = useId();

  useEffect(() => {
    if (sourceError) sourceErrorRef.current?.scrollIntoView({ block: 'nearest' });
  }, [sourceError]);

  useEffect(() => {
    if (!sourceNotice) return;
    const timer = window.setTimeout(() => setSourceNotice(null), 4000);
    return () => window.clearTimeout(timer);
  }, [sourceNotice]);

  useEffect(() => {
    let alive = true;
    const seq = ++sourceSeq.current;
    void (async () => {
      try {
        const value = await sourcesApi.status();
        if (alive && seq === sourceSeq.current) {
          setSourceStatus(value);
          setSourceError(null);
        }
      } catch (raw) {
        if (alive && seq === sourceSeq.current) setSourceError(normalizeError(raw));
      } finally {
        if (alive && seq === sourceSeq.current) setSourceLoading(false);
      }
    })();
    // 宿主可能已有后台下载/失败终态；进页面补拉一次快照，不依赖事件从头来过。
    void refreshHelperDownloads().catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  const refreshSources = async () => {
    // 登录流程在跑时不并发拉状态：旧回包可能把刚连上的状态盖回未登录。
    if (sourceBusyProvider !== null || sourceRefreshing) return;
    const seq = ++sourceSeq.current;
    setSourceRefreshing(true);
    setSourceNotice(null);
    setSourceError(null);
    try {
      const next = await sourcesApi.status();
      if (seq === sourceSeq.current) setSourceStatus(next);
    } catch (raw) {
      if (seq === sourceSeq.current) setSourceError(normalizeError(raw));
    } finally {
      if (seq === sourceSeq.current) {
        setSourceRefreshing(false);
        setSourceLoading(false);
      }
    }
  };

  const connectProvider = async (provider: string) => {
    if (sourceRefreshing || sourceBusyProvider !== null) return;
    const seq = ++sourceSeq.current;
    setSourceBusyProvider(provider);
    setSourceNotice(null);
    setSourceError(null);
    try {
      const next = await sourcesApi.connect(provider);
      if (seq !== sourceSeq.current) return;
      setSourceStatus(next);
      if (next.providers.find((item) => item.id === provider)?.status === 'connected') {
        setSourceNotice(f(copy.netdisk.providerConnected, { provider: providerLabel(provider) }));
      }
    } catch (raw) {
      if (seq === sourceSeq.current) setSourceError(normalizeError(raw));
    } finally {
      if (seq === sourceSeq.current) setSourceBusyProvider(null);
    }
  };

  const startHelper = async (id: HelperId) => {
    setPendingHelper(id);
    setSourceNotice(null);
    setSourceError(null);
    try {
      await downloadHelper(id);
    } finally {
      setPendingHelper(null);
    }
  };

  const cancelHelper = async (id: HelperId) => {
    if (cancellingHelper !== null) return;
    setCancellingHelper(id);
    setSourceError(null);
    try {
      await cancelHelperDownload(id);
    } catch (raw) {
      setSourceError(normalizeError(raw));
    } finally {
      setCancellingHelper(null);
    }
  };

  /**
   * 下载完成 → 等宿主状态刷新到 ready；「下载中 / 已取消 / 失败」不跟进度刷新。
   * 登录流程占用状态刷新时等它结束再补一次；失败只尝试一次，不形成刷新循环。
   */
  useEffect(() => {
    const doneMissing = helperStates
      .split(',')
      .filter((token) => token.endsWith(':done'))
      .map((token) => token.split(':')[0])
      .filter((id) => {
        const helper = sourceStatus?.helpers.find((item) => item.id === id);
        return helper ? !helper.available : false;
      })
      .sort()
      .join(',');
    if (!doneMissing) {
      lastDoneRefreshRef.current = '';
      return;
    }
    if (sourceBusyProvider !== null || sourceRefreshing) return;
    if (lastDoneRefreshRef.current === doneMissing) return;
    lastDoneRefreshRef.current = doneMissing;
    void refreshSources();
    // refreshSources 每次渲染都是新函数；这里只跟状态与占锁变化走。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [helperStates, sourceStatus, sourceBusyProvider, sourceRefreshing]);

  const errorHelperId: HelperId | null = (() => {
    const code = sourceError?.code;
    if (
      code === 'LAUNCHER_NETDISK_SIDECAR_UNAVAILABLE' ||
      code === 'LAUNCHER_NETDISK_SIDECAR_VERSION'
    ) {
      return 'yunx';
    }
    if (
      code === 'LAUNCHER_SOURCE_HELPER_UNAVAILABLE' ||
      code === 'LAUNCHER_SOURCE_HELPER_VERSION'
    ) {
      return 'mega';
    }
    return null;
  })();

  const sourceBusy = sourceBusyProvider !== null;
  const sourceActionsDisabled = sourceBusy || sourceRefreshing || sourceLoading;
  const helperStatusOf = (id: HelperId): SourceHelperStatus | undefined =>
    sourceStatus?.helpers.find((item) => item.id === id);
  const lanzouProvider = sourceStatus?.providers.find((item) => item.id === 'lanzou');
  const loginProviders =
    sourceStatus?.providers.filter((item) => item.id !== 'lanzou') ?? [];
  const yunxReady = helperStatusOf('yunx')?.available ?? false;
  const connectedCount = loginProviders.filter((item) => item.status === 'connected').length;
  const helperStateOf = (id: HelperId): string =>
    helperStates
      .split(',')
      .find((token) => token.startsWith(`${id}:`))
      ?.split(':')[1] ?? 'idle';

  const providerViewStatus = (item: SourceProviderStatus): string =>
    yunxReady ? item.status : item.id === 'lanzou' ? item.status : 'awaiting';

  const providerStatusLabel = (status: string): string => {
    switch (status) {
      case 'anon':
        return copy.netdisk.statusAnon;
      case 'connected':
        return copy.netdisk.statusConnected;
      case 'expired':
        return copy.netdisk.statusExpired;
      case 'unavailable':
        return copy.netdisk.statusUnavailable;
      case 'awaiting':
        return copy.netdisk.statusAwaitingHelper;
      default:
        return copy.netdisk.statusDisconnected;
    }
  };

  const providerBadgeClass = (status: string): string => {
    if (status === 'connected' || status === 'anon') {
      return 'pill netdisk-status state-succeeded';
    }
    if (status === 'expired') return 'pill netdisk-status state-warning';
    if (status === 'awaiting' || status === 'unavailable') {
      return 'pill netdisk-status is-muted';
    }
    return 'pill netdisk-status';
  };

  const retryErrorAction = () => {
    if (errorHelperId) {
      void startHelper(errorHelperId);
      return;
    }
    void refreshSources();
  };

  return (
    <section
      className="panel netdisk-panel"
      aria-labelledby={titleId}
      aria-busy={sourceBusy || sourceLoading || sourceRefreshing}
    >
      <div className="panel-head netdisk-head">
        <div className="netdisk-head-text">
          <h2 className="panel-title" id={titleId}>
            {copy.netdisk.title}
          </h2>
          <p className="panel-note netdisk-head-note">{copy.netdisk.note}</p>
        </div>
        <div className="panel-actions">
          <button
            type="button"
            className="button compact ghost netdisk-refresh"
            onClick={() => void refreshSources()}
            disabled={sourceActionsDisabled}
            aria-busy={sourceRefreshing}
          >
            <IconRefresh size={15} className={sourceRefreshing ? 'is-spinning' : ''} />
            {sourceRefreshing ? copy.netdisk.refreshing : copy.netdisk.refresh}
          </button>
        </div>
      </div>

      <div className="panel-body netdisk-body">
        {sourceNotice && (
          <p className="netdisk-notice" role="status" aria-live="polite">
            <IconCheck size={15} />
            <span>{sourceNotice}</span>
          </p>
        )}

        {sourceError && (
          <div className="netdisk-error" ref={sourceErrorRef} role="alert">
            <span className="netdisk-error-icon" aria-hidden="true">
              <IconAlert size={17} />
            </span>
            <div className="netdisk-error-main">
              <p className="netdisk-error-line">{errorHeadline(sourceError)}</p>
              <details className="detail netdisk-error-detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(sourceError)}</pre>
              </details>
            </div>
            <button
              type="button"
              className="button compact primary netdisk-error-action"
              onClick={retryErrorAction}
              disabled={errorHelperId ? pendingHelper === errorHelperId : sourceActionsDisabled}
              aria-busy={
                errorHelperId
                  ? pendingHelper === errorHelperId || helperStateOf(errorHelperId) === 'downloading'
                  : sourceRefreshing
              }
            >
              {(errorHelperId
                ? pendingHelper === errorHelperId || helperStateOf(errorHelperId) === 'downloading'
                : sourceRefreshing) && <Spinner />}
              {errorHelperId
                ? errorHelperId === 'yunx'
                  ? copy.netdisk.helperInstall
                  : copy.netdisk.helperRepair
                : copy.actions.recheck}
            </button>
          </div>
        )}

        {sourceLoading && !sourceStatus ? (
          <div className="netdisk-loading" role="status" aria-live="polite">
            <Spinner />
            <span>{copy.netdisk.loading}</span>
          </div>
        ) : !sourceStatus ? (
          !sourceError && <span className="muted">—</span>
        ) : (
          <>
            {lanzouProvider && (
              <section className="netdisk-section" aria-labelledby={`${titleId}-free`}>
                <div className="netdisk-section-head">
                  <span className="netdisk-section-icon is-free" aria-hidden="true">
                    <IconLink size={15} />
                  </span>
                  <h3 className="netdisk-section-title" id={`${titleId}-free`}>
                    {copy.netdisk.builtinGroup}
                  </h3>
                </div>
                <div className="netdisk-free-card">
                  <span
                    className={markClass(providerMark(lanzouProvider.id))}
                    data-provider={lanzouProvider.id}
                    aria-hidden="true"
                  >
                    {providerMark(lanzouProvider.id)}
                  </span>
                  <div className="netdisk-provider-main">
                    <span className="netdisk-provider-name">
                      {providerLabel(lanzouProvider.id)}
                    </span>
                    <span className="netdisk-provider-desc">{copy.netdisk.lanzouDesc}</span>
                  </div>
                  <span className={providerBadgeClass(lanzouProvider.status)}>
                    {providerStatusLabel(lanzouProvider.status)}
                  </span>
                </div>
              </section>
            )}

            <section className="netdisk-section" aria-labelledby={`${titleId}-login`}>
              <div className="netdisk-section-head">
                <span className="netdisk-section-icon" aria-hidden="true">
                  <IconKey size={15} />
                </span>
                <h3 className="netdisk-section-title" id={`${titleId}-login`}>
                  {copy.netdisk.loginGroup}
                </h3>
                <span
                  className={`netdisk-section-meta netdisk-summary-chip${yunxReady && connectedCount > 0 ? ' is-ready' : yunxReady ? ' is-idle' : ' is-blocked'}`}
                >
                  {yunxReady
                    ? f(copy.netdisk.loginSummary, {
                        connected: connectedCount,
                        total: loginProviders.length,
                      })
                    : copy.netdisk.loginSummaryBlocked}
                </span>
              </div>
              {loginProviders.length > 0 && (
                <ul className="netdisk-grid">
                  {loginProviders.map((item) => {
                    const status = providerViewStatus(item);
                    const needsLogin = status === 'disconnected' || status === 'expired';
                    const canSwitch = status === 'connected';
                    const busy = sourceBusyProvider === item.id;
                    const mark = providerMark(item.id);
                    return (
                      <li
                        key={item.id}
                        className={`netdisk-provider is-${status}`}
                        data-provider={item.id}
                      >
                        <div className="netdisk-provider-top">
                          <span
                            className={markClass(mark)}
                            data-provider={item.id}
                            aria-hidden="true"
                          >
                            {mark}
                          </span>
                          <div className="netdisk-provider-main">
                            <span className="netdisk-provider-name">{providerLabel(item.id)}</span>
                          </div>
                          <span className={providerBadgeClass(status)}>
                            {providerStatusLabel(status)}
                          </span>
                        </div>
                        {yunxReady && (needsLogin || canSwitch) && (
                          <div className="netdisk-provider-foot">
                            <button
                              type="button"
                              className={
                                status === 'expired'
                                  ? 'button compact primary netdisk-provider-action'
                                  : 'button compact ghost netdisk-provider-action'
                              }
                              onClick={() => void connectProvider(item.id)}
                              disabled={sourceActionsDisabled}
                              aria-busy={busy}
                            >
                              {busy && <Spinner />}
                              {busy
                                ? copy.netdisk.connecting
                                : canSwitch
                                  ? copy.netdisk.switchAccount
                                  : status === 'expired'
                                    ? copy.netdisk.reconnect
                                    : copy.netdisk.connect}
                            </button>
                          </div>
                        )}
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>

            <section className="netdisk-section" aria-labelledby={`${titleId}-helpers`}>
              <div className="netdisk-section-head">
                <span className="netdisk-section-icon" aria-hidden="true">
                  <IconDownload size={15} />
                </span>
                <h3 className="netdisk-section-title" id={`${titleId}-helpers`}>
                  {copy.netdisk.helpersGroup}
                </h3>
                <span className="netdisk-section-meta">{copy.netdisk.helpersNote}</span>
              </div>
              <div className="helper-grid">
                <HelperCard
                  id="yunx"
                  helper={helperStatusOf('yunx')}
                  launching={pendingHelper === 'yunx'}
                  cancelling={cancellingHelper === 'yunx'}
                  onDownload={(id) => void startHelper(id)}
                  onCancel={(id) => void cancelHelper(id)}
                />
                <HelperCard
                  id="mega"
                  helper={helperStatusOf('mega')}
                  launching={pendingHelper === 'mega'}
                  cancelling={cancellingHelper === 'mega'}
                  onDownload={(id) => void startHelper(id)}
                  onCancel={(id) => void cancelHelper(id)}
                />
              </div>
            </section>
          </>
        )}
      </div>
    </section>
  );
}