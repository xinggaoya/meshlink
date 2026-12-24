package cn.meshlink.vpn

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import app.tauri.plugin.Channel
import app.tauri.plugin.JSObject
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * 建立 TUN 的结果。
 *
 * @property fd TUN 的文件描述符（**所有权交给 Rust**：Rust 关闭它就等于拆掉虚拟网卡）。
 * @property iface 虚拟网卡的接口名（`tun0` / `tun1`…；查不到就是 null）。
 */
class TunHandle(val fd: Int, val iface: String?)

/**
 * meshlink 的 VPN 服务。
 *
 * 它是系统 [VpnService] 的子类，负责：
 *
 * 1. 以前台服务运行（安卓 8 以后后台进程随时会被杀，VPN 必须常驻）；
 * 2. 建 TUN（`100.66.0.0/16`），把 fd 交给 Rust（tun-rs 直接 fd 模式）；
 * 3. 处理系统的撤销通知（`onRevoke`）——用户从系统设置里断开 VPN 时会走到这里，
 *    **并把这件事通知回 Rust**（否则界面还显示「在线」，数据却不通）。
 *
 * fd 的所有权在 `establish()` 交给 Rust 之后就不再由服务持有；
 * Rust 侧关闭 fd 即等于拆掉虚拟网卡。
 */
class MeshVpnService : VpnService() {

    companion object {
        const val TAG = "MeshVpnService"

        /** 通知渠道 id */
        const val CHANNEL_ID = "meshlink"

        /** 通知 id */
        const val NOTIFICATION_ID = 0x4d4c

        /** 显示在系统 VPN 列表里的名字 */
        const val SESSION_NAME = "meshlink"

        /** 虚拟网段：100.66.0.0/16 */
        const val VPN_ROUTE = "100.66.0.0"
        const val VPN_PREFIX = 16

        /** 等服务就绪的超时（毫秒） */
        private const val ACQUIRE_TIMEOUT_MS = 10_000L

        /** 正在跑的服务实例 */
        @Volatile
        private var instance: MeshVpnService? = null

        /**
         * 拿到服务实例，没有就拉起来。
         *
         * 注意：这个函数会等服务就绪，**不能在 UI 线程上调用**
         * （服务的 onCreate / onStartCommand 也跑在 UI 线程上，会死锁）。
         * 插件的命令都放在后台线程里调。
         *
         * **每次调用都是独立的等待**：就绪信号（latch）是**实例**上的字段，
         * 不是 companion 的静态字段 —— 并发 acquire 不会互相覆盖对方的等待。
         */
        @JvmStatic
        fun acquire(context: Context): MeshVpnService {
            repeat(3) {
                // 已经在跑就直接用（不重复拉起）
                synchronized(this) {
                    instance?.let { if (!it.stopping) return it }
                }
                val intent = Intent(context, MeshVpnService::class.java)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
                // 等实例就绪：等的是**这个实例自己的** latch
                val deadline = SystemClock.uptimeMillis() + ACQUIRE_TIMEOUT_MS
                while (SystemClock.uptimeMillis() < deadline) {
                    val svc = synchronized(this) { instance }
                    if (svc != null && !svc.stopping && svc.awaitReady(100)) {
                        return svc
                    }
                    Thread.sleep(50)
                }
                // 这一轮超时了（服务可能正在退出）→ 下一轮再来
                Log.w(TAG, "等 MeshVpnService 就绪超时，再试一轮")
            }
            throw IllegalStateException("MeshVpnService 启动失败")
        }

        /** 断开 TUN、撤掉前台通知并停掉服务。 */
        @JvmStatic
        fun release(context: Context) {
            val svc = instance
            svc?.markStopping()
            svc?.stopTun()
            svc?.stopForeground(Service.STOP_FOREGROUND_REMOVE)
            context.stopService(Intent(context, MeshVpnService::class.java))
        }
    }

    /** 本实例的「起来了」信号：每个实例一份（不共享、不覆盖）。 */
    private val ready = CountDownLatch(1)

    /** 服务正在退出（`release()` 之后到 `onDestroy` 之间）。 */
    @Volatile
    private var stopping = false

    /** 「系统撤销了 VPN」的回调通道（Rust 侧给的；没有就是 null）。 */
    @Volatile
    private var revokeChannel: Channel? = null

    /** TUN 的 fd，已经交给 Rust（-1 表示没有） */
    private var tunFd: Int = -1

    override fun onCreate() {
        super.onCreate()
        synchronized(this) {
            instance = this
        }
        stopping = false
        createChannel()
        startForeground(NOTIFICATION_ID, buildNotification())
        ready.countDown()
        Log.i(TAG, "前台服务已启动")
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
        // 用 startForegroundService 拉起来的话，每次都要重新 startForeground
        stopping = false
        startForeground(NOTIFICATION_ID, buildNotification())
        // 服务已经建过的时候不会再走 onCreate，这里放行等待方
        ready.countDown()
        return START_STICKY
    }

    /**
     * 系统撤销了 VPN（用户从系统设置里断开了）。
     *
     * **必须通知 Rust**：TUN 没了，Rust 侧的 IP 泵会死，
     * 而界面不能还显示「在线」——那是最难查的一种故障。
     */
    override fun onRevoke() {
        Log.w(TAG, "系统撤销了 VPN（用户断开了）")
        // 先通知、后清状态：stopTun() 会把回调通道一起清掉。
        notifyRevoked("VPN 已被系统断开")
        stopTun()
        super.onRevoke()
    }

