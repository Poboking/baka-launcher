import { useEffect, useLayoutEffect, useRef, useState } from 'react';

export interface PickOption {
  value: string;
  label: string;
}

/**
 * 下拉选择。替掉 `<select>`：原生下拉是系统组件，展开的是一张 Windows 列表——
 * 白底、系统字体、系统高亮色，在这套墨线纸片里像另一个程序弹出来的。
 *
 * 键盘与原生下拉对齐：↑/↓ 开合并移动、Home/End 到头尾、Enter 选中、Esc 收起并把
 * 焦点还给触发键。选项少（实例名这类），不需要搜索框、不需要虚拟滚。
 */
export default function Pick({
  value,
  options,
  onChange,
  label,
}: {
  value: string;
  options: PickOption[];
  onChange: (value: string) => void;
  label: string;
}) {
  const [open, setOpen] = useState(false);
  const [dropUp, setDropUp] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const current = options.find((option) => option.value === value) ?? options[0];

  const items = () => Array.from(listRef.current?.querySelectorAll<HTMLButtonElement>('button') ?? []);

  const focusAt = (index: number) => {
    const list = items();
    if (list.length === 0) return;
    const target = ((index % list.length) + list.length) % list.length;
    list[target].focus();
  };

  const openList = (atEnd = false) => {
    setOpen(true);
    // 展开后再定位：列表还没挂载时拿不到它的高度。
    requestAnimationFrame(() => {
      const list = items();
      const selected = list.findIndex((item) => item.getAttribute('aria-selected') === 'true');
      focusAt(selected >= 0 ? selected : atEnd ? list.length - 1 : 0);
    });
  };

  // 贴着窗口下沿时要往上翻：否则最后几项被窗口裁掉，玩家只能盲选。
  useLayoutEffect(() => {
    if (!open) return;
    const trigger = triggerRef.current?.getBoundingClientRect();
    const list = listRef.current?.getBoundingClientRect();
    if (!trigger || !list) return;
    setDropUp(trigger.bottom + list.height + 8 > window.innerHeight && trigger.top > list.height + 8);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onDown = (event: MouseEvent) => {
      const target = event.target as Element | null;
      if (rootRef.current?.contains(target as Node | null)) return;
      setOpen(false);
    };
    document.addEventListener('mousedown', onDown, true);
    return () => document.removeEventListener('mousedown', onDown, true);
  }, [open]);

  return (
    <div className="pick" ref={rootRef}>
      <button
        ref={triggerRef}
        type="button"
        className="button ghost pick-trigger"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={label}
        onClick={() => {
          if (open) {
            setOpen(false);
            return;
          }
          // 鼠标点开也要把焦点送进列表：否则方向键/Esc 还留在触发键上，
          // Esc 会冒泡到壳里把页面退回上一级。
          openList(false);
        }}
        onKeyDown={(event) => {
          if (open) {
            if (event.key === 'Escape') {
              event.preventDefault();
              event.stopPropagation();
              setOpen(false);
              return;
            }
            if (
              event.key === 'ArrowDown' ||
              event.key === 'ArrowUp' ||
              event.key === 'Home' ||
              event.key === 'End'
            ) {
              event.preventDefault();
              const list = items();
              if (list.length === 0) return;
              if (event.key === 'Home') focusAt(0);
              else if (event.key === 'End') focusAt(list.length - 1);
              else focusAt(event.key === 'ArrowUp' ? list.length - 1 : 0);
            }
            return;
          }
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
            event.preventDefault();
            openList(event.key === 'ArrowUp');
          }
        }}
      >
        <span className="pick-label">{current?.label}</span>
        <svg className="pick-caret" viewBox="0 0 10 6" aria-hidden="true">
          <path d="M1 1l4 4 4-4" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
      {open && (
        <div
          ref={listRef}
          className={dropUp ? 'pick-list drop-up' : 'pick-list'}
          role="listbox"
          aria-label={label}
          onKeyDown={(event) => {
            const list = items();
            const index = list.indexOf(document.activeElement as HTMLButtonElement);
            if (event.key === 'ArrowDown') {
              event.preventDefault();
              focusAt(index + 1);
            } else if (event.key === 'ArrowUp') {
              event.preventDefault();
              focusAt(index - 1);
            } else if (event.key === 'Home') {
              event.preventDefault();
              focusAt(0);
            } else if (event.key === 'End') {
              event.preventDefault();
              focusAt(list.length - 1);
            } else if (event.key === 'Escape') {
              event.preventDefault();
              event.stopPropagation();
              setOpen(false);
              triggerRef.current?.focus();
            } else if (event.key === 'Tab') {
              // Tab 走出下拉 = 收起；焦点照常交给下一个控件。
              setOpen(false);
            }
          }}
        >
          {options.map((option) => (
            <button
              key={option.value}
              type="button"
              role="option"
              tabIndex={-1}
              aria-selected={option.value === value}
              className={option.value === value ? 'pick-item is-active' : 'pick-item'}
              onClick={() => {
                onChange(option.value);
                setOpen(false);
                triggerRef.current?.focus();
              }}
            >
              {option.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
