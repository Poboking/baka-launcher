import { useEffect, useRef, useState } from 'react';
import { runtimePack as runtimePackApi } from '../api/client';
import type { RuntimePackState } from '../api/types';
import NetdiskPanel from '../components/NetdiskPanel';
import { foldHeight } from '../effects/fold';
import { knobAt, useKnobSpring } from '../effects/toggle';
import avatar from '../assets/avatar-poboking.png';
import { IconCat, IconCheck, IconChevron, IconMonitor, IconPenguin, IconStar } from '../components/icons';
import { ThemeSwatch } from '../components/ThemeMenu';
import { copy, errorDetail, errorHeadline, f } from '../copy';
import { LOCALES, setLocale, useLocale, type Locale } from '../copy/locale';
import { isDefaultTheme, THEMES, type ThemeId } from '../theme/themes';
import { useTheme } from '../theme/ThemeProvider';
import { formatDate } from '../lib/format';
import { openExternal } from '../lib/openExternal';
import { setMotion, useMotionPrefs, type MotionKey } from '../lib/motion';
import { useRepoStar } from '../lib/star';
import { updateSupported } from '../lib/updater';
import { reportFrom } from '../store/launcher';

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

const MOTION_ROWS: { key: MotionKey; label: keyof typeof copy.settings }[] = [
  { key: 'genie', label: 'motionGenie' },
  { key: 'jelly', label: 'motionJelly' },
  { key: 'sakuga', label: 'motionSakuga' },
  { key: 'chase', label: 'motionChase' },
];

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
  const locale = useLocale();
  const [localeBusy, setLocaleBusy] = useState(false);
  const [version, setVersion] = useState<string | null>(null);
  const prefs = useMotionPrefs();
  const motionRows = MOTION_ROWS.map(({ key, label }) => ({ key, label: copy.settings[label] }));
  const onCount = motionRows.filter((row) => prefs[row.key]).length;

  const switchLocale = async (next: Locale) => {
    if (next === locale || localeBusy) return;
    setLocaleBusy(true);
    try {
      await setLocale(next);
    } catch (raw) {
      reportFrom(raw);
    } finally {
      setLocaleBusy(false);
    }
  };
  const [open, setOpen] = useState(false);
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

  const pick = (id: ThemeId, origin: Element | null) => select(id, origin);

  /** 关于卡的 Star 入口：实时星数 + 点过之后回来自动认领。 */
  const star = useRepoStar();
  const openStar = () => {
    star.arm();
    void openExternal(REPO);
  };

  return (
    <div className="view settings">
      <section className="panel">
        <div className="panel-head">
          <h2 className="panel-title">{copy.settings.language}</h2>
          <span className="panel-note">{copy.settings.languageHint}</span>
        </div>
        <div className="panel-body">
          <div className="locale-grid" role="group" aria-label={copy.settings.language}>
            {LOCALES.map((option) => {
              const active = option.id === locale;
              return (
                <button
                  key={option.id}
                  type="button"
                  className={active ? 'locale-option is-active' : 'locale-option'}
                  aria-pressed={active}
                  disabled={localeBusy}
                  onClick={() => void switchLocale(option.id)}
                >
                  <span>{option.label}</span>
                  {active && <IconCheck size={14} className="locale-option-check" />}
                </button>
              );
            })}
          </div>
        </div>
      </section>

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

      <section className="panel">
        <button
          type="button"
          className="fold-head"
          aria-expanded={open}
          aria-controls="motion-rows"
          onClick={() => setOpen((v) => !v)}
        >
          <h2 className="panel-title">{copy.settings.motion}</h2>
          <span className="panel-note">{f(copy.settings.motionSummary, { on: onCount, all: motionRows.length })}</span>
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
            {motionRows.map(({ key, label }) => (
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

      <NetdiskPanel />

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
                className={star.starred ? 'chip-link star-chip is-starred' : 'chip-link star-chip'}
                data-tip={star.starred ? copy.settings.starredTip : copy.settings.starTip}
                data-tip-pos="bottom"
                aria-label={star.starred ? copy.settings.starred : copy.settings.starChip}
                onClick={openStar}
              >
                <IconStar size={18} className="chip-icon" filled={star.starred} />
                {star.starred ? copy.settings.starred : copy.settings.starChip}
                {star.count !== null && (
                  <span className="star-count mono" title={copy.settings.starCount}>
                    {star.count}
                  </span>
                )}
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
    </div>
  );
}
