import { useCallback, useEffect, useState } from 'react';
import type { ReactElement } from 'react';

import { copy } from '../copy';

type Pending = {
  mode: 'confirm' | 'prompt';
  text: string;
  value: string;
  resolve: (value: string | null) => void;
};

export type Ask = {
  /** 确认：确定返回 true，取消（或 Esc / 点遮罩）返回 false。 */
  confirm: (text: string) => Promise<boolean>;
  /** 输入：确定返回文本，取消返回 null。 */
  prompt: (text: string, initial?: string) => Promise<string | null>;
  node: ReactElement | null;
};

/**
 * 应用内确认框 / 输入框。
 *
 * 不用 `window.confirm` / `window.prompt`：它们弹的是浏览器原生框（标题写着
 * tauri.localhost），字体、配色、圆角都不受控，和深色界面是两张皮；而且原生
 * 模态会冻结整个渲染进程，看不到后台任务在跑。
 *
 * 用法：
 * ```tsx
 * const ask = useAsk();
 * if (!(await ask.confirm(copy.x.confirm))) return;
 * const name = await ask.prompt(copy.detail.renamePrompt, item.name);
 * ...
 * return <div>{...}{ask.node}</div>;
 * ```
 */
export function useAsk(): Ask {
  const [pending, setPending] = useState<Pending | null>(null);
  const [draft, setDraft] = useState('');

  const open = useCallback((next: Omit<Pending, 'resolve'> & { resolve: Pending['resolve'] }) => {
    setDraft(next.value);
    setPending(next);
  }, []);

  const confirm = useCallback(
    (text: string) =>
      new Promise<boolean>((resolve) => {
        open({
          mode: 'confirm',
          text,
          value: '',
          resolve: (value) => resolve(value !== null),
        });
      }),
    [open],
  );

  const prompt = useCallback(
    (text: string, initial = '') =>
      new Promise<string | null>((resolve) => {
        open({ mode: 'prompt', text, value: initial, resolve });
      }),
    [open],
  );

  const settle = useCallback((value: string | null) => {
    setPending((current) => {
      current?.resolve(value);
      return null;
    });
  }, []);

  // Esc = 取消。Enter 交给按钮自己（焦点默认在「取消」）：确认框背后都是删除、
  // 卸载这类不可逆动作，一个回车就动手太便宜了。
  useEffect(() => {
    if (!pending) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        settle(null);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [pending, settle]);

  const node = pending ? (
    <div className="ask-backdrop" onClick={() => settle(null)}>
      <div
        className="ask"
        role="dialog"
        aria-modal="true"
        onClick={(event) => event.stopPropagation()}
      >
        <p className="ask-text">{pending.text}</p>
        {pending.mode === 'prompt' && (
          <input
            className="ask-input"
            value={draft}
            autoFocus
            maxLength={60}
            onChange={(event) => setDraft(event.target.value)}
            onFocus={(event) => event.target.select()}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault();
                event.stopPropagation();
                settle(draft);
              }
            }}
          />
        )}
        <div className="ask-actions">
          <button
            className="button ghost"
            autoFocus={pending.mode === 'confirm'}
            onClick={() => settle(null)}
          >
            {copy.dialog.cancel}
          </button>
          <button
            className="button primary"
            autoFocus={pending.mode === 'prompt'}
            onClick={() => settle(pending.mode === 'prompt' ? draft : '')}
          >
            {copy.dialog.ok}
          </button>
        </div>
      </div>
    </div>
  ) : null;

  return { confirm, prompt, node };
}
