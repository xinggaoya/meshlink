/**
 * 客户端默认值（唯一实现处）。
 *
 * 内置账号服务器地址写死在这里，界面层各页面与各平台桥接层都从这里取，
 * 不要在别的文件里再抄一份。
 */

/**
 * 默认账号服务器地址（账号 API）。
 *
 * 默认指向本机 `https://127.0.0.1:8443`（本地开发用）；用户要自建服务器时
 * 在「自建服务器」里改成自己的地址（`https://host:port`）。
 */
export const DEFAULT_ACCOUNT_SERVER = 'https://127.0.0.1:8443'

/**
 * 归一化用户填的服务器地址。
 *
 * 留空（只有空白）→ 空串：后端约定「空串 = 用内置服务器」。
 * 其它 → 去首尾空白后的原值（自建服务器地址）。
 */
export function normalizeServer(raw: string): string {
  return raw.trim()
}
