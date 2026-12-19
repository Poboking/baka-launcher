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

/** 冰蓝（默认）：六出雪片，跟应用图标同一枚。 */
export function IconSnow(props: Props) {
  return (
    <Svg {...props}>
      <path d="M12 2.8v18.4M4 7.4l16 9.2M20 7.4 4 16.6" />
      <path d="M9.4 4.6 12 7.2l2.6-2.6M9.4 19.4 12 16.8l2.6 2.6" />
      <path d="M5.1 9.6 8.6 9l-.6-3.5M18.9 14.4 15.4 15l.6 3.5M5.1 14.4 8.6 15l-.6 3.5M18.9 9.6 15.4 9l.6-3.5" />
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

/** 设置：齿轮。外圈六齿，内圈留一圈纸——18 px 上还能一眼读出"齿轮"而不是"太阳"。 */
export function IconGear(props: Props) {
  return (
    <Svg {...props}>
      <path
        d="M19.4 13.2a7.7 7.7 0 0 0 0-2.4l2-1.5-2-3.4-2.3.9a7.6 7.6 0 0 0-2-1.2L14.7 3h-4l-.4 2.5a7.6 7.6 0 0 0-2 1.2L6 5.8 4 9.2l2 1.5a7.7 7.7 0 0 0 0 2.4l-2 1.5 2 3.4 2.3-.9a7.6 7.6 0 0 0 2 1.2l.4 2.5h4l.4-2.5a7.6 7.6 0 0 0 2-1.2l2.3.9 2-3.4-2-1.5Z"
      />
      <circle cx="12" cy="12" r="2.8" />
    </Svg>
  );
}

/** 选中：对勾。 */
export function IconCheck(props: Props) {
  return (
    <Svg {...props}>
      <path d="m5 12.6 4.5 4.4L19 7.6" />
    </Svg>
  );
}

/** 详情：信息圆标（ⓘ）。 */
export function IconInfo(props: Props) {
  return (
    <Svg {...props}>
      <circle cx="12" cy="12" r="8.6" />
      <path d="M12 11.2v4.8" />
      <circle cx="12" cy="7.9" r="1" fill="currentColor" stroke="none" />
    </Svg>
  );
}

/** 进入详情：右向折角。 */
export function IconChevronRight(props: Props) {
  return (
    <Svg {...props}>
      <path d="m9.5 5.5 6.5 6.5-6.5 6.5" />
    </Svg>
  );
}

/** 折叠：折角。`open` 时由 CSS 转 180°（旋转归 transform，不另画一只向上的）。 */
export function IconChevron(props: Props) {
  return (
    <Svg {...props}>
      <path d="m7 10 5 5 5-5" />
    </Svg>
  );
}

/** 云朵：网盘与登录型来源。 */
export function IconCloud(props: Props) {
  return (
    <Svg {...props}>
      <path d="M7.4 18.5h9.3a4 4 0 0 0 .7-7.95A5.6 5.6 0 0 0 6.7 10.2a4.2 4.2 0 0 0 .7 8.3Z" />
    </Svg>
  );
}

/** 钥匙：需要登录的网盘。 */
export function IconKey(props: Props) {
  return (
    <Svg {...props}>
      <circle cx="7.5" cy="15.5" r="3.4" />
      <path d="m10 13 8.3-8.3" />
      <path d="m15 8 2.2 2.2M12.5 10.5l1.8 1.8" />
    </Svg>
  );
}

/** 链接：免登录直链/蓝奏解析。 */
export function IconLink(props: Props) {
  return (
    <Svg {...props}>
      <path d="M10.2 13.8a4 4 0 0 0 5.7 0l2.5-2.5a4 4 0 0 0-5.7-5.7l-1.4 1.4" />
      <path d="M13.8 10.2a4 4 0 0 0-5.7 0l-2.5 2.5a4 4 0 0 0 5.7 5.7l1.4-1.4" />
    </Svg>
  );
}

/** 下载：箭头落向底轨。 */
export function IconDownload(props: Props) {
  return (
    <Svg {...props}>
      <path d="M12 4v10.5" />
      <path d="m8.2 10.8 3.8 3.8 3.8-3.8" />
      <path d="M5 19.5h14" />
    </Svg>
  );
}

/** 提醒：三角形感叹号，用于版本过旧与失败提示。 */
export function IconAlert(props: Props) {
  return (
    <Svg {...props}>
      <path d="M12 4.2 3.6 19h16.8L12 4.2Z" />
      <path d="M12 9.6v4.6" />
      <circle cx="12" cy="16.5" r="0.9" fill="currentColor" stroke="none" />
    </Svg>
  );
}

/** 刷新：单圈回转箭头。 */
export function IconRefresh(props: Props) {
  return (
    <Svg {...props}>
      <path d="M19.5 12a7.5 7.5 0 1 1-2.2-5.3" />
      <path d="M19.5 4.8v4h-4" />
    </Svg>
  );
}

/** 关闭/取消：叉。 */
export function IconClose(props: Props) {
  return (
    <Svg {...props}>
      <path d="m6.5 6.5 11 11M17.5 6.5l-11 11" />
    </Svg>
  );
}

/* --------------------------- 项目与联系 --------------------------- */

/**
 * 项目地址：一只猫头。
 *
 * GitHub 的吉祥物是猫，但不描那张官方剪影——24 格里那张剪影只剩一团黑，
 * 而且它的版权形态不该被抄。这里画成描线的小猫脸：耳朵两只、眼睛两颗点、一条笑弧，
 * 20 px 上还认得出是猫，也正好接上这套墨线语言。
 */
export function IconCat(props: Props) {
  return (
    <Svg {...props}>
      <ellipse cx="12" cy="13.6" rx="6.5" ry="5.9" />
      <path d="M6.1 10.7 5.6 5.2l4.5 2.2" />
      <path d="M17.9 10.7 18.4 5.2l-4.5 2.2" />
      <circle cx="9.7" cy="12.9" r="1.05" fill="currentColor" stroke="none" />
      <circle cx="14.3" cy="12.9" r="1.05" fill="currentColor" stroke="none" />
      <path d="M10.5 15.9q1.5 1.2 3 0" />
    </Svg>
  );
}

/**
 * QQ 群：一只企鹅。
 *
 * 圆身、两只鳍、一片白肚、缩成三角的喙——QQ 的那只就是这副样子，不需要写出 logo。
 * 喙与眼睛用实色：这颗小三角若是描线，在 18 px 上会变成第三条横线，反而不像嘴。
 */
export function IconPenguin(props: Props) {
  return (
    <Svg {...props}>
      <ellipse cx="12" cy="12.9" rx="5.7" ry="7.3" />
      <path d="M6.5 14.4c-.8 1.6-.5 3.1.9 4.1" />
      <path d="M17.5 14.4c.8 1.6.5 3.1-.9 4.1" />
      <path d="M9 14.4c0 3 1.3 4.9 3 4.9s3-1.9 3-4.9" />
      <path d="M10.4 11.3 12 10.2l1.6 1.1-1.6 1Z" fill="currentColor" stroke="none" />
      <circle cx="9.8" cy="8.9" r="0.95" fill="currentColor" stroke="none" />
      <circle cx="14.2" cy="8.9" r="0.95" fill="currentColor" stroke="none" />
    </Svg>
  );
}

/**
 * 项目 Star：一颗五角星。
 *
 * 实心由 `filled` 控制：未支持时是描线（和旁边两颗图标同一套墨线语言），
 * 点过 Star 之后才填实——这是关于卡上唯一需要"状态"的图标。
 */
export function IconStar({ filled = false, ...props }: Props & { filled?: boolean }) {
  return (
    <Svg {...props}>
      <path
        d="M12 3.4 14.6 9l6.1.6-4.6 4 1.4 6L12 16.5 6.5 19.6l1.4-6-4.6-4L9.4 9 12 3.4Z"
        fill={filled ? 'currentColor' : 'none'}
      />
    </Svg>
  );
}

/* ------------------------------ 窗口按钮 ------------------------------ */

/**
 * 标题栏按钮的图形按 Windows 的几何画：10 格、方形端帽、1.15 描边。
 *
 * 不跟正文图标共用 24 格 + 1.6：那套在 10 px 上会糊成一团，而窗口按钮是
 * 玩家每天按十几次的东西，形状必须一眼分得清。
 */
function Glyph({ children }: { children: React.ReactNode }) {
  return (
    <svg
      width="10"
      height="10"
      viewBox="0 0 10 10"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.15}
      strokeLinecap="square"
      aria-hidden="true"
      focusable="false"
    >
      {children}
    </svg>
  );
}

export function IconWinMinimize() {
  return (
    <Glyph>
      <path d="M1.5 5h7" />
    </Glyph>
  );
}

export function IconWinMaximize() {
  return (
    <Glyph>
      <rect x="1.7" y="1.7" width="6.6" height="6.6" />
    </Glyph>
  );
}

export function IconWinRestore() {
  return (
    <Glyph>
      <path d="M3.4 3.4V1.7h4.9v4.9H6.6" />
      <rect x="1.7" y="3.4" width="4.9" height="4.9" />
    </Glyph>
  );
}

export function IconWinClose() {
  return (
    <Glyph>
      <path d="M1.9 1.9 8.1 8.1M8.1 1.9 1.9 8.1" />
    </Glyph>
  );
}

/** 进全屏：四角往外张。 */
export function IconFullscreen(props: Props) {
  return (
    <Svg size={14} {...props}>
      <path d="M9 4.5H4.5V9" />
      <path d="M15 4.5h4.5V9" />
      <path d="M15 19.5h4.5V15" />
      <path d="M9 19.5H4.5V15" />
    </Svg>
  );
}

/** 退全屏：四角往回收。 */
export function IconFullscreenExit(props: Props) {
  return (
    <Svg size={14} {...props}>
      <path d="M4.5 9h4.5V4.5" />
      <path d="M19.5 9H15V4.5" />
      <path d="M19.5 15H15v4.5" />
      <path d="M4.5 15H9v4.5" />
    </Svg>
  );
}
