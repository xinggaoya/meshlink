//! 真虚拟网卡（TUN）：把系统网络栈的 IP 包接进 meshlink。
//!
//! 这一层是 [`crate::tun::PacketIo`] 的**真**实现。
//! 上一轮的 [`crate::tun::MemoryIo`] 是一对内存「网线」（给测试用），
//! 这一层的 [`TunIo`] 背后是操作系统**真的**虚拟网卡：
//!
//! | 平台 | 底层 | 网卡名 |
//! |---|---|---|
//! | Windows | WinTun（`wintun.dll`） | 传入的 `name`（网卡别名，如 `meshlink`） |
//! | macOS | utun | **系统分配**（`utun0`、`utun1`…），`name` 只当日志用 |
//! | Linux | `/dev/net/tun` | 传入的 `name`（如 `meshlink0`），内核分配时是 `tun0`… |
//! | 安卓 | `VpnService` 给的 fd | **调用方给**（Kotlin 侧前后对比 `/sys/class/net` 找新出现的那个） |
//!
//! 底层是 [`tun_rs`] 这个 crate（Windows / macOS / Linux / 安卓都支持）。
//!
//! ## 路由不归这一层管
//!
//! 网卡建好之后**不要**在这里加路由：由上层调 [`crate::router::add_cidr_route`]，
//! 「哪条路由走虚拟网卡」是守护进程那一轮的决策。
//!
//! ## 权限
//!
//! * Windows：**管理员**权限，机器上还要有 WinTun 驱动。
//!   `scripts/fetch-wintun.ps1` 会把 `wintun.dll` 放到 `target\debug\` 与 `target\release\`，
//!   本模块会去 exe 旁边找它（发行时它就躺在 exe 旁边）。
//! * Linux / macOS：root 权限（`/dev/net/tun` / utun socket）。
//!
//! ## 为什么 `open` 是 async
//!
//! 建设备这一步必须在 **tokio 运行时里**做（Unix 上 tun-rs 拿 fd 注册到 reactor），
//! 所以 `open` 是 async 的：函数体在第一次被 poll 时才跑，那已经在运行时里了。

use std::io;

/// `Ipv4Addr` 只在「能自己建网卡」的平台上用得上（见下面 `DeviceBuilder` 的 cfg）。
#[cfg(any(
    target_os = "windows",
    all(target_os = "linux", not(target_env = "ohos")),
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "illumos",
))]
use std::net::Ipv4Addr;

use async_trait::async_trait;
use tun_rs::AsyncDevice;

/// tun-rs 能**自己建**网卡的平台（`DeviceBuilder` 只在这些平台上有）。
///
/// 安卓不在其中：安卓的 TUN fd 是 `VpnService` 给的，只能用 `TunIo::from_fd` 接管。
#[cfg(any(
    target_os = "windows",
    all(target_os = "linux", not(target_env = "ohos")),
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "illumos",
))]
use tun_rs::DeviceBuilder;

use crate::error::{Error, Result};
use crate::tun::PacketIo;

/// 一块真的虚拟网卡。
///
/// 收发的是**完整的 IP 包**（含 IPv4 头），一次 [`PacketIo::recv`] 一个包、
/// 一次 [`PacketIo::send`] 一个包。
///
/// ```no_run
/// # #[cfg(feature = "tun")]
/// # async fn f() -> meshlink_core::Result<()> {
/// use std::net::Ipv4Addr;
/// use meshlink_core::tun::tun_io::TunIo;
/// use meshlink_core::tun::PacketIo;   // recv/send 是 trait 方法，要引入 trait
///
/// // 建一块 100.66.0.1/16 的虚拟网卡
/// let io = TunIo::open("meshlink", Ipv4Addr::new(100, 66, 0, 1), 16, 1400).await?;
/// // 路由由上层加（Windows 传 ifindex、Unix 传设备名）
/// meshlink_core::router::add_cidr_route(
///     (Ipv4Addr::new(100, 66, 0, 0), 16),
///     &io.route_target(),
/// )?;
///
/// let mut buf = [0u8; 1500];
/// let n = io.recv(&mut buf).await?; // 一个完整的 IP 包
/// # let _ = n;
/// # Ok(())
/// # }
/// ```
pub struct TunIo {
    /// tun-rs 的异步设备句柄（Windows 是 WinTun，macOS 是 utun，Linux 是 `/dev/net/tun`）。
    dev: AsyncDevice,
    /// 网卡**实际**名字（Windows 是网卡别名，macOS 是 `utunN`，Linux 是 `tunN`）。
    name: String,
    /// Windows 的接口索引（`route add` 的「接口」列认的是它，不是别名）。
    #[cfg(target_os = "windows")]
    if_index: u32,
}

