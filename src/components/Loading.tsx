import { copy } from '../copy';

type Variant = 'plain' | 'library' | 'detail';

function Block({ className }: { className: string }) {
  return <span className={`skeleton-block ${className}`} aria-hidden="true" />;
}

/**
 * 视图/代码分割的占位。
 *
 * 首屏不转圈、不闪空白：给库和详情一个静态骨架，尺寸贴近真实内容，
 * 数据一到就替换，不靠「加载中」四个字撑住一整屏。
 */
export default function Loading({ variant = 'plain' }: { variant?: Variant }) {
  if (variant === 'library') {
    return (
      <div className="skeleton-view" role="status" aria-label={copy.dialog.loading}>
        <div className="skeleton-head">
          <Block className="skeleton-title" />
          <Block className="skeleton-sub" />
        </div>
        <div className="skeleton-cards">
          {[0, 1, 2].map((key) => (
            <div className="skeleton-card" key={key}>
              <Block className="skeleton-card-title" />
              <Block className="skeleton-line" />
              <Block className="skeleton-line short" />
              <div className="skeleton-actions">
                <Block className="skeleton-button" />
                <Block className="skeleton-button ghost" />
              </div>
            </div>
          ))}
        </div>
      </div>
    );
  }

  if (variant === 'detail') {
    return (
      <div className="skeleton-view detail" role="status" aria-label={copy.dialog.loading}>
        <div className="skeleton-head">
          <Block className="skeleton-title wide" />
          <Block className="skeleton-sub" />
        </div>
        <div className="skeleton-tabs">
          {[0, 1, 2, 3].map((key) => (
            <Block className="skeleton-tab" key={key} />
          ))}
        </div>
        <div className="skeleton-panel">
          <Block className="skeleton-line" />
          <Block className="skeleton-line" />
          <Block className="skeleton-line short" />
          <Block className="tall" />
        </div>
      </div>
    );
  }

  return <div className="loading">{copy.dialog.loading}</div>;
}
