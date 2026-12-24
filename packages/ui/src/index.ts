/**
 * `@meshlink/ui` —— meshlink 的跨平台界面层。
 *
 * 桌面端（apps/desktop）与安卓端（apps/android）共用同一套页面、路由与状态机；
 * 平台差异全部收敛到 {@link Bridge} 的实现里，本包不出现任何平台专有 API。
 *
 * 用法：
 * ```ts
 * import { createApp } from '@meshlink/ui'
 * import { createDesktopBridge } from './bridge'
 *
 * createApp(createDesktopBridge()).mount('#app')
 * ```
 */
import { createApp as createVueApp, type App, type Component } from 'vue'
import { createPinia } from 'pinia'
import RootApp from './App.vue'
import { createUiRouter } from './router'
import { bridgeKey, type Bridge } from './bridge'
import { installBridge } from './stores/mesh'
import { titleBarKey } from './titleBar'
import './styles/global.css'

/** 创建界面层应用时的可选项。 */
export interface UiAppOptions {
  /**
   * 平台自己的标题栏（桌面端用；不给就没有）。
   *
   * 标题栏要用平台的窗口 API（最小化 / 最大化 / 关闭），
   * 那些 API 只有具体平台才有 —— 所以组件由**各 App 自己提供**，
   * 界面层只负责把它渲染在内容区上面。
   */
  titleBar?: Component
}

/**
 * 创建界面层应用：装配 pinia、路由，并把平台桥接实现注入 `bridgeKey`。
 *
 * @param bridge 平台桥接实现（桌面端 / 安卓端各一份）。
 * @param options 可选项（平台标题栏）。
 */
export function createApp(bridge: Bridge, options: UiAppOptions = {}): App {
  const app = createVueApp(RootApp)
  app.use(createPinia())
  app.use(createUiRouter())
  app.provide(bridgeKey, bridge)
  app.provide(titleBarKey, options.titleBar ?? null)
  installBridge(bridge)
  return app
}

export { bridgeKey } from './bridge'
export { titleBarKey } from './titleBar'
export type { Bridge, Unlisten } from './bridge'

export { createUiRouter } from './router'

export {
  installBridge,
  setBridgeOverride,
  useMeshStore,
} from './stores/mesh'
export type { ActionResult, MeshState, MeshStore } from './stores/mesh'

export { useForwardStore } from './stores/forward'
export type { ForwardStore } from './stores/forward'

export { useNetworkStore } from './stores/network'
export type { NetworkStore } from './stores/network'

export { useDoctorStore } from './stores/doctor'
export type { DoctorStore } from './stores/doctor'

export { useThemeStore } from './stores/theme'
export type { ThemeMode, ThemeStore } from './stores/theme'

export { useRemoteStore } from './stores/remote'
export type { RemoteStore } from './stores/remote'

export { useUpdateStore } from './stores/update'
export type { UpdateStore } from './stores/update'

export {
  errorKindOf,
  errorMessageOf,
  isBridgeError,
  toBridgeError,
} from './api/types'

export {
  base64ToBytes,
  clampCursorPosition,
  CursorShapeCache,
  reconcileCursor,
  shapeDataUrl,
} from './api/cursor'
export type {
  Account,
  AccountInput,
  AccountNetwork,
  ApiEvent,
  ApiRequest,
  ApiResponse,
  BridgeCapabilities,
  BridgeError,
  BridgeErrorKind,
  DesktopHostCaps,
  DesktopSession,
  DesktopStatus,
  Device,
  DoctorCheck,
  DoctorReport,
  DoctorStatus,
  FirewallInfo,
  Forward,
  ForwardInput,
  RemoteCursorShape,
  RemoteCursorState,
  RemoteDesktopOpenInput,
  RemoteDesktopSetDisplayInput,
  RemoteDisplayMode,
  RemoteHostSettings,
  RemoteDesktopSession,
  RemoteFeedback,
  RemoteInputEvent,
  SpeedTestResult,
  Status,
  SupportBundle,
  TunStatus,
  UpdateInfo,
  UpdateProgress,
} from './api/types'

export {
  DEFAULT_LISTEN_ADDR,
  DEFAULT_TARGET_ADDR,
  parseSocketAddr,
} from './api/forward'
export type { SocketAddrResult } from './api/forward'

export { AVATAR_GRADIENTS, avatarGradient, avatarInitials } from './api/avatar'
export type { AvatarGradient } from './api/avatar'

export { BRAND_NAME, BRAND_TAGLINE } from './brand'

export {
  ALIAS_EMPTY_MESSAGE,
  ALIAS_MAX_LENGTH,
  aliasLength,
  clampAlias,
  toChars,
} from './api/alias'
export type { AliasResult } from './api/alias'

export { DEFAULT_ACCOUNT_SERVER, normalizeServer } from './api/defaults'

export { copyText } from './api/clipboard'

export {
  LINK_LABELS,
  OFFLINE_LABEL,
  ONLINE_LABEL,
  formatBytes,
  linkLabelOf,
  linkStateOf,
  rttLabelOf,
  sortDevices,
} from './api/device'
export type { LinkState } from './api/device'

export { ICON_PATHS } from './components/icons'
export type { IconName } from './components/icons'

export { default as AppIcon } from './components/AppIcon.vue'
export { default as BrandMark } from './components/BrandMark.vue'
export { default as AppNav } from './components/AppNav.vue'
export { default as AppShell } from './components/AppShell.vue'
export { default as CopyButton } from './components/CopyButton.vue'
export { default as DeviceAvatar } from './components/DeviceAvatar.vue'
export { default as DeviceItem } from './components/DeviceItem.vue'
export { default as DeviceStatusTags } from './components/DeviceStatusTags.vue'
export { default as EmptyState } from './components/EmptyState.vue'
export { default as SectionGroup } from './components/SectionGroup.vue'
