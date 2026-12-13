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
 * 群号点一下就复制，并放一拍拟声字——那是玩家真的会反复要的东西（贴给别人）。
 */
import { useEffect, useRef, useState } from 'react';
import avatar from '../assets/avatar-poboking.png';
import { IconCat, IconCheck, IconMonitor, IconPenguin } from '../components/icons';
import { ThemeSwatch } from '../components/ThemeMenu';
import { copy, f } from '../copy';
import { launch } from '../effects/sakuga';
import { notify } from '../store/notice';
import { isDefaultTheme, THEMES, type ThemeId } from '../theme/themes';
import { useTheme } from '../theme/ThemeProvider';
import { updateSupported } from '../lib/updater';

/** 项目仓库。地址是玩家可见的链接目标，与文案表里的 `repoPath` 必须一致。 */
const REPO = 'https://github.com/Poboking/baka-launcher';
/** 作者主页。账号 Poboking，显示名 Antaneta——链接打账号，屏幕上写显示名。 */
const AUTHOR = 'https://github.com/Poboking';

export default function SettingsView({ onCheckUpdate }: { onCheckUpdate: () => void }) {
  const { pref, select } = useTheme();
  const [version, setVersion] = useState<string | null>(null);
  /** 复制成的那一下让整颗键亮起来；文案回执交给右下角的纸条，键本身不改宽度。 */
  const [flash, setFlash] = useState(false);
  const flashTimer = useRef(0);
  /** 拟声字从这**一组**入口的左侧空地起，不从某颗键的中心起——两颗粒子挤在一个按钮上会糊住键名。 */
  const linksRef = useRef<HTMLSpanElement>(null);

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
      window.clearTimeout(flashTimer.current);
    };
  }, []);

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

  /**
   * 写剪贴板。
   *
   * 先用 navigator.clipboard；WebView2 偶尔不给写权限，退到一次 execCommand 的老路——
   * 为一次复制去弹权限框比复制失败更烦人。两条都不成，调用方负责直说失败。
   */
  const copyText = async (text: string): Promise<boolean> => {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      const area = document.createElement('textarea');
      area.value = text;
      area.setAttribute('readonly', '');
      area.style.position = 'fixed';
      area.style.top = '0';
      area.style.opacity = '0';
      document.body.append(area);
      area.select();
      const ok = document.execCommand('copy');
      area.remove();
      return ok;
    }
  };

  const copyGroup = async () => {
    const ok = await copyText(copy.settings.groupNo);
    if (!ok) {
      notify('fail', copy.settings.copyFailed);
      return;
    }
    // 回声只留三样：纸条说结果、拟声字说"这一拍按对了"、整组键亮一下。
    // 不放樱瓣——两颗键挨着，花瓣会飘到邻键上，而亮键已经指清了是哪一颗。
    notify('ok', copy.settings.copied);
    launch(linksRef.current, copy.fx.copied, { petals: false });
    setFlash(true);
    window.clearTimeout(flashTimer.current);
    flashTimer.current = window.setTimeout(() => setFlash(false), 1300);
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
                        <span className="theme-card-tag">{copy.theme.defaultTag}</span>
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

            <span className="author-links" ref={linksRef}>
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
                className={flash ? 'chip-link is-copied' : 'chip-link'}
                data-tip={copy.settings.groupTip}
                data-tip-pos="bottom"
                aria-label={`${copy.settings.groupTip} ${copy.settings.groupNo}`}
                onClick={() => void copyGroup()}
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
    </div>
  );
}
