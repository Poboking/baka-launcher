import { copy } from '../copy';

type Variant = 'plain' | 'library' | 'detail';

function Block({ className }: { className: string }) {
  return <span className={`skeleton-block ${className}`} aria-hidden="true" />;
}

export default function Loading({ variant = 'plain' }: { variant?: Variant }) {
  if (variant === 'library') {
    return (
      <div className="skeleton-view" role="status" aria-label={copy.dialog.loading}>
        <div className="skeleton-head">
          <Block className="skeleton-title" />
          <Block className="skeleton-sub" />
        </div>
        <div className="skeleton-rows">
          {[0, 1, 2, 3].map((key) => (
            <div className="skeleton-row" key={key}>
              <span className="skeleton-mark" aria-hidden="true" />
              <div className="skeleton-lines">
                <Block className="skeleton-card-title" />
                <Block className="skeleton-line short" />
              </div>
              <Block className="skeleton-button" />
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

  return (
    <div className="loading" role="status">
      {copy.dialog.loading}
    </div>
  );
}
