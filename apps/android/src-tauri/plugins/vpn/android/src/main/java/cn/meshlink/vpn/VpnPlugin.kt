package cn.meshlink.vpn

import android.app.Activity
import android.net.VpnService
import android.os.Build
import android.provider.Settings
import android.util.Log
import android.view.ViewGroup
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.net.Inet4Address
import java.net.NetworkInterface
import java.util.concurrent.Executors

@InvokeArg
internal class EstablishArgs {
    lateinit var addr: String
    var prefix: Int = MeshVpnService.VPN_PREFIX
    var mtu: Int = 1420

    /**
     * 「系统撤销了 VPN」的回调通道。
     *
     * Rust 侧传的是 `tauri::ipc::Channel` 序列化后的字符串（`"__CHANNEL__:<id>"`），
     * Jackson 认得这个格式，会把它变成一个能往 Rust 推消息的 [Channel]。
     */
    var revoke: Channel? = null
}

/** 建网卡参数里**不带**回调通道的版本（通道解析不了时的退路）。 */
@InvokeArg
internal class EstablishArgsNoChannel {
    lateinit var addr: String
    var prefix: Int = MeshVpnService.VPN_PREFIX
    var mtu: Int = 1420
}

@InvokeArg
internal class ProtectArgs {
    var fd: Int = -1
}

/**
 * Rust ↔ Kotlin 的桥。
 *
 * Rust 侧通过 `run_mobile_plugin` 调用这里的四个 `@Command` 方法。
 * 类名和包名必须和 Rust 侧 `register_android_plugin("cn.meshlink.vpn", "VpnPlugin")` 对上。
 */
@TauriPlugin
class VpnPlugin(private val activity: Activity) : Plugin(activity) {

    companion object {
        const val TAG = "MeshVpnPlugin"

        /**
         * 跑阻塞动作的线程池。
         *
         * `protect` 每个 socket 都要调一次（池式打洞会开几十条通道），
         * 每次都 `Thread {}` 会把线程数打爆；线程池会复用空闲线程。
         */
        private val worker = Executors.newCachedThreadPool()
    }

    /**
     * 弹系统的 VPN 授权框。
     *
     * 已经授权过时 `VpnService.prepare` 返回 null，直接当成功。
     */
    @Command
    fun vpn_prepare(invoke: Invoke) {
        try {
            val intent = VpnService.prepare(activity)
            if (intent == null) {
                Log.i(TAG, "vpn_prepare: 已经授权过了")
                val ret = JSObject()
                ret.put("prepared", true)
                invoke.resolve(ret)
            } else {
                Log.i(TAG, "vpn_prepare: 弹系统授权框")
                startActivityForResult(invoke, intent, "onVpnPrepareResult")
            }
        } catch (e: Throwable) {
            Log.e(TAG, "vpn_prepare 失败", e)
            invoke.reject("vpn_prepare 失败: ${e.message}")
        }
    }

    @ActivityCallback
    fun onVpnPrepareResult(invoke: Invoke, result: ActivityResult) {
        val ok = result.resultCode == Activity.RESULT_OK
        Log.i(TAG, "vpn_prepare 结果: ${if (ok) "已授权" else "被拒绝"}")
        val ret = JSObject()
        ret.put("prepared", ok)
        invoke.resolve(ret)
    }

