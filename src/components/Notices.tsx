/**
 * 右下角结果提示。纯展示：一条纸片、一句人话，点一下收走，4.5 秒自己走。
 *
 * 不拦点击（`pointer-events: none` 在容器上，只有纸条自己可点）：它不该挡住
 * 玩家正在做的事，尤其不该挡住他刚点过的那个按钮。
 */
import { dismissNotice, useNotices } from '../store/notice';

export default function Notices() {
  const { items } = useNotices();
  if (items.length === 0) return null;

  return (
    <div className="notices" role="status" aria-live="polite">
      {items.map((notice) => (
        <button
          key={notice.id}
          type="button"
          className={`notice is-${notice.tone}`}
          onClick={() => dismissNotice(notice.id)}
        >
          {notice.text}
        </button>
      ))}
    </div>
  );
}
