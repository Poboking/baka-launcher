import { useEffect, useRef, useState } from 'react';

export interface PickOption {
  value: string;
  label: string;
}

/**
 * 下拉选择。替掉 `<select>`：原生下拉是系统组件，展开的是一张 Windows 列表——
 * 白底、系统字体、系统高亮色，在这套墨线纸片里像另一个程序弹出来的。
 *
 * 选项少（实例名这类），不需要搜索框、不需要虚拟滚。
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
  const rootRef = useRef<HTMLDivElement>(null);
  const current = options.find((option) => option.value === value) ?? options[0];

  useEffect(() => {
    if (!open) return;
    const onDown = (event: MouseEvent) => {
      const target = event.target as Element | null;
      if (rootRef.current?.contains(target as Node | null)) return;
      setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDown, true);
    document.addEventListener('keydown', onKey, true);
    return () => {
      document.removeEventListener('mousedown', onDown, true);
      document.removeEventListener('keydown', onKey, true);
    };
  }, [open]);

  return (
    <div className="pick" ref={rootRef}>
      <button
        type="button"
        className="button ghost pick-trigger"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={label}
        onClick={() => setOpen((was) => !was)}
      >
        <span className="pick-label">{current?.label}</span>
        <svg className="pick-caret" viewBox="0 0 10 6" aria-hidden="true">
          <path d="M1 1l4 4 4-4" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
      {open && (
        <div className="pick-list" role="listbox" aria-label={label}>
          {options.map((option) => (
            <button
              key={option.value}
              type="button"
              role="option"
              aria-selected={option.value === value}
              className={option.value === value ? 'pick-item is-active' : 'pick-item'}
              onClick={() => {
                onChange(option.value);
                setOpen(false);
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
