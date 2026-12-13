import { useCallback, useRef, useState } from 'react';
import type { ReactElement } from 'react';

import { copy } from '../copy';
import Modal from './Modal';

type Mode = 'confirm' | 'prompt';

interface Options {
  /** 破坏性动作：确认键换成红纸，眼睛先于手指看到"这一下不可逆"。 */
  danger?: boolean;
  /** 输入框上限；不传按 60。 */
  maxLength?: number;
  /** 输入不能是空白（默认 true）。 */
  required?: boolean;
}

type Pending = Options & {
  mode: Mode;
  text: string;
  value: string;
  resolve: (value: string | null) => void;
};

export type Ask = {
  /** 确认：确定返回 true，取消（或 Esc / 点遮罩）返回 false。 */
  confirm: (text: string, options?: Options) => Promise<boolean>;
  /** 输入：确定返回文本，取消返回 null。 */
  prompt: (text: string, initial?: string, options?: Options) => Promise<string | null>;
  node: ReactElement | null;
};

/**
 * 应用内确认框 / 输入框。
 *
 * 不用 `window.confirm` / `window.prompt`：它们弹的是浏览器原生框（标题写着
 * tauri.localhost），字体、配色、圆角都不受控，和深色界面是两张皮；而且原生
 * 模态会冻结整个渲染进程，看不到后台任务在跑。
 *
 * 键盘约定：确认框默认焦点在「取消」（一记回车就把实例删掉太便宜），输入框默认
 * 全选、回车提交；空白输入就地报错，不静默地当取消处理。
 */
export function useAsk(): Ask {
  const [pending, setPending] = useState<Pending | null>(null);
  const [draft, setDraft] = useState('');
  const [error, setError] = useState<string | null>(null);
  // resolve 放在 ref 里：绝不能在 setState 的 updater 里发 promise 的回执——
  // StrictMode 会把 updater 跑两遍，那等于同一句确认被答应两次。
  const current = useRef<Pending | null>(null);

  const open = useCallback((next: Pending) => {
    // 上一张纸还没收走就又开一张：先把旧的那句当作取消回执，绝不能让它的
    // promise 永远悬着——那等于调用方一直 await 在一件再也不会发生的事上。
    const previous = current.current;
    current.current = next;
    previous?.resolve(null);
    setDraft(next.value);
    setError(null);
    setPending(next);
  }, []);

  const confirm = useCallback(
    (text: string, options?: Options) =>
      new Promise<boolean>((resolve) => {
        open({
          mode: 'confirm',
          text,
          value: '',
          ...options,
          resolve: (value) => resolve(value !== null),
        });
      }),
    [open],
  );

  const prompt = useCallback(
    (text: string, initial = '', options?: Options) =>
      new Promise<string | null>((resolve) => {
        open({ mode: 'prompt', text, value: initial, ...options, resolve });
      }),
    [open],
  );

  const settle = useCallback((value: string | null) => {
    const target = current.current;
    current.current = null;
    setPending(null);
    target?.resolve(value);
  }, []);

  const submit = useCallback(() => {
    if (!pending) return;
    if (pending.mode === 'confirm') {
      settle('');
      return;
    }
    const text = draft.trim();
    if (pending.required !== false && !text) {
      setError(copy.dialog.required);
      return;
    }
    settle(text);
  }, [draft, pending, settle]);

  const node = pending ? (
    <Modal variant="ask" label={pending.text} onClose={() => settle(null)}>
      <p className="ask-text">{pending.text}</p>
      {pending.mode === 'prompt' && (
        <>
          <input
            className="ask-input"
            value={draft}
            autoFocus
            maxLength={pending.maxLength ?? 60}
            aria-invalid={error !== null}
            onChange={(event) => {
              setDraft(event.target.value);
              if (error) setError(null);
            }}
            onFocus={(event) => event.target.select()}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault();
                event.stopPropagation();
                submit();
              }
            }}
          />
          {error && (
            <p className="ask-error" role="alert">
              {error}
            </p>
          )}
        </>
      )}
      <div className="ask-actions">
        <button className="button ghost" onClick={() => settle(null)}>
          {copy.dialog.cancel}
        </button>
        <button
          className={pending.danger ? 'button danger-solid' : 'button primary'}
          onClick={submit}
        >
          {copy.dialog.ok}
        </button>
      </div>
    </Modal>
  ) : null;

  return { confirm, prompt, node };
}
