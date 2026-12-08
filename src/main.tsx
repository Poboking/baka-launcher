import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import App from './App';
import ErrorBoundary from './components/ErrorBoundary';
import './styles.css';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <ErrorBoundary>
      <App />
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
    void invoke('launcher_window_ready');
  });
});
