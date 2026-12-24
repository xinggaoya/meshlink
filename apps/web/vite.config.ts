import { fileURLToPath, URL } from 'node:url'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import Components from 'unplugin-vue-components/vite'
import { NaiveUiResolver } from 'unplugin-vue-components/resolvers'

/**
 * Web 控制台（守护进程内置的浏览器界面）的构建配置。
 *
 * **开发端口不能是 1420** —— 那是 Tauri 桌面端的 devUrl 占着的。
 * 开发时这个前端要配一个代理：把 `/api` 转到守护进程的 Web 控制台端口。
 */
const DEV_PORT = 1421

export default defineConfig({
  plugins: [
    vue(),
    // @meshlink/ui 里的页面用的是 naive-ui 的 <n-xxx> 组件，
    // 消费方也要挂上自动导入插件（组件声明在 @meshlink/ui/src/components.d.ts）。
    Components({
      resolvers: [NaiveUiResolver()],
      dts: false,
    }),
  ],
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
      // 界面层以源码形式被引用：直接指向 @meshlink/ui 的入口。
      '@meshlink/ui': fileURLToPath(new URL('../../packages/ui/src/index.ts', import.meta.url)),
    },
  },
  optimizeDeps: {
    exclude: ['@meshlink/ui'],
  },
  server: {
    host: '127.0.0.1',
    port: DEV_PORT,
    strictPort: true,
    // 开发时前端在 1421，守护进程的 Web 控制台在 47831 —— 代理过去。
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:47831',
        changeOrigin: true,
      },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    chunkSizeWarningLimit: 1024,
  },
  clearScreen: false,
})
