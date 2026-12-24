/**
 * Web 控制台入口。
 *
 * 界面层全部来自 @meshlink/ui（桌面端 / 安卓端 / Web 端共用），
 * 这里只负责注入 Web 桥接实现。
 */
import { createApp } from '@meshlink/ui'
import { createWebBridge } from './bridge'
import './styles/global.css'

createApp(createWebBridge()).mount('#app')