    /**
     * 给界面补上系统栏的安全区。
     *
     * 目标 SDK 35+ 的应用默认**边到边**显示：内容会画到状态栏/导航栏底下。
     * 共享界面层（`@meshlink/ui`）是不带安全区 padding 的（桌面上没有状态栏），
     * 所以这里按系统栏的 inset 给根视图加 padding ——
     * 不然顶部的标题行（「离开网络」那个按钮）会被状态栏盖住，点不到。
     *
     * 放在这里是因为这是本工程里唯一一份**手写**的安卓代码
     * （`gen/` 下的文件是 `tauri android init` 生成的，会被覆盖）。
     */
    override fun load(webView: WebView) {
        super.load(webView)
        val root = activity.findViewById<ViewGroup>(android.R.id.content) ?: return
        ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars())
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            insets
        }
        ViewCompat.requestApplyInsets(root)
    }

    /**
     * 建立 TUN，把 fd 与网卡名交回 Rust。
     *
     * 拉服务 + 等 `onCreate` 会占住线程，而服务的 `onCreate` 也跑在 UI 线程上，
     * 所以这里必须放到后台线程，否则死锁。
     */
    @Command
    fun vpn_establish(invoke: Invoke) {
        val args = parseEstablishArgs(invoke)
        worker.execute {
            try {
                val service = MeshVpnService.acquire(activity)
                val handle = service.establish(args.addr, args.prefix, args.mtu, args.revoke)
                Log.i(TAG, "vpn_establish: fd=${handle.fd} iface=${handle.iface}")
                val ret = JSObject()
                ret.put("fd", handle.fd)
                handle.iface?.let { ret.put("iface", it) }
                invoke.resolve(ret)
            } catch (e: Throwable) {
                Log.e(TAG, "vpn_establish 失败", e)
                invoke.reject("vpn_establish 失败: ${e.message}")
            }
        }
    }

    /**
     * 解析建网卡的参数。
     *
     * 「撤销通知通道」那一项解析不了（通道格式不对 / Rust 侧没给）就退回去：
     * 建网卡不能因为「少一条通知」而失败（Rust 侧还有别的兜底信号）。
     */
    private fun parseEstablishArgs(invoke: Invoke): EstablishArgs {
        return try {
            invoke.parseArgs(EstablishArgs::class.java)
        } catch (e: Throwable) {
            Log.w(TAG, "撤销通知通道解析不了，退回「没有通道」的版本", e)
            val plain = invoke.parseArgs(EstablishArgsNoChannel::class.java)
            EstablishArgs().also {
                it.addr = plain.addr
                it.prefix = plain.prefix
                it.mtu = plain.mtu
            }
        }
    }

    /** 断开 TUN、停掉前台服务。 */
    @Command
    fun vpn_stop(invoke: Invoke) {
        try {
            MeshVpnService.release(activity)
            Log.i(TAG, "vpn_stop: 已断开")
            invoke.resolve()
        } catch (e: Throwable) {
            Log.e(TAG, "vpn_stop 失败", e)
            invoke.reject("vpn_stop 失败: ${e.message}")
        }
    }

    /**
     * 让 socket 绕开自己的 TUN。
     *
     * meshlink 自己的 UDP socket 必须调，否则发出去的包会被自己的虚拟网卡绕回来。
     *
     * `VpnService.protect(int)` 在 SDK 里是实例方法（不是 static），所以得有一个
     * VpnService 实例；服务没起来时现拉一个，因此放到后台线程（服务的 onCreate
     * 也跑在 UI 线程上，在 UI 线程上等会死锁）。
     */
    /**
     * 本机的**真实设备名**（用户认得出来的那个）。
     *
     * 安卓上 `hostname()` 是空的 → 以前设备名退化成节点 ID，
     * 设备列表里显示的是「node.a3f94208…」这种没人认得的串。
     *
     * 按下面的顺序取（第一个非空的）：
     * 1. `Settings.Global.DEVICE_NAME`（API 25+）：
     *    用户在「设置 → 关于手机 → 设备名称」里设的名字；
     * 2. 蓝牙名：设备列表里显示的那个名字；
     * 3. 厂商 + 型号：「Xiaomi 14」这种；
     * 4. 空串（Rust 侧再退回节点 ID）。
     */
    @Command
    fun device_name(invoke: Invoke) {
        val ret = JSObject()
        ret.put("name", deviceName())
        invoke.resolve(ret)
    }

    /** 取本机的真实设备名（见 [device_name]）。 */
    private fun deviceName(): String {
        val resolver = activity.contentResolver
        // 键名用**字面量**而不是 `Settings.Global.DEVICE_NAME` 常量：
        // 那个常量是 API 25 才加的，编译期 SDK 版本不够时就编译不过；
        // 键名本身是稳定的，低版本上取不到也只是返回 null。
        val global = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N_MR1) {
                Settings.Global.getString(resolver, "device_name")
            } else {
                null
            }
        }.getOrNull()?.trim()
        if (!global.isNullOrEmpty()) return global

        // 蓝牙名同理（键名 `bluetooth_name`，API 31 才有这个键，取不到就跳过）。
        val bluetooth = runCatching {
            Settings.Secure.getString(resolver, "bluetooth_name")
        }.getOrNull()?.trim()
        if (!bluetooth.isNullOrEmpty()) return bluetooth

        val maker = Build.MANUFACTURER?.trim().orEmpty()
        val model = Build.MODEL?.trim().orEmpty()
        return listOf(maker, model).filter { it.isNotEmpty() }.joinToString(" ")
    }

    /**
     * 本机的**局域网 IPv4 地址**（走 `NetworkInterface` 枚举）。
     *
     * ## 为什么需要它（2026-11-26 修的真 bug）
     *
     * 安卓 11+（Target SDK 35）的 SELinux **拦掉了 `if_addrs` 的 Netlink 调用**：
     * Rust 侧 `if_addrs::get_if_addrs()` 只能拿到 `127.0.0.1`。
     * ⇒ 全部局域网 IPv4 地址丢失 ⇒ **同一个 Wi-Fi 下的两台设备也没法直连**
     * （只能绕公网打洞；两边都在对称 NAT 后面时就是「永远连不上」）。
     *
     * `NetworkInterface.getNetworkInterfaces()` 走的是 `getifaddrs()` 系统调用，
     * **普通应用能调**（MeshVpnService 里已经在用它找 TUN 接口名了）。
     *
     * ## 为什么用字节自己判断（而不是 `InetAddress` 的那些方法）
     *
     * `isLoopbackAddress` / `isLinkLocalAddress` / `isSiteLocalAddress` /
     * `isAnyLocalAddress` 在 Android 的 `android.jar` 里是**隐藏 API**
     * （编译直接报 `Unresolved reference`）。
     * `getAddress()`（原始字节）是公开 API，所以自己判。
     *
     * **要留下「站点本地地址」**（10/8、172.16/12、192.168/16）——
     * 那些**正是我们要的局域网地址**（同 Wi-Fi 直连靠它们）。
     * 只排掉：回环（127/8）、链路本地（169.254/16）、未指定（0/8），
     * 以及 meshlink 自己的虚拟网段（100.66.0.0/16）。
     */
    @Command
    fun local_addresses(invoke: Invoke) {
        val ret = JSObject()
        ret.put("addresses", localIpv4Addresses())
        invoke.resolve(ret)
    }

    /** 枚举本机的局域网 IPv4 地址（见 [local_addresses]）。 */
    private fun localIpv4Addresses(): List<String> {
        val out = LinkedHashSet<String>()
        try {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return out.toList()
            while (ifaces.hasMoreElements()) {
                val nif = ifaces.nextElement()
                if (nif.isLoopback || !nif.isUp) continue
                val addresses = nif.inetAddresses
                while (addresses.hasMoreElements()) {
                    val addr = addresses.nextElement()
                    if (addr !is Inet4Address) continue
                    // 原始字节（`getAddress()` 是公开 API；那几个 `isXxx` 不是）。
                    val bytes = addr.address ?: continue
                    if (bytes.size != 4) continue
                    val b0 = bytes[0].toInt() and 0xff
                    val b1 = bytes[1].toInt() and 0xff
                    val b2 = bytes[2].toInt() and 0xff
                    val b3 = bytes[3].toInt() and 0xff
                    // 回环 / 链路本地 / 未指定：不能当直连候选。
                    if (b0 == 127 || (b0 == 169 && b1 == 254) || b0 == 0) continue
                    // meshlink 自己的虚拟网段（100.66.0.0/16）：
                    // 那个地址**要穿过隧道**才到得了对端，
                    // 把它当「直连候选」会让打洞选它 → 隧道里套隧道 → 全丢。
                    if (b0 == 100 && b1 == 66) continue
                    out.add("$b0.$b1.$b2.$b3")
                }
            }
        } catch (e: Throwable) {
            Log.w(TAG, "枚举本机地址失败", e)
        }
        return out.toList()
    }

    @Command
    fun protect(invoke: Invoke) {
        val args = invoke.parseArgs(ProtectArgs::class.java)
        worker.execute {
            var ok = false
            try {
                val service = MeshVpnService.acquire(activity)
                ok = service.protect(args.fd)
            } catch (e: Throwable) {
                Log.w(TAG, "protect 失败", e)
            }
            Log.i(TAG, "protect(fd=${args.fd}) = $ok")
            val ret = JSObject()
            ret.put("ok", ok)
            invoke.resolve(ret)
        }
    }
}
