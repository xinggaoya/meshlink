import { createRouter, createWebHashHistory, type Router } from 'vue-router'
import AssistPage from '../pages/AssistPage.vue'
import DeviceDetailPage from '../pages/DeviceDetailPage.vue'
import RemoteDesktopPage from '../pages/RemoteDesktopPage.vue'
import DevicesPage from '../pages/DevicesPage.vue'
import DiagnosticsPage from '../pages/DiagnosticsPage.vue'
import LoginPage from '../pages/LoginPage.vue'
import ProfilePage from '../pages/ProfilePage.vue'
import { useMeshStore } from '../stores/mesh'

/**
 * 创建界面层路由（Tauri / WebView 下走 hash 路由）。
 *
 * 每个 App 各自持有一份 router 实例，避免多实例共享同一份路由状态。
 *
 * 路由跟着账号状态走：没有账号（`logged_out`）时一律停在登录页，
 * 有账号才进主界面。状态由 store 判定（`Status.logged_in`）。
 */
export function createUiRouter(): Router {
  const router = createRouter({
    history: createWebHashHistory(),
    routes: [
      { path: '/', redirect: '/devices' },
      { path: '/devices', name: 'devices', component: DevicesPage },
      { path: '/devices/:id', name: 'device', component: DeviceDetailPage },
      {
        path: '/devices/:id/remote',
        name: 'remote',
        component: RemoteDesktopPage,
      },
      { path: '/assist', name: 'assist', component: AssistPage },
      { path: '/me', name: 'me', component: ProfilePage },
      { path: '/diagnostics', name: 'diagnostics', component: DiagnosticsPage },
      { path: '/login', name: 'login', component: LoginPage },
    ],
  })

  router.beforeEach(async (to) => {
    try {
      const store = useMeshStore()
      if (store.state === 'loading') {
        await store.refresh()
      }
      if (store.state === 'logged_out' && to.name !== 'login') {
        return { name: 'login' }
      }
    } catch {
      /* 桥接不可用时放行，由页面自己显示错误状态 */
    }
    return true
  })

  return router
}
