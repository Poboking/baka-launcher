import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { copy } from '../copy';

interface MenuState {
  x: number;
  y: number;
  /** 输入框里有没有选中：剪切/复制在没有选区时是死键，别让它看起来可点。 */
  hasSelection: boolean;
  /** 只读输入框：粘贴会静默失败。 */
  readOnly: boolean;
  /** 选中的正文（日志、报错详情）。和输入框走两套动作：这里只能复制。 */
  selection?: string;
}

/**
 * 右键菜单：全站不吃系统菜单，这一层是唯一的出口。
 *
 * 只有可编辑区域（输入框、文本框）才弹——那里"剪切/复制/粘贴/全选"是文本编辑语义，
 * 不给菜单等于把粘贴能力一起删了（玩家装游戏时第一件事就是粘贴链接）。其余地方右键
 * 什么都不弹：这套界面里没有任何"右键才有"的动作，弹一个空菜单比不弹更吵。
 *
 * 系统菜单在深色主题下尤其突兀：白底黑字、Windows 自己的圆角和阴影，出现在一块墨色
 * 纸面上像是从别的程序里裁下来贴上去的。
 */
export default function ContextMenuLayer() {
  const [menu, setMenu] = useState<MenuState | null>(null);
  const [pos, setPos] = useState<{ x: number; y: number } | null>(null);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onContext = (event: MouseEvent) => {
      event.preventDefault();
      const target = event.target as Element | null;
      const field = target?.closest?.('input, textarea') as
        | HTMLInputElement
        | HTMLTextAreaElement
        | null;
      if (!field) {
        // 正文（日志、报错详情）里的选中文字：系统菜单被我们全局干掉了，
        // 不给一个复制出口，等于把"把这段错误贴给作者"这条路一起删了。
        const selection = window.getSelection()?.toString().trim() ?? '';
        if (!selection) {
          setMenu(null);
          return;
        }
        setMenu({ x: event.clientX, y: event.clientY, hasSelection: true, readOnly: true, selection });
        setPos({ x: event.clientX, y: event.clientY });
        return;
      }
      const start = field.selectionStart ?? 0;
      const end = field.selectionEnd ?? 0;
      setMenu({
        x: event.clientX,
        y: event.clientY,
        hasSelection: end > start,
        readOnly: field.readOnly || field.disabled,
      });
      setPos({ x: event.clientX, y: event.clientY });
    };
    document.addEventListener('contextmenu', onContext);
    return () => document.removeEventListener('contextmenu', onContext);
  }, []);

  useEffect(() => {
    if (!menu) return;
    const close = (event: Event) => {
      const target = event.target as Element | null;
      // 点在菜单自己身上不算"点外面"。
      if (target?.closest?.('.ctx')) return;
      setMenu(null);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        // 菜单只吃自己的 Esc：不截住的话，壳那条「Esc 返回上一级」会顺手把页面退掉。
        event.preventDefault();
        event.stopPropagation();
      }
      setMenu(null);
    };
    const hide = () => setMenu(null);
    // 焦点离开输入框（Tab 走、对话框被关、输入框被卸载）也要收起：
    // 菜单留着而它作用的那个框已经没了，是很典型的"点了没反应"。
    const onFocus = (event: Event) => {
      const target = event.target as Element | null;
      if (target?.closest?.('.ctx')) return;
      setMenu(null);
    };
    document.addEventListener('mousedown', close, true);
    // 挂 window 捕获阶段：比 Modal 的 document 捕获监听更早拿到 Esc，菜单开着时只关菜单。
    window.addEventListener('keydown', onKey, true);
    document.addEventListener('focusin', onFocus, true);
    window.addEventListener('blur', hide);
    window.addEventListener('scroll', hide, true);
    return () => {
      document.removeEventListener('mousedown', close, true);
      window.removeEventListener('keydown', onKey, true);
      document.removeEventListener('focusin', onFocus, true);
      window.removeEventListener('blur', hide);
      window.removeEventListener('scroll', hide, true);
    };
  }, [menu]);

  // 贴着窗口右下角右键时，菜单要往里收，不能一半露在窗口外。
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !menu) return;
    const box = el.getBoundingClientRect();
    setPos({
      x: Math.max(8, Math.min(menu.x, window.innerWidth - box.width - 8)),
      y: Math.max(8, Math.min(menu.y, window.innerHeight - box.height - 8)),
    });
  }, [menu]);

  if (!menu || !pos) return null;

  /**
   * 全部走 `execCommand`：它对受控 input 与浏览器自己输入的行为一致，React 能正常收到
   * input 事件；手改 `value` 再派事件会和 React 的 value tracker 打架，输入框会显示旧值。
   */
  const run = (command: 'cut' | 'copy' | 'selectAll') => () => {
    document.execCommand(command);
    setMenu(null);
  };

  const paste = async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (text) document.execCommand('insertText', false, text);
    } catch {
      // 剪贴板被拒：不放系统菜单兜底，静默收起，Ctrl+V 仍然可用。
    }
    setMenu(null);
  };

  return (
    <div
      ref={ref}
      className="ctx"
      style={{ left: pos.x, top: pos.y }}
      // 点菜单项不能把焦点从输入框抢走，否则 execCommand 作用在 body 上，什么都不会发生。
      onMouseDown={(event) => event.preventDefault()}
      role="menu"
    >
      {menu.selection ? (
        <button
          type="button"
          className="ctx-item"
          role="menuitem"
          onClick={() => {
            // 复制的是文档选区本身；selection 只用来决定弹不弹这张纸。
            document.execCommand('copy');
            setMenu(null);
          }}
        >
          {copy.menu.copy}
          <kbd className="ctx-key">Ctrl+C</kbd>
        </button>
      ) : (
        <>
          <button
            type="button"
            className="ctx-item"
            role="menuitem"
            disabled={menu.readOnly || !menu.hasSelection}
            onClick={run('cut')}
          >
            {copy.menu.cut}
            <kbd className="ctx-key">Ctrl+X</kbd>
          </button>
          <button
            type="button"
            className="ctx-item"
            role="menuitem"
            disabled={!menu.hasSelection}
            onClick={run('copy')}
          >
            {copy.menu.copy}
            <kbd className="ctx-key">Ctrl+C</kbd>
          </button>
          <button
            type="button"
            className="ctx-item"
            role="menuitem"
            disabled={menu.readOnly}
            onClick={() => void paste()}
          >
            {copy.menu.paste}
            <kbd className="ctx-key">Ctrl+V</kbd>
          </button>
          <span className="ctx-rule" aria-hidden="true" />
          <button type="button" className="ctx-item" role="menuitem" onClick={run('selectAll')}>
            {copy.menu.selectAll}
            <kbd className="ctx-key">Ctrl+A</kbd>
          </button>
        </>
      )}
    </div>
  );
}
