/**
 * 设置。目前只有两件真正重要的事：外观、版本。
 *
 * 外观不放在"关于"里，也不藏进某个下拉——玩家要换口味，第一反应是找"设置"。
 * 每张卡片的底色/墨线/强调色**就是那套主题本身**（嵌套 `data-theme`），选之前
 * 就看得见，不需要先切过去试错。
 */
import { useEffect, useState } from 'react';
import { IconCheck, IconMonitor } from '../components/icons';
import { ThemeSwatch } from '../components/ThemeMenu';
import { copy, f } from '../copy';
import { isDefaultTheme, THEMES, type ThemeId } from '../theme/themes';
import { useTheme } from '../theme/ThemeProvider';
import { updateSupported } from '../lib/updater';

export default function SettingsView({ onCheckUpdate }: { onCheckUpdate: () => void }) {
  const { pref, select } = useTheme();
  const [version, setVersion] = useState<string | null>(null);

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

  const pick = (id: ThemeId, origin: Element | null) => select(id, origin);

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
        </div>
        <div className="panel-body">
          <div className="about-row">
            <span className="muted">
              {version ? f(copy.settings.version, { version }) : copy.app.title}
            </span>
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
