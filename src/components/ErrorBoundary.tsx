import { Component, type ErrorInfo, type ReactNode } from 'react';
import { copy } from '../copy';

interface State {
  error: Error | null;
}

/**
 * 渲染期兜底：任何未捕获异常都变成一句话 + 可折叠技术详情，而不是黑屏。
 *
 * 这一层只兜「视图崩了」；命令失败仍走 `store` 的错误面。
 */
export default class ErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('[launcher] 视图崩溃', error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="fatal">
        <div className="fatal-title">{copy.errors.generic}</div>
        <details className="detail" open>
          <summary>{copy.misc.details}</summary>
          <pre>{`${error.name}: ${error.message}\n\n${error.stack ?? ''}`}</pre>
        </details>
        <button className="button" onClick={() => this.setState({ error: null })}>
          {copy.actions.retry}
        </button>
      </div>
    );
  }
}