impl TunIo {
    /// 开一块虚拟网卡。
    ///
    /// * `name`：Windows 是网卡别名（`meshlink`）；Linux 是设备名（`meshlink0`，最长 15 字符）；
    ///   macOS 上 utun 的名字由**系统分配**，`name` 只当日志用。
    /// * `addr` / `prefix_len`：给网卡配的 IPv4 地址与前缀长度。
    /// * `mtu`：MTU。
    ///
    /// 建好之后**没有**加路由 —— 路由由上层调 [`crate::router::add_cidr_route`]。
    ///
    /// 退出时网卡还在（Windows 上 WinTun 驱动保留，网卡别名保留）；
    /// 要「用完即删」用 [`TunIo::open_ephemeral`]。
    ///
    /// 需要管理员（Windows）/ root（Unix）权限。
    #[cfg(any(
        target_os = "windows",
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "illumos",
    ))]
    pub async fn open(name: &str, addr: Ipv4Addr, prefix_len: u8, mtu: usize) -> Result<Self> {
        Self::open_inner(name, addr, prefix_len, mtu, false)
    }

    /// 开一块虚拟网卡，**退出时把它从系统里删掉**（自检程序用这个）。
    ///
    /// * Windows：调 `WintunDeleteDriver`，把 WinTun 驱动和它建的网卡一起卸掉
    ///   （`ipconfig` 里不留残留）。
    /// * Unix：网卡本来就是内核对象，fd 一关就没了，这个参数没有实际影响。
    #[cfg(any(
        target_os = "windows",
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "illumos",
    ))]
    pub async fn open_ephemeral(
        name: &str,
        addr: Ipv4Addr,
        prefix_len: u8,
        mtu: usize,
    ) -> Result<Self> {
        Self::open_inner(name, addr, prefix_len, mtu, true)
    }

    /// 真干活的实现（`open` / `open_ephemeral` 都走这儿）。
    #[cfg(any(
        target_os = "windows",
        all(target_os = "linux", not(target_env = "ohos")),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "illumos",
    ))]
    fn open_inner(
        name: &str,
        addr: Ipv4Addr,
        prefix_len: u8,
        mtu: usize,
        remove_on_drop: bool,
    ) -> Result<Self> {
        if prefix_len > 32 {
            return Err(Error::Other(format!(
                "前缀长度不合法：/{prefix_len}（最大 32）"
            )));
        }
        let mtu = u16::try_from(mtu)
            .map_err(|_| Error::Other(format!("MTU 不合法：{mtu}（最大 65535）")))?;

        // **有些平台不重新赋值它**（macOS：utun 的名字由系统分配），
        // 那边的 `mut` 就是多余的 → 单独放行这个 lint。
        #[allow(unused_mut)]
        let mut builder = DeviceBuilder::new().mtu(mtu);

        #[cfg(target_os = "windows")]
        {
            // WinTun：网卡别名就是 name；wintun.dll 用**绝对路径**给（tun-rs 按相对路径找）。
            let dll = wintun_dll_path();
            builder = builder.name(name).with(|opt| {
                opt.wintun_file(dll.clone());
                opt.delete_driver(remove_on_drop);
            });
        }

        #[cfg(target_os = "linux")]
        {
            // Linux：设备名就是 name（最长 15 字符，超了 tun-rs 会报错）。
            builder = builder.name(name);
        }

        #[cfg(target_os = "macos")]
        {
            // macOS：utun 的名字必须是 `utunN`（N 是系统分配的编号），
            // 传别的名字 tun-rs 直接报错，所以这里不传 name。
            let _ = name;
        }

        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            // 其它 Unix（安卓等）：先只把网卡建出来。
            let _ = name;
        }

        #[cfg(not(target_os = "windows"))]
        {
            // 非 Windows：网卡本来就是内核对象，fd 一关就没了，
            // 没有「把驱动卸掉」这回事。
            let _ = remove_on_drop;
        }

        let dev = builder
            .ipv4(addr, prefix_len, None)
            .build_async()
            .map_err(|e| Error::Other(format!("建虚拟网卡失败（{name}）：{e}")))?;

        let dev_name = dev
            .name()
            .map_err(|e| Error::Other(format!("查虚拟网卡名字失败：{e}")))?;

        #[cfg(target_os = "windows")]
        let if_index = dev
            .if_index()
            .map_err(|e| Error::Other(format!("查虚拟网卡接口索引失败：{e}")))?;

        Ok(TunIo {
            dev,
            name: dev_name,
            #[cfg(target_os = "windows")]
            if_index,
        })
    }

    /// 接管一个**已经打开**的 TUN fd（安卓 `VpnService` / iOS `PacketTunnelProvider` 给的）。
    ///
    /// 移动端不能自己建 TUN（tun-rs 的 `DeviceBuilder` 在安卓上没有），
    /// fd 是系统给的，只能接管。
    /// 接管之后这个 fd 归 [`TunIo`] 所有（drop 时关掉 —— 那也就等于拆掉虚拟网卡）。
    ///
    /// * `fd`：系统给的 TUN fd。安卓上是 `VpnService.Builder.establish()` 拿到的
    ///   `ParcelFileDescriptor.detachFd()`（Rust 侧从这之后就拥有它了）。
    /// * `mtu`：MTU。**安卓上用不上**：tun-rs 的安卓后端没有 `set_mtu`，
    ///   MTU 是 Kotlin 侧 `VpnService.Builder.setMtu()` 设的（这里只记一条日志）。
    ///
    /// # 安卓上的注意事项
    ///
    /// * fd 是**非阻塞**的（Kotlin 侧 `setBlocking(false)`）；tun-rs 接管时也会把它设成非阻塞，
    ///   两边不冲突。
    /// * meshlink **自己**的 UDP/QUIC socket 必须 `protect()`
    ///   （`VpnService.protect(fd)`），不然那些包会被这张虚拟网卡绕回来（自己吃自己）。
    ///   那是链路层的事：`link::board::Switchboard::set_fd_hook`。
    #[cfg(unix)]
    pub async fn from_fd(fd: std::os::fd::RawFd, mtu: usize) -> Result<Self> {
        Self::from_fd_with_name(fd, mtu, None).await
    }

    /// 接管一个**已经打开**的 TUN fd，**并带上网卡名**（安卓用）。
    ///
    /// 安卓上 tun-rs 的通用 unix 后端不提供 `name()`，反查不了接口名
    /// （`leave()` → `join()` 之后接口很可能已经不是 `tun0` 了）。
    /// 调用方（安卓端）知道名字就传进来：Kotlin 侧在 `Builder.establish()`
    /// 前后对比 `/sys/class/net`，**新出现的那个 tun 接口**就是它的。
    ///
    /// * `name`：网卡接口名。传 `None` 就自己猜（见 [`discover_tun_iface`]），
    ///   猜不到就退回 `tun0`（只是个名字，不影响收发）。
    #[cfg(unix)]
    pub async fn from_fd_with_name(
        fd: std::os::fd::RawFd,
        mtu: usize,
        name: Option<&str>,
    ) -> Result<Self> {
        // SAFETY: 调用方保证 fd 是有效的、打开着的 TUN fd；接管之后归本对象所有。
        // tun-rs 的 unix 后端（安卓走的就是它）只把这个 fd 包起来，不做 ioctl 校验，
        // 所以安卓的 `ParcelFileDescriptor.detachFd()` 出来的 fd 可以直接接管。
        let dev = unsafe { AsyncDevice::from_fd(fd) }
            .map_err(|e| Error::Other(format!("接管 TUN fd 失败：{e}")))?;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let name = {
            // Linux / macOS 能自己问出名字，调用方给的名字用不上。
            let _ = name;
            dev.name()
                .map_err(|e| Error::Other(format!("查虚拟网卡名字失败：{e}")))?
        };
        // 安卓（以及其它没有 name() 的 unix）：tun-rs 的通用 unix 后端不提供 name()。
        // 调用方给的名字最准；没给就自己猜。
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let name = match name {
            Some(name) if !name.trim().is_empty() => name.trim().to_string(),
            _ => discover_tun_iface(),
        };

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mtu = u16::try_from(mtu)
                .map_err(|_| Error::Other(format!("MTU 不合法：{mtu}（最大 65535）")))?;
            dev.set_mtu(mtu)
                .map_err(|e| Error::Other(format!("设 MTU 失败：{e}")))?;
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            // 安卓上 MTU 是 Kotlin 侧设的（VpnService.Builder.setMtu），
            // tun-rs 的安卓后端没有 set_mtu，这里只记一条日志备查。
            tracing::debug!("接管安卓 TUN fd={fd}（MTU {mtu} 由 VpnService 侧设置）");
        }

        Ok(TunIo { dev, name })
    }

    /// 网卡的**实际**名字。
    ///
    /// * Windows：网卡别名（就是建网卡时传进去的那个）。
    /// * macOS：系统分配的 `utunN`。
    /// * Linux：设备名（`tunN` 或建网卡时传进去的那个）。
    pub fn iface(&self) -> &str {
        &self.name
    }

    /// [`crate::router::add_cidr_route`] 要的「接口」标识。
    ///
    /// * Windows：ifindex 数字串（`route.exe` 的接口列认索引，不认别名）。
    /// * Unix：设备名（如 `utun0`、`meshlink0`）。
    pub fn route_target(&self) -> String {
        #[cfg(target_os = "windows")]
        {
            self.if_index.to_string()
        }
        #[cfg(not(target_os = "windows"))]
        {
            self.name.clone()
        }
    }
}

