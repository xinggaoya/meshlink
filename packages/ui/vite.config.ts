import { fileURLToPath, URL } from 'node:url'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import Components from 'unplugin-vue-components/vite'
import { NaiveUiResolver } from 'unplugin-vue-components/resolvers'

/**
 * `@meshlink/ui` 的构建配置。
 *
 * 这个包以「源码包」的形式被各 App 直接引用（消费方通过 alias 指向 src/index.ts），
 * 因此这里的库构建只是可选产物：把界面层打成一份 ESM，便于非 pnpm 的消费方使用。
 */
export default defineConfig({
  plugins: [
    vue(),
    Components({
      resolvers: [NaiveUiResolver()],
      dts: 'src/components.d.ts',
    }),
  ],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    lib: {
      entry: fileURLToPath(new URL('./src/index.ts', import.meta.url)),
      formats: ['es'],
      fileName: 'index',
    },
    rollupOptions: {
      // 运行时依赖由消费方提供（peerDependencies）。
      external: ['vue', 'vue-router', 'pinia', 'naive-ui'],
    },
    cssCodeSplit: false,
  },
  clearScreen: false,
})
