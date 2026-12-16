/**
 * 设置。两件事：外观、关于。
 *
 * 外观不放在"关于"里，也不藏进某个下拉——玩家要换口味，第一反应是找"设置"。
 * 每张卡片的底色/墨线/强调色**就是那套主题本身**（嵌套 `data-theme`），选之前
 * 就看得见，不需要先切过去试错。
 *
 * 关于卡是一张版权页：谁做的（贴纸头像、名字、作者）、代码在哪（仓库路径、入口）、
 * 这是第几版（版本号、检查更新）。作者与项目是两个不同的去处，就必须是两个不同的控件，
 * 且靠图形分开——两颗都写着 GitHub 的键等于让玩家猜。
 *
 * 群号点一下直接开会话（qq.com 的群邀请页），不复制——玩家点它是要进群，不是要背号码。
 */
import { useEffect, useRef, useState, type FormEvent } from 'react';
import {
  assets as assetsApi,
  localRuntime as localRuntimeApi,
  runtimePack as runtimePackApi,
  sources as sourcesApi,
} from '../api/client';
import type {
  AssetsState,
  InstalledRuntime,
  RuntimePackState,
  SourceStatus,
  TrustedRuntimeKey,
} from '../api/types';
import { foldHeight } from '../effects/fold';
import { knobAt, useKnobSpring } from '../effects/toggle';
import avatar from '../assets/avatar-poboking.png';
import { IconCat, IconCheck, IconChevron, IconMonitor, IconPenguin } from '../components/icons';
import { ThemeSwatch } from '../components/ThemeMenu';
import { useAsk } from '../components/Ask';
import { copy, errorDetail, errorHeadline, f } from '../copy';
import { isDefaultTheme, THEMES, type ThemeId } from '../theme/themes';
import { useTheme } from '../theme/ThemeProvider';
import { formatBytes, formatDate } from '../lib/format';
import { setMotion, useMotionPrefs, type MotionKey } from '../lib/motion';
import { updateSupported } from '../lib/updater';

/** 项目仓库。地址是玩家可见的链接目标，与文案表里的 `repoPath` 必须一致。 */
const REPO = 'https://github.com/Poboking/baka-launcher';
/** 作者主页。账号 Poboking，显示名 Antaneta——链接打账号，屏幕上写显示名。 */
const AUTHOR = 'https://github.com/Poboking';
/** QQ 群邀请页。与文案里的 `groupNo` 是同一个群，换群时两处一起改。 */
const GROUP = 'https://qm.qq.com/q/O0K9qn4k8K';

/** IPC reject 可能是 DTO 对象，也可能是字符串；统一成错误面接受的形状。 */
function normalizePackError(raw: unknown): {
  code?: string;
  message?: string;
  detail?: string | null;
} {
  if (raw && typeof raw === 'object') {
    return raw as { code?: string; message?: string; detail?: string | null };
  }
  return { message: String(raw) };
}

/** 开关顺序 = 玩家感觉得到的顺序：先是最费的那一下，再是常驻的那些。 */
const MOTION_ROWS: { key: MotionKey; label: string }[] = [
  { key: 'genie', label: copy.settings.motionGenie },
  { key: 'jelly', label: copy.settings.motionJelly },
  { key: 'sakuga', label: copy.settings.motionSakuga },
  { key: 'chase', label: copy.settings.motionChase },
];

/**
 * 一行 = 一颗开关。单独成组件只为一件事：旋钮的弹簧要按行持有，
 * 塞进 map 里就只能按索引存 ref，删一行全错位。
 */
function MotionRow({ on, label, onToggle }: { on: boolean; label: string; onToggle: () => void }) {
  const knob = useKnobSpring(on);
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      className="switch-row"
      onClick={onToggle}
    >
      <span className="switch-label">{label}</span>
      <span className={on ? 'switch-track is-on' : 'switch-track'} aria-hidden="true">
        <span ref={knob} className="switch-knob" style={{ transform: knobAt(on) }} />
      </span>
    </button>
  );
}