#[async_trait]
impl PacketIo for TunIo {
    /// 从网卡读一个 IP 包。
    ///
    /// `buf` 至少要能装下一个 MTU 的包；装不下的话平台会截断（不是报错）。
    async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.dev.recv(buf).await.map_err(closed_to_eof)
    }

    /// 往网卡写一个 IP 包。
    async fn send(&self, pkt: &[u8]) -> io::Result<()> {
        self.dev.send(pkt).await.map(|_| ()).map_err(closed_to_eof)
    }
}

/// 猜安卓上虚拟网卡的接口名（tun-rs 的安卓后端反查不了）。
///
/// 安卓的 `VpnService` 建的 TUN 接口一般叫 `tun0`，但**重连之后可能就不是了**
/// （`leave()` → `join()`：旧的接口被拆掉，新的可能是 `tun1`）。
/// 所以这里不写死，用 `getifaddrs()` 找出名字以 `tun` 开头、**且有 IPv4 地址**的接口
/// （`tunl0` 那种内核隧道没有地址，会被排除掉）：
///
/// * 有 `tun0` 就用它；
/// * 否则用找到的第一个；
/// * 都没有就退回 `tun0`（只是个名字，不影响收发）。
///
/// **不用 `/sys/class/net`**：安卓的 SELinux 不让普通应用读它
/// （`ls /sys/class/net` → Permission denied），`getifaddrs()` 才能用。
///
/// **猜错不致命**：安卓端判断「VPN 还在不在」不只靠接口名，
/// 还有更可靠的信号（Kotlin 侧的撤销通知 + 泵的存活标志）。
/// 某个接口当前配的 IPv4 地址（按 `getifaddrs()` 读）。
///
/// **为什么需要**：网卡是**按名字复用**的（上一轮留下的地址还在），
/// 而 `tun` 库配地址是「加」不是「换」—— 目标地址没配上时不会报错，
/// 只是旧地址还在那儿。结果是：网卡地址和守护进程以为的虚拟 IP 不一致，
/// 发出去的包源地址是错的，对端按「防欺骗」规则全丢掉（症状：能建链路但 ping 不通）。
///
/// 所以建好网卡后要**核对**一遍。
pub fn interface_ipv4(name: &str) -> Vec<std::net::Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(addrs) = if_addrs::get_if_addrs() {
        for addr in addrs {
            if addr.name != name {
                continue;
            }
            if let if_addrs::IfAddr::V4(v4) = addr.addr {
                out.push(v4.ip);
            }
        }
    }
    out
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn discover_tun_iface() -> String {
    let mut found: Vec<String> = Vec::new();
    if let Ok(addrs) = if_addrs::get_if_addrs() {
        for addr in addrs {
            let if_addrs::IfAddr::V4(v4) = addr.addr else {
                continue;
            };
            if v4.ip.is_loopback() {
                continue;
            }
            let name = addr.name.clone();
            if name.starts_with("tun") {
                found.push(name);
            }
        }
    }
    if found.iter().any(|name| name == "tun0") {
        return String::from("tun0");
    }
    found.sort();
    found
        .into_iter()
        .next()
        .unwrap_or_else(|| String::from("tun0"))
}