    override fun onDestroy() {
        stopTun()
        synchronized(this) {
            if (instance === this) {
                instance = null
            }
        }
        ready.countDown()
        super.onDestroy()
    }

    /**
     * 建立 TUN，返回 fd 与网卡名。
     *
     * fd 的所有权交给调用方（Rust）：Rust 关闭它就等于拆掉虚拟网卡。
     *
     * @param revoke 「系统撤销了 VPN」的回调通道（Rust 侧给的；可空）。
     */
    fun establish(addr: String, prefix: Int, mtu: Int, revoke: Channel?): TunHandle {
        stopTun()
        // 建之前先记下现存的 tun 接口，建之后新出现的那个就是我们的
        // （安卓上 tun-rs 反查不到接口名，`leave()` → `join()` 之后还可能是 tun1）。
        val before = listTunIfaces()
        val builder = Builder()
            .setSession(SESSION_NAME)
            .addAddress(addr, prefix)
            .addRoute(VPN_ROUTE, VPN_PREFIX)
            .setMtu(mtu)
            .setBlocking(false)

        val pfd: ParcelFileDescriptor = builder.establish()
            ?: throw IllegalStateException("VpnService.Builder.establish() 返回 null")
        val fd = pfd.detachFd()
        tunFd = fd
        revokeChannel = revoke
        val iface = findTunIface(addr, before)
        Log.i(TAG, "TUN 已建立: addr=$addr/$prefix mtu=$mtu fd=$fd iface=$iface")
        return TunHandle(fd, iface)
    }

    /** 断开 TUN。fd 归 Rust 管，这里只清状态。 */
    fun stopTun() {
        if (tunFd >= 0) {
            Log.i(TAG, "TUN 已断开 (fd=$tunFd，由 Rust 侧关闭)")
            tunFd = -1
        }
        revokeChannel = null
    }

    /** 标记「正在退出」（`release()` 之后不要再拿这个实例干活）。 */
    fun markStopping() {
        stopping = true
    }

    /** 等这个实例就绪（最多 [timeoutMs] 毫秒）。 */
    private fun awaitReady(timeoutMs: Long): Boolean =
        ready.await(timeoutMs, TimeUnit.MILLISECONDS)

    /**
     * 通知 Rust：「VPN 被系统撤销了」。
     *
     * Rust 侧收到后把状态翻成「VPN 已被系统断开」，停泵、断 VPN。
     */
    private fun notifyRevoked(reason: String) {
        val channel = revokeChannel ?: return
        try {
            val payload = JSObject()
            payload.put("reason", reason)
            channel.send(payload)
            Log.i(TAG, "已通知 Rust：$reason")
        } catch (e: Throwable) {
            Log.w(TAG, "通知 Rust 失败", e)
        }
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                nm.createNotificationChannel(
                    NotificationChannel(
                        CHANNEL_ID,
                        "meshlink",
                        NotificationManager.IMPORTANCE_LOW
                    )
                )
            }
        }
    }

    private fun buildNotification(): Notification {
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        builder.setContentTitle("meshlink")
        builder.setContentText("虚拟网卡已就绪")
        builder.setSmallIcon(R.drawable.ic_meshlink_notification)
        builder.setOngoing(true)
        return builder.build()
    }

    /**
     * 列出系统里现存的 tun 接口名。
     *
     * **不能用 `/sys/class/net`**：安卓的 SELinux 不让普通应用读它
     * （`ls /sys/class/net` → Permission denied），
     * `/proc/net/dev` 也一样读不到。
     * `java.net.NetworkInterface` 走的是 `getifaddrs()` 系统调用，应用能调。
     */
    private fun listTunIfaces(): Set<String> {
        val names = LinkedHashSet<String>()
        try {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return names
            while (ifaces.hasMoreElements()) {
                val nif = ifaces.nextElement()
                if (!nif.name.startsWith("tun")) continue
                // 只要有 IPv4 地址的（`tunl0` 那种内核隧道没有地址）
                val addresses = nif.inetAddresses
                var hasV4 = false
                while (addresses.hasMoreElements()) {
                    if (addresses.nextElement() is Inet4Address) {
                        hasV4 = true
                        break
                    }
                }
                if (hasV4) names.add(nif.name)
            }
        } catch (e: Throwable) {
            Log.w(TAG, "枚举网卡失败", e)
        }
        return names
    }

    /**
     * 找出这张虚拟网卡的接口名。
     *
     * 1. **按地址找**：网卡的地址就是虚拟 IP（`100.66.x.x`），
     *    `NetworkInterface.getByInetAddress` 直接就能认出它；
     * 2. 退路：建网卡**新出现**的那个 tun 接口。
     *
     * 两个都要等一下：内核配地址可能比 `establish()` 返回慢一点。
     */
    private fun findTunIface(addr: String, before: Set<String>): String? {
        repeat(25) {
            try {
                val inet = InetAddress.getByName(addr)
                NetworkInterface.getByInetAddress(inet)?.let { return it.name }
            } catch (_: Throwable) {
                // 地址还没配好，再等等
            }
            Thread.sleep(20)
        }
        repeat(25) {
            val added = listTunIfaces() - before
            if (added.isNotEmpty()) {
                // 有多个就挑编号最小的（tun0 优先）
                return added.minByOrNull {
                    it.removePrefix("tun").toIntOrNull() ?: Int.MAX_VALUE
                }
            }
            Thread.sleep(20)
        }
        return null
    }
}
