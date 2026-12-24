import { fileURLToPath, URL } from 'node:url'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import Components from 'unplugin-vue-components/vite'
import { NaiveUiResolver } from 'unplugin-vue-components/resolvers'

// 安卓端的 dev server 端口是 1421，避开桌面端的 1420：
// 两个 App 可能同时开着。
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
    port: DEV_PORT,
    strictPort: true,
    host: '0.0.0.0',
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
  envPrefix: ['VITE_', 'TAURI_'],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    sourcemap: false,
  },
  clearScreen: false,
})