/// 网卡没了（句柄失效）时，报「设备没了」，和 [`PacketIo`] 的约定对上。
fn closed_to_eof(e: io::Error) -> io::Error {
    /// 句柄失效 / 管道断开的错误码。
    #[cfg(target_os = "windows")]
    const CLOSED: &[i32] = &[
        6,   // ERROR_INVALID_HANDLE
        38,  // ERROR_HANDLE_EOF
        87,  // ERROR_INVALID_PARAMETER
        109, // ERROR_BROKEN_PIPE
        995, // ERROR_OPERATION_ABORTED
    ];
    #[cfg(not(target_os = "windows"))]
    const CLOSED: &[i32] = &[
        9,  // EBADF
        19, // ENODEV
        32, // EPIPE
    ];

    match e.raw_os_error() {
        Some(code) if CLOSED.contains(&code) => {
            io::Error::new(io::ErrorKind::UnexpectedEof, "虚拟网卡已关闭（设备没了）")
        }
        _ => e,
    }
}

/// 找 `wintun.dll`。
///
/// tun-rs 用 `libloading` 按**路径**加载它（相对当前工作目录），
/// 所以这里给绝对路径：
///
/// 1. exe 旁边（发行时 `wintun.dll` 就躺在那儿）；
/// 2. exe 往上两级（`cargo run --example` 时 exe 在 `target\debug\examples\`，
///    dll 在 `target\debug\`）；
/// 3. 当前工作目录。
///
/// 都找不到就交回默认名，让 tun-rs 报错（报错更贴近实际）。
#[cfg(target_os = "windows")]
fn wintun_dll_path() -> String {
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..3 {
            let Some(d) = dir else { break };
            let candidate = d.join("wintun.dll");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
            dir = d.parent();
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join("wintun.dll");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "wintun.dll".to_string()
}
