/**
 * 平台标题栏的注入键。
 *
 * 桌面端有自己的窗口标题栏（用 Tauri 的窗口 API），
 * 安卓端没有 —— 所以这个组件由**各 App 自己提供**，
 * 界面层只负责把它渲染在内容区上面。
 */
import type { Component, InjectionKey } from 'vue'

/** 标题栏组件（`null` = 没有标题栏）。 */
export const titleBarKey: InjectionKey<Component | null> = Symbol('meshlink:title-bar')
