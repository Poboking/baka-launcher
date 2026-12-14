import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  build: {
    rollupOptions: {
      output: {
        manualChunks(id: string) {
          if (!id.includes('node_modules')) return undefined;
          if (id.includes('@tauri-apps')) return 'vendor-tauri';
          // 弹簧库只服务换页/折叠/旋钮等交互，首屏库页不碰：不并入静态 vendor-react，
          // 交给动态 import 拆成按需加载的异步块。
          if (id.includes('@react-spring')) return undefined;
          if (id.includes('react')) return 'vendor-react';
          return 'vendor';
        },
      },
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    /**
     * 不监视 src-tauri：`target/` 里几十万个构建产物，chokidar 建索引要十几秒，
     * 期间 dev server 已经 listen 但对所有请求都不回包 —— 症状是白屏，容易被误读成渲染器卡死。
     * Rust 侧热重启归 tauri dev 自己管，vite 不需要看这些文件。
     */
    watch: {
      ignored: ['**/src-tauri/**', '**/dist/**', '**/copy/**', '**/.baka-debug/**'],
    },
  },
});
