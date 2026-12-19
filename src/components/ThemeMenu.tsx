/**
 * 外观菜单：点一下图标，摊开一张纸列出席位。
 *
 * 以前那个按钮是**轮换**：点一下换一个主题，图标跟着换成雪片 / 月亮 / 半月。
 * 三套主题里两套都是深的，图标却画着两个月亮，玩家分不出"深墨"和"午夜"——
 * 更糟的是想回到上一套得再点三下，且不知道自己刚才点到哪。轮换是给三格以内的
 * 开关用的；六套配色只能是菜单。
 *
 * 每一行的色块**就是那套主题的真颜色**（嵌套 `data-theme` 让 token 自己算），
 * 不是另抄一份色值——加主题时这里一行都不用改。
 */
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { IconCheck } from './icons';
import { copy } from '../copy';
import {
  DEFAULT_THEMES,
  isDefaultTheme,
  THEMES,
  type ThemeId,
  type ThemePref,
} from '../theme/themes';
import { useTheme } from '../theme/ThemeProvider';

/** 主题色块：纸底 + 强调色一角。颜色全部来自 tokens，不在组件里写 hex。 */
export function ThemeSwatch({ id }: { id: ThemeId }) {
  return (
    <span className="theme-swatch" data-theme={id} aria-hidden="true">
      <span className="theme-swatch-paper" />
      <span className="theme-swatch-accent" />
    </span>
  );
}

type Row = { pref: ThemePref; label: string; themes: readonly ThemeId[]; note?: string };

export default function ThemeMenu({
  anchor,
  onClose,
}: {
  anchor: HTMLElement;
  onClose: () => void;
}) {
  const { pref, theme, select } = useTheme();
  const boxRef = useRef<HTMLDivElement>(null);
  // 初始位置先算一个"右下展开"的锚点。**不要**用 visibility:hidden 等量高——
  // 隐藏的元素不能聚焦，effect 里的"把焦点放进当前项"会静默失败，键盘玩家落回图标上。
  const [pos, setPos] = useState(() => {
    const rect = anchor.getBoundingClientRect();
    return { left: Math.round(rect.left + rect.width + 10), top: Math.round(rect.bottom + 6) };
  });

  const rows: Row[] = [
    ...THEMES.map((id) => ({
      pref: id as ThemePref,
      label: copy.theme[id],
      themes: [id] as const,
      note: isDefaultTheme(id) ? copy.theme.defaultTag : undefined,
    })),
    { pref: 'system', label: copy.theme.system, themes: DEFAULT_THEMES },
  ];

  // 贴着图标下方展开；越过视口下沿就往上翻（和 Pick 同一套收边逻辑）。
  useLayoutEffect(() => {
    const place = () => {
      const box = boxRef.current;
      if (!box) return;
      const rect = anchor.getBoundingClientRect();
      const height = box.offsetHeight;
      const below = rect.bottom + 6;
      const top = below + height > window.innerHeight - 8 ? Math.max(8, rect.top - height - 6) : below;
      const left = Math.max(
        8,
        Math.min(rect.left + rect.width + 10, window.innerWidth - box.offsetWidth - 8),
      );
      setPos({ left: Math.round(left), top: Math.round(top) });
    };
    place();
    window.addEventListener('resize', place);
    return () => window.removeEventListener('resize', place);
  }, [anchor]);

  useEffect(() => {
    const box = boxRef.current;
    if (!box) return;
    // 焦点进菜单：键盘玩家按下图标之后，下一步必须是"选哪一套"，不是再 Tab 一遍全站。
    const target =
      box.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]') ??
      box.querySelector<HTMLElement>('[role="menuitemradio"]');
    target?.focus();

    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        // 只归这个菜单：不截住的话，壳那条「Esc 返回上一级」会顺手把页面也退掉
        // （详情页里换外观菜单 = 关菜单 + 被弹回库）。
        event.preventDefault();
        event.stopPropagation();
        onClose();
        anchor.focus();
        return;
      }
      // Tab（含 Shift+Tab）不把焦点逸出菜单：关闭并归还触发按钮，与 Esc 同路。
      if (event.key === 'Tab') {
        event.preventDefault();
        event.stopPropagation();
        onClose();
        anchor.focus();
        return;
      }
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
      event.preventDefault();
      const items = [...box.querySelectorAll<HTMLElement>('[role="menuitemradio"]')];
      const index = items.indexOf(document.activeElement as HTMLElement);
      const step = event.key === 'ArrowDown' ? 1 : -1;
      const next = items[(index + step + items.length) % items.length];
      next?.focus();
    };

    const onDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && (box.contains(target) || anchor.contains(target))) return;
      onClose();
    };

    document.addEventListener('keydown', onKey, true);
    document.addEventListener('pointerdown', onDown, true);
    return () => {
      document.removeEventListener('keydown', onKey, true);
      document.removeEventListener('pointerdown', onDown, true);
    };
  }, [anchor, onClose]);

  return (
    <div
      ref={boxRef}
      className="theme-menu"
      role="menu"
      aria-label={copy.theme.label}
      style={pos ? { left: pos.left, top: pos.top } : undefined}
    >
      {rows.map((row) => {
        const active = pref === row.pref;
        return (
          <button
            key={row.pref}
            type="button"
            role="menuitemradio"
            aria-checked={active}
            className={active ? 'theme-row is-active' : 'theme-row'}
            onClick={(event) => {
              select(row.pref, event.currentTarget);
              onClose();
              anchor.focus();
            }}
          >
            <span className="theme-row-swatches">
              {row.themes.map((id) => (
                <ThemeSwatch key={id} id={id} />
              ))}
            </span>
            <span className="theme-row-label">
              {row.label}
              {row.note && <span className="theme-row-note">{row.note}</span>}
            </span>
            {active ? (
              <IconCheck size={14} className="theme-row-check" />
            ) : (
              <span className="theme-row-check" aria-hidden="true" />
            )}
          </button>
        );
      })}
      <p className="theme-menu-foot">
        {pref === 'system'
          ? copy.theme.systemNow.replace('{name}', copy.theme[theme])
          : copy.theme.menuHint}
      </p>
    </div>
  );
}