export default function SettingsView({ onCheckUpdate }: { onCheckUpdate: () => void }) {
  const { pref, select } = useTheme();
  const [version, setVersion] = useState<string | null>(null);
  const prefs = useMotionPrefs();
  const onCount = MOTION_ROWS.filter((row) => prefs[row.key]).length;
  /** 折叠状态不落盘：每次进设置都从合起来开始。 */
  const [open, setOpen] = useState(false);
  /** 折起来的那一段：高度由弹簧写，见 `effects/fold.ts`。 */
  const foldRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => foldHeight(foldRef.current, open), [open]);

  useEffect(() => {
    let alive = true;
    // 版本号取 app 插件；框里没注册插件（浏览器回路 / 老装配）就干脆不显示，不编一个。
    void (async () => {
      try {
        const { getVersion } = await import('@tauri-apps/api/app');
        const value = await getVersion();
        if (alive) setVersion(value);
      } catch {
        if (alive) setVersion(null);
      }
    })();
    return () => {
      alive = false;
    };
  }, []);

  /** 内置引擎/字体运行时包是机器级共享缓存，不属单个实例，状态面放在设置页。 */
  const [pack, setPack] = useState<RuntimePackState | null>(null);
  const [packBusy, setPackBusy] = useState(false);
  const [packError, setPackError] = useState<{
    code?: string;
    message?: string;
    detail?: string | null;
  } | null>(null);

  useEffect(() => {
    let alive = true;
    void runtimePackApi
      .state()
      .then((value) => {
        if (alive) setPack(value);
      })
      .catch((raw: unknown) => {
        if (alive) setPackError(normalizePackError(raw));
      });
    return () => {
      alive = false;
    };
  }, []);

  const refreshPack = async () => {
    setPackBusy(true);
    setPackError(null);
    try {
      setPack(await runtimePackApi.refresh(true));
    } catch (raw) {
      setPackError(normalizePackError(raw));
    } finally {
      setPackBusy(false);
    }
  };

  /** 网盘：登录型网盘的状态与两个伴随助手；操作只有「登录」和「安装助手包」。 */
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
  const [sourceBusyHelper, setSourceBusyHelper] = useState<string | null>(null);
  /** 错误框可能在滚动区外：新错误出现时把它带到视口内，否则玩家点了下方网盘只看到"没反应"。 */
  const sourceErrorRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (sourceError) sourceErrorRef.current?.scrollIntoView({ block: 'nearest' });
  }, [sourceError]);

  /** 成功提示不是日志：读完就收，不留在页面上一直占一行。 */
  useEffect(() => {
    if (!sourceNotice) return;
    const timer = window.setTimeout(() => setSourceNotice(null), 4000);
    return () => window.clearTimeout(timer);
  }, [sourceNotice]);

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        const value = await sourcesApi.status();
        if (alive) {
          setSourceStatus(value);
          setSourceError(null);
        }
      } catch (raw) {
        if (alive) setSourceError(normalizePackError(raw));
      } finally {
        if (alive) setSourceLoading(false);
      }
    })();
    return () => {
      alive = false;
    };
  }, []);

  const refreshSources = async () => {
    setSourceRefreshing(true);
    setSourceNotice(null);
    setSourceError(null);
    try {
      setSourceStatus(await sourcesApi.status());
    } catch (raw) {
      setSourceError(normalizePackError(raw));
    } finally {
      setSourceRefreshing(false);
      setSourceLoading(false);
    }
  };

  const connectProvider = async (provider: string) => {
    setSourceBusyProvider(provider);
    setSourceNotice(null);
    setSourceError(null);
    try {
      const next = await sourcesApi.connect(provider);
      setSourceStatus(next);
      if (next.providers.find((item) => item.id === provider)?.status === 'connected') {
        setSourceNotice(
          f(copy.netdisk.providerConnected, { provider: providerLabel(provider) }),
        );
      }
    } catch (raw) {
      setSourceError(normalizePackError(raw));
    } finally {
      setSourceBusyProvider(null);
    }
  };

  const installHelper = async (helperId: 'mega' | 'yunx') => {
    setSourceBusyHelper(helperId);
    setSourceNotice(null);
    setSourceError(null);
    try {
      const next = await sourcesApi.installHelper(helperId);
      if (next) {
        setSourceStatus(next);
        setSourceNotice(
          f(copy.netdisk.helperInstalled, { name: helperLabel(helperId) }),
        );
      }
    } catch (raw) {
      setSourceError(normalizePackError(raw));
    } finally {
      setSourceBusyHelper(null);
    }
  };

  const providerLabel = (id: string): string => {
    const labels = copy.netdisk.providers as Record<string, string>;
    return labels[id] ?? id;
  };

  const helperLabel = (id: string): string => {
    const labels = copy.netdisk.helpers as Record<string, string>;
    return labels[id] ?? id;
  };

  const statusLabel = (status: string): string => {
    switch (status) {
      case 'anon':
        return copy.netdisk.statusAnon;
      case 'connected':
        return copy.netdisk.statusConnected;
      case 'expired':
        return copy.netdisk.statusExpired;
      case 'unavailable':
        return copy.netdisk.statusUnavailable;
      default:
        return copy.netdisk.statusDisconnected;
    }
  };

  const statusPillClass = (status: string): string => {
    if (status === 'connected' || status === 'anon') {
      return 'pill state-succeeded netdisk-pill';
    }
    if (status === 'expired') {
      return 'pill state-warning netdisk-pill';
    }
    return 'pill netdisk-pill';
  };

  /** 错误面里的恢复动作：缺哪个助手就直接给安装入口，其余统一重新检查。 */
  const errorHelperId: 'mega' | 'yunx' | null = (() => {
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

  const sourceBusy = sourceBusyProvider !== null || sourceBusyHelper !== null;
  /** 刷新期间也锁住登录/安装：并发拉状态会让先返回的旧结果覆盖新结果。 */
  const sourceActionsDisabled = sourceBusy || sourceRefreshing || sourceLoading;
  const lanzouProvider = sourceStatus?.providers.find((item) => item.id === 'lanzou');
  const loginProviders =
    sourceStatus?.providers.filter((item) => item.id !== 'lanzou') ?? [];
  const yunxReady =
    sourceStatus?.helpers.find((item) => item.id === 'yunx')?.available ?? false;
  const megaReady =
    sourceStatus?.helpers.find((item) => item.id === 'mega')?.available ?? false;
  const readyHelpers = sourceStatus?.helpers.filter((item) => item.available) ?? [];
  const loginProviderNames = loginProviders
    .map((item) => providerLabel(item.id))
    .join(' · ');

  /** 界面资源热更状态：后台启动时已自动检查，设置页只读，不做手动刷新。 */
  const [assetsState, setAssetsState] = useState<AssetsState | null>(null);

  useEffect(() => {
    let alive = true;
    void assetsApi
      .state()
      .then((value) => {
        if (alive) setAssetsState(value);
      })
      .catch(() => {
        // 读取失败对玩家无感：保持空态，面板回落「未检查」，不弹错误。
        if (alive) setAssetsState(null);
      });
    return () => {
      alive = false;
    };
  }, []);

  const pendingAssetsVersion = assetsState?.pendingVersion ?? null;
  const currentAssetsVersion = assetsState?.currentVersion ?? null;

  /** 手动导入本地签名资源包：选文件与安装都在 Rust 命令内，前端不持有路径。 */
  const [assetsBusy, setAssetsBusy] = useState(false);
  const [assetsRollbackBusy, setAssetsRollbackBusy] = useState(false);
  const [assetsError, setAssetsError] = useState<{
    code?: string;
    message?: string;
    detail?: string | null;
  } | null>(null);

  const importAssets = async () => {
    setAssetsBusy(true);
    setAssetsError(null);
    try {
      const report = await assetsApi.importLocal();
      if (!report) return; // 玩家在原生对话框里取消
      setAssetsState(await assetsApi.state());
    } catch (raw) {
      setAssetsError(normalizePackError(raw));
    } finally {
      setAssetsBusy(false);
    }
  };

  /** 回滚到上一版：后端交换指针并返回最新状态；失败复用同一错误面，不新造样式。 */
  const rollbackAssets = async () => {
    setAssetsRollbackBusy(true);
    setAssetsError(null);
    try {
      setAssetsState(await assetsApi.rollback());
    } catch (raw) {
      setAssetsError(normalizePackError(raw));
    } finally {
      setAssetsRollbackBusy(false);
    }
  };

  /** 本地运行时：签名归档的安装/卸载与信任公钥，全部走既有命令，不造新命令。 */
  const ask = useAsk();
  const [runtimes, setRuntimes] = useState<InstalledRuntime[] | null>(null);
  const [runtimeKeys, setRuntimeKeys] = useState<TrustedRuntimeKey[]>([]);
  const [runtimeError, setRuntimeError] = useState<{
    code?: string;
    message?: string;
    detail?: string | null;
  } | null>(null);
  const [runtimeBusy, setRuntimeBusy] = useState(false);
  const [runtimeBusyId, setRuntimeBusyId] = useState<string | null>(null);
  const [keyDraft, setKeyDraft] = useState('');
  const [keyBusy, setKeyBusy] = useState(false);

  const refreshRuntimes = async () => {
    const [list, keys] = await Promise.all([
      localRuntimeApi.list(),
      localRuntimeApi.keys(),
    ]);
    setRuntimes(list);
    setRuntimeKeys(keys);
  };

  useEffect(() => {
    let alive = true;
    void (async () => {
      try {
        await refreshRuntimes();
      } catch (raw) {
        if (alive) setRuntimeError(normalizePackError(raw));
      }
    })();
    return () => {
      alive = false;
    };
  }, []);

  const installRuntime = async () => {
    setRuntimeBusy(true);
    setRuntimeError(null);
    try {
      const dto = await localRuntimeApi.install();
      if (!dto) return; // 玩家在原生对话框里取消
      await refreshRuntimes();
    } catch (raw) {
      setRuntimeError(normalizePackError(raw));
    } finally {
      setRuntimeBusy(false);
    }
  };

  const removeRuntime = async (item: InstalledRuntime) => {
    if (
      !(await ask.confirm(
        f(copy.localRuntime.removeConfirm, { name: item.id, version: item.version }),
        { danger: true },
      ))
    ) {
      return;
    }
    setRuntimeBusyId(`${item.id}@${item.version}`);
    setRuntimeError(null);
    try {
      await localRuntimeApi.remove(item.id, item.version);
      await refreshRuntimes();
    } catch (raw) {
      setRuntimeError(normalizePackError(raw));
    } finally {
      setRuntimeBusyId(null);
    }
  };

  const addRuntimeKey = async (event: FormEvent) => {
    event.preventDefault();
    const publicKey = keyDraft.trim();
    if (!/^[0-9a-f]{64}$/i.test(publicKey)) return;
    setKeyBusy(true);
    setRuntimeError(null);
    try {
      await localRuntimeApi.addKey(publicKey);
      setKeyDraft('');
      await refreshRuntimes();
    } catch (raw) {
      setRuntimeError(normalizePackError(raw));
    } finally {
      setKeyBusy(false);
    }
  };

  const keyDraftOk = /^[0-9a-f]{64}$/i.test(keyDraft.trim());

  const pick = (id: ThemeId, origin: Element | null) => select(id, origin);

  /** 浏览器打开。插件不可用（浏览器回路、或能力被拒）时退到 window.open，不让按钮变死键。 */
  const openExternal = async (url: string) => {
    try {
      const { openUrl } = await import('@tauri-apps/plugin-opener');
      await openUrl(url);
    } catch {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  };

  return (
    <div className="view settings">
      <section className="panel">
        <div className="panel-head">
          <h2 className="panel-title">{copy.settings.appearance}</h2>
          <span className="panel-note">{copy.settings.appearanceHint}</span>
        </div>
        <div className="panel-body">
          <div className="theme-grid">
            {THEMES.map((id) => {
              const active = pref === id;
              return (
                <div key={id} className={active ? 'theme-cell is-active' : 'theme-cell'}>
                  {/* 画框用**当前**主题的墨，里面那扇窗才是被选主题自己的纸：
                      否则深色主题的 44% 白墨线会在浅色页面上变成一条发光的边。 */}
                  <button
                    type="button"
                    className="theme-card"
                    data-theme={id}
                    aria-pressed={active}
                    onClick={(event) => pick(id, event.currentTarget)}
                  >
                    <span className="theme-card-preview" aria-hidden="true">
                      <span className="theme-card-line is-strong" />
                      <span className="theme-card-line" />
                      <span className="theme-card-line is-short" />
                      <span className="theme-card-accent" />
                    </span>
                    <span className="theme-card-foot">
                      <span className="theme-card-name">{copy.theme[id]}</span>
                      {isDefaultTheme(id) && (
                        <span className="theme-card-tag">
                          {id === 'ice' ? copy.theme.defaultLight : copy.theme.defaultDark}
                        </span>
                      )}
                      {active && <IconCheck size={14} className="theme-card-check" />}
                    </span>
                  </button>
                </div>
              );
            })}

            <div className={pref === 'system' ? 'theme-cell is-active' : 'theme-cell'}>
              <button
                type="button"
                className="theme-card"
                aria-pressed={pref === 'system'}
                onClick={(event) => select('system', event.currentTarget)}
              >
                <span className="theme-card-preview is-dual" aria-hidden="true">
                  <ThemeSwatch id="ice" />
                  <ThemeSwatch id="midnight" />
                  <span className="theme-card-auto">
                    <IconMonitor size={13} />
                  </span>
                </span>
                <span className="theme-card-foot">
                  <span className="theme-card-name">{copy.theme.system}</span>
                  {pref === 'system' && <IconCheck size={14} className="theme-card-check" />}
                </span>
              </button>
            </div>
          </div>
          {pref === 'system' && <p className="settings-note">{copy.theme.systemHint}</p>}
        </div>
      </section>

      {/*
        动效：默认折起来。开屏三张卡里要是再摊开四条开关，这一页就成了"设置堆"——
        玩家进来是要换外观、看版本，动效是少数人为省性能才翻的东西。
        折叠头整行可点（不是只点那颗三角），这是"手到得了"的最小代价。
      */}
      <section className="panel">
        <button
          type="button"
          className="fold-head"
          aria-expanded={open}
          aria-controls="motion-rows"
          onClick={() => setOpen((v) => !v)}
        >
          <h2 className="panel-title">{copy.settings.motion}</h2>
          <span className="panel-note">{f(copy.settings.motionSummary, { on: onCount, all: MOTION_ROWS.length })}</span>
          <span className="fold-caret" aria-hidden="true">
            <IconChevron size={16} />
          </span>
        </button>
        <div
          className="fold-body"
          id="motion-rows"
          ref={foldRef}
          aria-hidden={!open}
          // 合着的时候这几行不该被 Tab 摸到：高度是 0，焦点却会跑进看不见的按钮。
          inert={!open}
        >
          <div className="fold-inner">
            <span className="fold-rule" aria-hidden="true" />
            {MOTION_ROWS.map(({ key, label }) => (
              <MotionRow
                key={key}
                label={label}
                on={prefs[key]}
                onToggle={() => setMotion(key, !prefs[key])}
              />
            ))}
          </div>
        </div>
      </section>

      {/* 运行环境：机器级共享的通用引擎与字符画字体。状态只读，刷新只拉清单；
          引擎桶的实际下载仍走安装/启动的既有 ensure 路径。 */}
      <section className="panel">
        <div className="panel-head">
          <h2 className="panel-title">{copy.runtimePack.title}</h2>
          <span className="panel-note">{copy.runtimePack.note}</span>
          <div className="panel-actions">
            <button
              type="button"
              className="button compact ghost"
              onClick={() => void refreshPack()}
              disabled={packBusy}
            >
              {packBusy ? copy.runtimePack.refreshing : copy.runtimePack.refresh}
            </button>
          </div>
        </div>
        <div className="panel-body">
          <div className="fact-line">
            {pack ? (
              pack.hasTrustAnchor ? (
                pack.updateAvailable ? (
                  <span className="bad">
                    {f(copy.runtimePack.updateTo, {
                      version: pack.latestEngineVersion ?? pack.engineVersion,
                    })}
                  </span>
                ) : (
                  <span>{f(copy.runtimePack.current, { version: pack.engineVersion })}</span>
                )
              ) : (
                <span className="muted">{copy.runtimePack.noSource}</span>
              )
            ) : (
              !packError && <span className="muted">—</span>
            )}
            {pack?.fontVersion && (
              <span className="muted">{f(copy.runtimePack.font, { version: pack.fontVersion })}</span>
            )}
            {pack && pack.lastCheckedAt > 0 && (
              <span className="muted">
                {f(copy.runtimePack.lastChecked, { time: formatDate(pack.lastCheckedAt) })}
              </span>
            )}
          </div>
          {packError && (
            <>
              <p className="update-line bad">{errorHeadline(packError)}</p>
              <details className="detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(packError)}</pre>
              </details>
            </>
          )}
        </div>
      </section>

      {/* 网盘：免登录的蓝奏直接可用；登录型网盘由伴随进程负责登录与直链。
          缺助手时只把它收成一条引导（列出覆盖的网盘 + 安装入口），不把五个网盘
          逐行刷成「需安装」；已就绪的组件版本收在底部一行，成功动作另有读屏可闻的提示。 */}
      <section className="panel" aria-busy={sourceBusy || sourceLoading || sourceRefreshing}>
        <div className="panel-head">
          <h2 className="panel-title">{copy.netdisk.title}</h2>
          <span className="panel-note">{copy.netdisk.note}</span>
          <div className="panel-actions">
            <button
              type="button"
              className="button compact ghost"
              onClick={() => void refreshSources()}
              disabled={sourceLoading || sourceRefreshing || sourceBusy}
            >
              {sourceRefreshing ? copy.netdisk.refreshing : copy.netdisk.refresh}
            </button>
          </div>
        </div>
        <div className="panel-body">
          {sourceNotice && (
            <p className="netdisk-notice" role="status" aria-live="polite">
              {sourceNotice}
            </p>
          )}
          {sourceError && (
            <div className="netdisk-error" ref={sourceErrorRef}>
              <p className="update-line bad" role="alert">
                {errorHeadline(sourceError)}
              </p>
              <div className="netdisk-error-actions">
                <button
                  type="button"
                  className="button compact ghost"
                  onClick={() => void refreshSources()}
                  disabled={sourceActionsDisabled}
                >
                  {copy.actions.recheck}
                </button>
                {errorHelperId && (
                  <button
                    type="button"
                    className="button compact ghost"
                    onClick={() => void installHelper(errorHelperId)}
                    disabled={sourceActionsDisabled}
                    aria-busy={sourceBusyHelper === errorHelperId}
                  >
                    {sourceBusyHelper === errorHelperId
                      ? copy.netdisk.installingHelper
                      : f(copy.netdisk.installNamedHelper, {
                          name: helperLabel(errorHelperId),
                        })}
                  </button>
                )}
              </div>
              <details className="detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(sourceError)}</pre>
              </details>
            </div>
          )}
          {sourceLoading && !sourceStatus ? (
            <p className="settings-note" role="status" aria-live="polite">
              {copy.netdisk.loading}
            </p>
          ) : !sourceStatus ? (
            !sourceError && <span className="muted">—</span>
          ) : (
            <>
              {lanzouProvider && (
                <div className="netdisk-group">
                  <div className="runtime-keys-head">
                    <h3 className="runtime-subtitle">{copy.netdisk.builtinGroup}</h3>
                  </div>
                  <ul className="runtime-list">
                    <li className="runtime-row netdisk-row">
                      <div className="runtime-main">
                        <span className="runtime-title">
                          <span>{providerLabel(lanzouProvider.id)}</span>
                          <span className={statusPillClass(lanzouProvider.status)}>
                            {statusLabel(lanzouProvider.status)}
                          </span>
                        </span>
                      </div>
                    </li>
                  </ul>
                </div>
              )}

              <div className="netdisk-group">
                <div className="runtime-keys-head">
                  <h3 className="runtime-subtitle">{copy.netdisk.loginGroup}</h3>
                  {!yunxReady && loginProviderNames && (
                    <span className="muted">{loginProviderNames}</span>
                  )}
                </div>
                {yunxReady ? (
                  <ul className="runtime-list">
                    {loginProviders.map((item) => {
                      const needsLogin =
                        item.status === 'disconnected' || item.status === 'expired';
                      const canSwitch = item.status === 'connected';
                      return (
                        <li key={item.id} className="runtime-row netdisk-row">
                          <div className="runtime-main">
                            <span className="runtime-title">
                              <span>{providerLabel(item.id)}</span>
                              <span className={statusPillClass(item.status)}>
                                {statusLabel(item.status)}
                              </span>
                            </span>
                          </div>
                          {(needsLogin || canSwitch) && (
                            <button
                              type="button"
                              className="button compact ghost"
                              onClick={() => void connectProvider(item.id)}
                              disabled={sourceActionsDisabled}
                              aria-busy={sourceBusyProvider === item.id}
                            >
                              {sourceBusyProvider === item.id
                                ? copy.netdisk.connecting
                                : canSwitch
                                  ? copy.netdisk.switchAccount
                                  : item.status === 'expired'
                                    ? copy.netdisk.reconnect
                                    : copy.netdisk.connect}
                            </button>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                ) : (
                  <div className="netdisk-callout">
                    <div className="runtime-main">
                      <span className="runtime-title">
                        <span>{helperLabel('yunx')}</span>
                        <span className="pill netdisk-pill">
                          {copy.netdisk.helperMissing}
                        </span>
                      </span>
                      <span className="runtime-sub">
                        <span className="muted">{copy.netdisk.yunxHint}</span>
                      </span>
                    </div>
                    <button
                      type="button"
                      className="button compact ghost"
                      onClick={() => void installHelper('yunx')}
                      disabled={sourceActionsDisabled}
                      aria-busy={sourceBusyHelper === 'yunx'}
                    >
                      {sourceBusyHelper === 'yunx'
                        ? copy.netdisk.installingHelper
                        : copy.netdisk.installHelper}
                    </button>
                  </div>
                )}
              </div>

              {!megaReady && (
                <div className="netdisk-group">
                  <div className="netdisk-callout">
                    <div className="runtime-main">
                      <span className="runtime-title">
                        <span>{helperLabel('mega')}</span>
                        <span className="pill netdisk-pill">
                          {copy.netdisk.helperMissing}
                        </span>
                      </span>
                      <span className="runtime-sub">
                        <span className="muted">{copy.netdisk.megaHint}</span>
                      </span>
                    </div>
                    <button
                      type="button"
                      className="button compact ghost"
                      onClick={() => void installHelper('mega')}
                      disabled={sourceActionsDisabled}
                      aria-busy={sourceBusyHelper === 'mega'}
                    >
                      {sourceBusyHelper === 'mega'
                        ? copy.netdisk.installingHelper
                        : copy.netdisk.installHelper}
                    </button>
                  </div>
                </div>
              )}

              {readyHelpers.length > 0 && (
                <div className="netdisk-ready">
                  {readyHelpers.map((item) => (
                    <span key={item.id} className="netdisk-ready-item">
                      {f(copy.netdisk.helperReady, {
                        name: helperLabel(item.id),
                        version: item.version ?? '',
                      })}
                    </span>
                  ))}
                </div>
              )}
            </>
          )}
        </div>
      </section>

      {/* 本地运行时：签名归档的安装/卸载与信任公钥；选包在 Rust 命令内完成，前端不持路径。 */}
      <section className="panel">
        <div className="panel-head">
          <h2 className="panel-title">{copy.localRuntime.title}</h2>
          <span className="panel-note">{copy.localRuntime.note}</span>
          <div className="panel-actions">
            <button
              type="button"
              className="button compact ghost assets-import-btn"
              onClick={() => void installRuntime()}
              disabled={runtimeBusy}
            >
              {runtimeBusy ? copy.localRuntime.installing : copy.localRuntime.install}
            </button>
          </div>
        </div>
        <div className="panel-body">
          {runtimes === null ? (
            <span className="muted">—</span>
          ) : runtimes.length === 0 ? (
            <p className="settings-note">{copy.localRuntime.empty}</p>
          ) : (
            <ul className="runtime-list">
              {runtimes.map((item) => {
                return (
                  <li key={`${item.id}@${item.version}`} className="runtime-row">
                    <div className="runtime-main">
                      <span className="runtime-title">
                        <span className="mono">{item.id}</span>
                        <span className="muted">
                          {f(copy.localRuntime.version, { version: item.version })}
                        </span>
                        {!item.available && (
                          <span className="bad">{copy.localRuntime.unavailable}</span>
                        )}
                      </span>
                      <span className="runtime-sub">
                        <span className="muted">
                          {f(copy.localRuntime.size, { size: formatBytes(item.sizeBytes) })}
                        </span>
                        {item.signer && (
                          <span className="muted">
                            {f(copy.localRuntime.source, { signer: item.signer })}
                          </span>
                        )}
                        {item.issues.map((issue) => (
                          <span key={issue} className="row-error">
                            {issue}
                          </span>
                        ))}
                      </span>
                    </div>
                    <button
                      type="button"
                      className="button compact ghost"
                      onClick={() => void removeRuntime(item)}
                      disabled={runtimeBusyId !== null || runtimeBusy}
                    >
                      {copy.actions.uninstall}
                    </button>
                  </li>
                );
              })}
            </ul>
          )}

          <div className="runtime-keys">
            <div className="runtime-keys-head">
              <h3 className="runtime-subtitle">{copy.localRuntime.keysTitle}</h3>
              {runtimeKeys.length > 0 && (
                <span className="muted">
                  {f(copy.localRuntime.keyCount, { count: runtimeKeys.length })}
                </span>
              )}
            </div>
            {runtimeKeys.length === 0 ? (
              <p className="settings-note">{copy.localRuntime.keysEmpty}</p>
            ) : (
              <ul className="runtime-key-list">
                {runtimeKeys.map((key) => (
                  <li key={key.id} className="runtime-key-row" title={key.publicKey}>
                    <span className="mono">{key.id}</span>
                    <span className="muted">{formatDate(key.addedAt)}</span>
                  </li>
                ))}
              </ul>
            )}
            <form className="origin-source-form" onSubmit={(event) => void addRuntimeKey(event)}>
              <input
                className="ask-input mono"
                value={keyDraft}
                onChange={(event) => setKeyDraft(event.target.value)}
                placeholder={copy.localRuntime.keyPlaceholder}
                autoComplete="off"
                spellCheck={false}
                aria-invalid={keyDraft.trim().length > 0 && !keyDraftOk}
              />
              <button type="submit" className="button compact" disabled={!keyDraftOk || keyBusy}>
                {keyBusy ? copy.localRuntime.keyAdding : copy.localRuntime.keyAdd}
              </button>
            </form>
            {keyDraft.trim().length > 0 && !keyDraftOk && (
              <p className="form-hint is-bad">{copy.localRuntime.keyBad}</p>
            )}
          </div>

          {runtimeError && (
            <>
              <p className="update-line bad">{errorHeadline(runtimeError)}</p>
              <details className="detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(runtimeError)}</pre>
              </details>
            </>
          )}
        </div>
      </section>

      {/* 界面资源：后台热更成功后下次启动才生效；手动导入走原生对话框选包，可回滚到上一版，失败就地可见。 */}
      <section className="panel">
        <div className="panel-head">
          <h2 className="panel-title">{copy.assetsPack.title}</h2>
          <span className="panel-note">{copy.assetsPack.note}</span>
          <div className="panel-actions">
            <button
              type="button"
              className="button compact ghost assets-import-btn"
              onClick={() => void importAssets()}
              disabled={assetsBusy || assetsRollbackBusy}
            >
              {assetsBusy ? copy.assetsPack.importing : copy.assetsPack.import}
            </button>
            {assetsState?.rollbackAvailable && (
              <button
                type="button"
                className="button compact ghost assets-rollback-btn"
                onClick={() => void rollbackAssets()}
                disabled={assetsBusy || assetsRollbackBusy}
              >
                {assetsRollbackBusy ? copy.assetsPack.rollingBack : copy.assetsPack.rollback}
              </button>
            )}
          </div>
        </div>
        <div className="panel-body">
          <div className="fact-line">
            {pendingAssetsVersion ? (
              <span className="ok">{f(copy.assetsPack.pending, { version: pendingAssetsVersion })}</span>
            ) : currentAssetsVersion ? (
              <span>{f(copy.assetsPack.current, { version: currentAssetsVersion })}</span>
            ) : (
              <span className="muted">{copy.assetsPack.unchecked}</span>
            )}
          </div>
          {assetsError && (
            <>
              <p className="update-line bad">{errorHeadline(assetsError)}</p>
              <details className="detail">
                <summary>{copy.misc.details}</summary>
                <pre>{errorDetail(assetsError)}</pre>
              </details>
            </>
          )}
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2 className="panel-title">{copy.settings.about}</h2>
          <span className="panel-note">{copy.settings.aboutHint}</span>
        </div>
        <div className="panel-body">
          <div className="author">
            <span className="author-badge" aria-hidden="true">
              <span className="author-frame">
                <img src={avatar} alt="" width={64} height={64} draggable={false} />
              </span>
            </span>

            <span className="author-meta">
              <span className="author-name">{copy.app.title}</span>
              <span className="author-path mono">{copy.settings.repoPath}</span>
              {/* 作者是这行路径的一个属性，不是第二个去处：贴成标签，不占按钮的重量。 */}
              <button
                type="button"
                className="author-tag"
                data-tip={copy.settings.authorTip}
                data-tip-pos="bottom"
                aria-label={`${copy.settings.authorTip} ${copy.settings.authorName}`}
                onClick={() => void openExternal(AUTHOR)}
              >
                <span className="author-tag-key">{copy.settings.authorKey}</span>
                <span className="author-tag-name mono">{copy.settings.authorName}</span>
              </button>
            </span>

            <span className="author-links">
              <button
                type="button"
                className="chip-link"
                data-tip={copy.settings.githubTip}
                data-tip-pos="bottom"
                onClick={() => void openExternal(REPO)}
              >
                <IconCat size={18} className="chip-icon" />
                {copy.settings.github}
              </button>
              <button
                type="button"
                className="chip-link"
                data-tip={copy.settings.groupTip}
                data-tip-pos="bottom"
                aria-label={`${copy.settings.groupTip} ${copy.settings.groupNo}`}
                onClick={() => void openExternal(GROUP)}
              >
                <IconPenguin size={18} className="chip-icon" />
                {f(copy.settings.groupChip, { no: copy.settings.groupNo })}
              </button>
            </span>
          </div>

          {/* 版权页的下沿：一条细线把"这是谁的东西"和"这是第几版"分开。 */}
          <div className="colophon-foot">
            {version && (
              <span className="colophon-version">
                <span className="colophon-label">{copy.settings.version}</span>
                <span className="colophon-number mono">{version}</span>
              </span>
            )}
            {updateSupported() && (
              <button type="button" className="button ghost" onClick={onCheckUpdate}>
                {copy.settings.update}
              </button>
            )}
          </div>
        </div>
      </section>
      {ask.node}
    </div>
  );
}
