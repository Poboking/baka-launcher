/**
 * 图标：手写 24 格内联 SVG，不引图标库。
 *
 * 引一套图标包为六个图形多背几十 KB 启动成本，不划算；这里只画用得上的，
 * 统一 1.6 描边、currentColor，跟着文字色走，主题切换不需要第二份资源。
 */
type Props = { size?: number; className?: string };

function Svg({ size = 18, className, children }: Props & { children: React.ReactNode }) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {children}
    </svg>
  );
}

/** 更新：向下箭头落进托盘（"取回一个新版本"）。 */
export function IconUpdate(props: Props) {
  return (
    <Svg {...props}>
      <path d="M12 3v10" />
      <path d="M8 9.5 12 13.5 16 9.5" />
      <path d="M4 16v2.5A1.5 1.5 0 0 0 5.5 20h13A1.5 1.5 0 0 0 20 18.5V16" />
    </Svg>
  );
}

/** 库：三层叠片，重心在下。 */
export function IconLibrary(props: Props) {
  return (
    <Svg {...props}>
      <path d="M12 3 3 8l9 5 9-5-9-5Z" />
      <path d="M3 12.5 12 17.5l9-5" />
      <path d="M3 16.8 12 21.8l9-5" />
    </Svg>
  );
}

/** 工坊：包裹。 */
export function IconWorkshop(props: Props) {
  return (
    <Svg {...props}>
      <path d="M20.5 7.8v8.4a1.4 1.4 0 0 1-.72 1.23l-7 3.9a1.4 1.4 0 0 1-1.4 0l-7-3.9a1.4 1.4 0 0 1-.72-1.23V7.8" />
      <path d="m3.7 7.8 7.6-4.2a1.4 1.4 0 0 1 1.4 0l7.6 4.2-8.3 4.6-8.3-4.6Z" />
      <path d="M12 12.4V21" />
    </Svg>
  );
}

/** 任务：三行清单。 */
export function IconTasks(props: Props) {
  return (
    <Svg {...props}>
      <path d="M4 6.5h3.2M4 12h3.2M4 17.5h3.2" />
      <path d="M10.6 6.5H20M10.6 12H20M10.6 17.5H16" />
    </Svg>
  );
}

/** 返回。 */
export function IconBack(props: Props) {
  return (
    <Svg {...props}>
      <path d="M14.5 5.5 8 12l6.5 6.5" />
    </Svg>
  );
}

export function IconSun(props: Props) {
  return (
    <Svg {...props}>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2.6v2.2M12 19.2v2.2M4.2 12H2M22 12h-2.2M6.3 6.3 4.8 4.8M19.2 19.2l-1.5-1.5M17.7 6.3l1.5-1.5M4.8 19.2l1.5-1.5" />
    </Svg>
  );
}

export function IconMoon(props: Props) {
  return (
    <Svg {...props}>
      <path d="M20 14.5A8.2 8.2 0 0 1 9.5 4 8.4 8.4 0 1 0 20 14.5Z" />
    </Svg>
  );
}

/** 午夜：半明半暗的圆。 */
export function IconMoonNight(props: Props) {
  return (
    <Svg {...props}>
      <circle cx="12" cy="12" r="8.4" />
      <path d="M12 3.6a8.4 8.4 0 0 0 0 16.8Z" fill="currentColor" stroke="none" opacity="0.5" />
    </Svg>
  );
}

/** 跟随系统：显示器。 */
export function IconMonitor(props: Props) {
  return (
    <Svg {...props}>
      <rect x="2.8" y="4" width="18.4" height="12.4" rx="1.8" />
      <path d="M9 20h6M12 16.4V20" />
    </Svg>
  );
}
