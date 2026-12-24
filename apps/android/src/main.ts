/**
 * 安卓端入口。
 *
 * 界面层（页面 / 路由 / store）来自共享包 `@meshlink/ui`，
 * 平台差异全在 `bridge.ts` 里。
 */
import { createApp } from '@meshlink/ui'
import { createAndroidBridge } from './bridge'

createApp(createAndroidBridge()).mount('#app')
