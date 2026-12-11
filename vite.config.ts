import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  build: {
    /**
     * 分包只按「变更频率」切，不按目录切。
     * React/Tauri API 一版不换就不该被改一行业务代码顶掉缓存；
     * 视图本来就 lazy，各自成 chunk。这样主包只剩壳与文案，涨不动。
     */
    rollupOptions: {
      output: {
        manualChunks(id: string) {
          if (!id.includes('node_modules')) return undefined;
          if (id.includes('@tauri-apps')) return 'vendor-tauri';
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
