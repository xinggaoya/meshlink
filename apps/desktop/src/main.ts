/**
 * 桌面端入口。
 *
 * 界面层全部来自 @meshlink/ui（桌面端与安卓端共用），这里只负责：
 * 1. 注入桌面端桥接实现（Tauri 命令 / 事件）
 * 2. 注入桌面端自己的窗口标题栏
 * 3. 挂载应用
 */
import { createApp } from '@meshlink/ui'
import { createDesktopBridge } from './bridge'
import TitleBar from './components/TitleBar.vue'
import './styles/global.css'

createApp(createDesktopBridge(), { titleBar: TitleBar }).mount('#app')
