import { f } from '../copy';
import { libraryCopy } from '../copy/library';
import type { KoujouManualState } from '../lib/koujouManual';

/**
 * 手动安装就绪说明：卡片、详情、任务中心共用，保证状态、原因、保存位置与下一步一致。
 * 只负责展示；打开目录与重试入口由所在页面提供。
 */
export default function ManualInstallNotice({
  state,
  compact = false,
}: {
  state: KoujouManualState;
  compact?: boolean;
}) {
  const copy = libraryCopy.koujou;
  if (!state.ready) return null;
  if (compact) {
    return (
      <p className="manual-notice is-compact">
        {state.required ? copy.manualRequiredShort : copy.manualSuccessShort}
      </p>
    );
  }
  return (
    <div
      className={`manual-notice${state.succeeded ? ' is-ready' : ''}`}
      data-testid="manual-install-notice"
    >
      {state.required && state.reason && (
        <p className="manual-notice-reason">
          {f(copy.manualReason, { reason: state.reason })}
        </p>
      )}
      <p className="manual-notice-hint">{copy.manualFilesKept}</p>
      {state.dir && (
        <p className="manual-notice-dir">
          <span className="manual-notice-label">{copy.manualSavedTo}</span>
          <code title={state.dir}>{state.dir}</code>
        </p>
      )}
      <p className="manual-notice-steps">{copy.manualNextSteps}</p>
    </div>
  );
}