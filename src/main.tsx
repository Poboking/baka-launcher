import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import App from './App';
import ErrorBoundary from './components/ErrorBoundary';
import { ThemeProvider } from './theme/ThemeProvider';
import { currentBackground } from './desktop/window-appearance';
import { initLocale } from './copy/locale';
import { collectStartupPerf, markStartup } from './lib/startup-perf';
import './design/tokens.css';
import './styles.css';
import './design/motion.css';

markStartup('js_entry');

/**
 * 浏览器调试（`?mock=1`）要在 React 挂载**之前**把假宿主装好，否则第一次 invoke 已经出去了。
 * 生产构建里 `import.meta.env.DEV` 是字面 false，整段被摇掉，不会进主包。
 */
async function boot() {
  markStartup('boot_start');
  if (import.meta.env.DEV && new URLSearchParams(location.search).has('mock')) {
    const { installMock } = await import('./dev/mock');
    installMock();
  }
  // 首帧前加载目标语言字典：避免先闪一帧默认语言，也让懒加载视图首次执行即可读到当前语言。
  await initLocale();

  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <ErrorBoundary>
        <ThemeProvider>
          <App />
        </ThemeProvider>
      </ErrorBoundary>
    </StrictMode>,
  );
  markStartup('render_called');

  /**
   * 握手：底色 + show 放进同一条命令，避免两次 IPC 之间窗口先露旧底色。
   * 双 rAF 只是"提交已完成"的近似信号；真正的兜底在宿主（超时 show），
   * 那是故障保护，不是正常启动流程的一环。
   */
  requestAnimationFrame(() => {
    markStartup('raf1');
    requestAnimationFrame(() => {
      markStartup('raf2');
      markStartup('ready_invoke');
      // 批次在 invoke 入参求值时采集，故只含发出前的标记；ack 不回采。
      void invoke('launcher_window_ready', {
        background: currentBackground(),
        perf: collectStartupPerf(),
      }).catch(() => {});
    });
  });
}

void boot();
