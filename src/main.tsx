import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import App from './App';
import ErrorBoundary from './components/ErrorBoundary';
import { ThemeProvider } from './theme/ThemeProvider';
import { syncWindowBackground } from './theme/window';
import './design/tokens.css';
import './styles.css';

/**
 * 浏览器调试（`?mock=1`）要在 React 挂载**之前**把假宿主装好，否则第一次 invoke 已经出去了。
 * 生产构建里 `import.meta.env.DEV` 是字面 false，整段被摇掉，不会进主包。
 */
async function boot() {
  if (import.meta.env.DEV && new URLSearchParams(location.search).has('mock')) {
    const { installMock } = await import('./dev/mock');
    installMock();
  }

  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <ErrorBoundary>
        <ThemeProvider>
          <App />
        </ThemeProvider>
      </ErrorBoundary>
    </StrictMode>,
  );

  /**
   * 窗口在 tauri.conf 里是 `visible:false`：等 React 首帧真正画到屏幕上再 show。
   * 双 rAF 是关键——单帧回调还在提交阶段，屏幕上仍然什么都没有。
   * show 走宿主命令而不是 `@tauri-apps/api/window`：那 16 KB 不值得进主包。
   * 失败不管：Rust 侧 1 s 兜底会把它显示出来。
   */
  requestAnimationFrame(() => {
    requestAnimationFrame(() => {
      // 先让宿主把窗口底色换成当前主题再 show：否则浅色主题的第一帧是深色底。
      void syncWindowBackground().then(() => invoke('launcher_window_ready').catch(() => {}));
    });
  });
}

void boot();
