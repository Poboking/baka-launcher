/**
 * 右下角结果提示。纯展示：一条纸片、一句人话，点一下收走，4.5 秒自己走。
 *
 * 不拦点击（`pointer-events: none` 在容器上，只有纸条自己可点）：它不该挡住
 * 玩家正在做的事，尤其不该挡住他刚点过的那个按钮。
 *
 * 类名是 `toasts` / `toast` —— 与常驻的错误面 `notice` 分开。两者长得像，
 * 但一个是"刚才那件事的结果"（会自己走），一个是"现在这台机器有毛病"（要玩家关）。
 *
 * 工坊更新提醒是唯一的常驻纸条：它不进自动消失的 `notice` store，计数来自
 * `store/workshopUpdates`；点击只跳到工坊视图，不造模态流程。
 */
import { useEffect } from 'react';
import { dismissNotice, holdNotice, releaseNotice, useNotices } from '../store/notice';
import {
  initWorkshopUpdates,
  useWorkshopUpdates,
  workshopUpdateCount,
} from '../store/workshopUpdates';
import { copy, f } from '../copy';

export default function Notices({ onOpenWorkshop }: { onOpenWorkshop?: () => void }) {
  const { items } = useNotices();
  const workshop = useWorkshopUpdates();
  const workshopCount = workshopUpdateCount(workshop);

  // 启动只读宿主落盘结论并挂完成事件；不主动发起检查（冷启动零网络）。
  useEffect(() => {
    initWorkshopUpdates();
  }, []);

  if (items.length === 0 && workshopCount === 0) return null;

  return (
    <div className="toasts" role="status" aria-live="polite">
      {workshopCount > 0 && onOpenWorkshop && (
        <button
          type="button"
          className="toast is-info"
          onClick={onOpenWorkshop}
          aria-label={f(copy.notice.workshopUpdates, { count: workshopCount })}
        >
          {f(copy.notice.workshopUpdates, { count: workshopCount })}
        </button>
      )}
      {items.map((notice) => (
        <button
          key={notice.id}
          type="button"
          className={`toast is-${notice.tone}`}
          onClick={() => dismissNotice(notice.id)}
          // 读到一半条自己走掉，是这类提示最烦人的地方：手放上去就冻住。
          onMouseEnter={() => holdNotice(notice.id)}
          onMouseLeave={() => releaseNotice(notice.id, notice.text)}
          onFocus={() => holdNotice(notice.id)}
          onBlur={() => releaseNotice(notice.id, notice.text)}
        >
          {notice.text}
        </button>
      ))}
    </div>
  );
}
