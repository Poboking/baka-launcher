/**
 * 最小化动画的**页面侧**：只剩一条退路，不碰任何像素。
 *
 * 动画本身在宿主里画（`src-tauri/src/host/genie.rs` + `platform/overlay.rs`）：
 * 位图不出进程，逐帧 `UpdateLayeredWindow` 直接交给 DWM。这里之所以敢这么薄，
 * 是因为实测把位图递给渲染器要走一条 60 MB/s 的通道（15 MB 要 224 ms），
 * 而绘制本身只要 0.2 ms/帧 —— 让渲染器参与，纯属把最贵的一步请回来。
 *
 * 页面上**不能**做任何按下反馈式的变形：宿主那一帧是把窗口内容整屏抄下来的，
 * 页面上缩小 0.4% 会被一起抄进位图，覆盖层接管后就永远回不来了。
 * 按下时的回应交给按钮自己的按下态。
 */

/** 抓不到位图时的替身动画：让整页朝任务栏塌缩一小段。 */
const FALLBACK_CLASS = 'baka-genie-collapse';

/** 替身动画的收尾监听是否已经挂上（重复最小化时不要叠加监听器）。 */
let collapseArmed = false;

/**
 * 抓图失败 / 宿主没接管时的退路。
 *
 * 玩家点了最小化，如果窗口是"啪一下没了"，他会怀疑自己点错了或者程序崩了；
 * 给一段 220 ms 的就地塌缩（整页缩向任务栏那一侧、同时淡出），至少让人确认
 * "是我点的、它走了"。这一段不需要位图，纯 CSS，永远不会失败。
 */
export async function collapseMinimize(): Promise<void> {
  ensureStyle();
  if (!document.getElementById('root')) return;
  document.documentElement.classList.add(FALLBACK_CLASS);
  await nextFrame();
  await new Promise<void>((resolve) => {
    window.setTimeout(resolve, 220);
  });
  // 类**不在这里撤**：紧接着窗口就最小化了，撤早一帧就会闪回一整屏。
  // 等它回来（焦点 / 尺寸变化）再撤，兜底 4 s —— 那时代码已经缩在任务栏里，
  // 删类也不会被看见。
  if (collapseArmed) return;
  collapseArmed = true;
  const clear = () => {
    collapseArmed = false;
    document.documentElement.classList.remove(FALLBACK_CLASS);
    window.removeEventListener('focus', clear);
    window.removeEventListener('resize', clear);
    window.clearTimeout(timer);
  };
  const timer = window.setTimeout(clear, 4000);
  window.addEventListener('focus', clear);
  window.addEventListener('resize', clear);
}

/** 替身动画与回来的淡入样式（只注射一次）。 */
function ensureStyle(): void {
  if (document.getElementById('baka-genie-style')) return;
  const style = document.createElement('style');
  style.id = 'baka-genie-style';
  style.textContent = `
    /* 没有位图时的替身：朝任务栏那头塌缩并淡出，纯 CSS，不可能失败。 */
    html.${FALLBACK_CLASS} #root {
      transform: scale(0.06) translateY(18%);
      transform-origin: 50% 100%;
      opacity: 0;
      transition:
        transform 220ms cubic-bezier(0.45, 0, 0.9, 1),
        opacity 200ms ease-in;
    }
    /* 从任务栏点回来时淡入 140 ms，比"啪一下全亮"体面。 */
    #root {
      transition: opacity 140ms ease-out, transform 160ms cubic-bezier(0.4, 0, 0.2, 1);
      transform-origin: 50% 50%;
    }
    @media (prefers-reduced-motion: reduce) {
      #root {
        transition: none;
        transform: none;
      }
    }
  `;
  document.head.appendChild(style);
}

/**
 * 等一帧，但**不等死**。
 *
 * 只靠 `requestAnimationFrame` 是有风险的：窗口被完全遮挡 / 正在被系统收走时，回调
 * 可能一直不来。这里它后面紧跟着的是一次真正的窗口最小化——rAF 卡住就等于"替身动画
 * 播完了，窗口还留在屏幕上"，玩家只看到一张缩没了的纸，最小化按钮等于失灵。
 * 类已经同步挂上了，CSS 过渡会在下一次提交里自己跑，兜底定时器到点就往下走。
 */
const FRAME_WAIT_MS = 60;

function nextFrame(): Promise<void> {
  return new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      resolve();
    };
    requestAnimationFrame(finish);
    window.setTimeout(finish, FRAME_WAIT_MS);
  });
}
