//! Windows 命名管道：守护进程是 **server**，helper 是**唯一**的 client。
//!
//! ## 安全要点
//!
//! * **ACL**：只有 `SY`（SYSTEM）与 `BA`（管理员）能连 —— 这是真正的边界；
//!   管道名里的随机后缀只防「猜名字」。
//! * **`FILE_FLAG_FIRST_PIPE_INSTANCE`**：防止本地攻击者**先建同名管道**
//!   冒充守护进程、骗走 helper 的连接（经典的命名管道抢占）。
//! * **挑战码**：helper 连上后先回显守护进程生成的一次性随机串，
//!   证明对面确实是拉起它的那个守护进程。
//!
//! **管道是阻塞的**（Win32 的管道 API 就是同步的），所以连接与拷贝都在
//! 专用线程上做 —— 不碰 tokio 的 worker。

use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;

use meshlink_core::error::{Error, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::PSECURITY_DESCRIPTOR;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, NAMED_PIPE_MODE,
    PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};

/// 管道的安全描述符：**只有 SYSTEM 与管理员能连**。
///
/// `GA` = 全部权限。普通用户连不上 —— 这才是真正的边界。
const PIPE_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)";

/// 等管道就绪的超时（毫秒）。
const PIPE_CONNECT_TIMEOUT_MS: u32 = 5_000;

/// **测试专用**的宽松 ACL（放行所有人）—— 生产环境用 `PIPE_SDDL`。
#[cfg(test)]
const TEST_SDDL: &str = "D:(A;;GA;;;WD)";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 命名管道 server（守护进程侧）。
pub struct NamedPipeServer {
    handle: SharedHandle,
    name: String,
}

impl NamedPipeServer {
    /// 建管道实例。
    ///
    /// `FILE_FLAG_FIRST_PIPE_INSTANCE` 保证**没有别人抢占了同名管道**。
    /// 用**严格 ACL** 建管道（只允许 SYSTEM 与管理员）。
    pub fn create(name: &str) -> Result<Self> {
        Self::create_with_sddl(name, PIPE_SDDL)
    }

    /// 用指定的 SDDL 建管道。
    ///
    /// 拆出这个重载是为了**测试**：默认 ACL 只放行 SYSTEM 与管理员，
    /// 普通用户进程连不上（而且 `CreateFileW` 会**一直阻塞**，不是快速失败），
    /// 测试就得放宽 ACL 才能跑。
    pub fn create_with_sddl(name: &str, sddl_text: &str) -> Result<Self> {
        unsafe {
            // 把 SDDL 翻成安全描述符。
            let sddl = wide(sddl_text);
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
            .map_err(|err| Error::Other(format!("管道 ACL 转换失败：{err}")))?;

            let attributes = windows::Win32::Security::SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<windows::Win32::Security::SECURITY_ATTRIBUTES>()
                    as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            };

            let pipe_name = wide(name);
            // `dwOpenMode` 与 `dwPipeMode` 是**两个不同的参数**（不能位或在一起）：
            // 前者是文件标志（`PIPE_ACCESS_DUPLEX` + `FILE_FLAG_FIRST_PIPE_INSTANCE`），
            // 后者是管道模式（`PIPE_TYPE_BYTE` + `PIPE_READMODE_BYTE` + `PIPE_WAIT`）。
            // **`dwOpenMode` 必须带 `FILE_SHARE_READ | FILE_SHARE_WRITE`** ——
            //
            // MSDN（CreateFile 的命名管道说明）：客户端打开管道时
            // `dwShareMode` 必须是 0，**但 server 端必须在 `CreateNamedPipeW`
            // 的 `dwOpenMode` 里开 `FILE_SHARE_READ | FILE_SHARE_WRITE`**，
            // 否则客户端拿不到访问权（实测：客户端的 `CreateFileW` **会一直阻塞**，
            // 表现为「helper 永远连不上管道」）。
            //
            // 少了这一位，整个安全桌面通路是不通的（管道从未被验证过能配对）。
            // **必须开启 `FILE_FLAG_OVERLAPPED`**：
            // Win32 非重叠句柄在内核 `FILE_OBJECT` 上共用一把同步锁 ——
            // 读线程一旦阻塞在 `ReadFile` 上，另一线程的 `WriteFile`（连 `DuplicateHandle` 副本也一样）
            // 就会在内核里永久互锁卡死！开启重叠 I/O 并为读写各自配独立事件后才是真正的全双工。
            let handle = CreateNamedPipeW(
                PCWSTR(pipe_name.as_ptr()),
                PIPE_ACCESS_DUPLEX
                    | FILE_FLAG_FIRST_PIPE_INSTANCE
                    | FILE_FLAG_OVERLAPPED
                    | FILE_FLAGS_AND_ATTRIBUTES(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
                NAMED_PIPE_MODE(PIPE_TYPE_BYTE.0 | PIPE_READMODE_BYTE.0 | PIPE_WAIT.0),
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                Some(&attributes),
            );

            // 安全描述符是我们自己分配的，用完要还。
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(descriptor.0)));

            if handle.is_invalid() {
                return Err(Error::Other(format!("创建命名管道 {name} 失败")));
            }
            Ok(Self {
                handle: SharedHandle::new(handle),
                name: name.to_string(),
            })
        }
    }

    /// 管道名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 主动踢断当前客户端（仅供重拉 helper 前复位服务端实例）。
    pub fn disconnect(&self) {
        unsafe {
            let _ = DisconnectNamedPipe(self.handle.get());
        }
    }

    /// 等 helper 连上来，并校验挑战码（最多等 `PIPE_CONNECT_TIMEOUT_MS`，helper 崩溃绝不永久挂死）。
    ///
    /// **阻塞** —— 调用方要在专用线程上跑。
    pub fn accept(&self, challenge: &str) -> Result<NamedPipeConn> {
        unsafe {
            let event = OwnedEvent::new()?;
            let mut overlapped = OVERLAPPED {
                hEvent: event.0,
                ..Default::default()
            };
            let connected = ConnectNamedPipe(self.handle.get(), Some(&mut overlapped));
            if let Err(err) = connected {
                let code = err.code();
                if code == ERROR_PIPE_CONNECTED.into() {
                    // 客户端在 `ConnectNamedPipe` 调用前已经连上了，直接可用。
                } else if code == ERROR_IO_PENDING.into() {
                    let mut dummy = 0u32;
                    if let Err(wait_err) = GetOverlappedResultEx(
                        self.handle.get(),
                        &overlapped,
                        &mut dummy,
                        PIPE_CONNECT_TIMEOUT_MS,
                        false,
                    ) {
                        let _ = CancelIoEx(self.handle.get(), Some(&overlapped));
                        let _ =
                            GetOverlappedResult(self.handle.get(), &overlapped, &mut dummy, true);
                        if wait_err.code() == windows::core::HRESULT::from_win32(WAIT_TIMEOUT.0) {
                            return Err(Error::Other("等 helper 连管道超时".to_string()));
                        }
                        return Err(Error::Other(format!("等 helper 连管道失败：{wait_err}")));
                    }
                } else {
                    return Err(Error::Other(format!("等 helper 连管道失败：{err}")));
                }
            }

            let mut conn = NamedPipeConn::from_shared(self.handle.clone())?;
            // 挑战码：helper 连上后第一行回显。
            let mut line = String::new();
            conn.read_line(&mut line)?;
            if line.trim() != challenge {
                let _ = DisconnectNamedPipe(self.handle.get());
                return Err(Error::Other("helper 的挑战码不对，拒绝".into()));
            }
            Ok(conn)
        }
    }
}

/// 已连上的管道（当作全双工字节流读写）。
///
/// * 底层管道 `HANDLE` 由 [`OwnedPipeHandle`] 唯一持有并经 [`Arc`] 共享；
/// * 每个 `NamedPipeConn` 实例（包括 `split` / `duplicate` 出来的半部）各自拥有一个独立的
///   手动复位事件 [`OwnedEvent`]，因此读线程与写线程在重叠管道句柄上完全并行、互不阻塞。
pub struct NamedPipeConn {
    handle: SharedHandle,
    event: OwnedEvent,
}

/// 独占一个 Win32 事件句柄（给单方向重叠 I/O 用）。
struct OwnedEvent(HANDLE);

unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}

impl OwnedEvent {
    fn new() -> Result<Self> {
        unsafe {
            let handle = CreateEventW(None, true, false, PCWSTR::null())
                .map_err(|err| Error::Other(format!("创建管道事件句柄失败：{err}")))?;
            Ok(Self(handle))
        }
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 独占一个 Win32 管道句柄，析构时关且只关一次。
struct OwnedPipeHandle(HANDLE);

unsafe impl Send for OwnedPipeHandle {}
unsafe impl Sync for OwnedPipeHandle {}

impl Drop for OwnedPipeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 句柄的引用计数共享包装。
#[derive(Clone)]
struct SharedHandle(Arc<OwnedPipeHandle>);

impl SharedHandle {
    fn new(handle: HANDLE) -> Self {
        Self(Arc::new(OwnedPipeHandle(handle)))
    }

    fn get(&self) -> HANDLE {
        self.0 .0
    }
}

impl NamedPipeConn {
    fn from_shared(handle: SharedHandle) -> Result<Self> {
        Ok(Self {
            handle,
            event: OwnedEvent::new()?,
        })
    }

    /// 读一行（`\n` 结尾，不含换行）。
    pub fn read_line(&mut self, out: &mut String) -> Result<()> {
        let mut byte = [0u8; 1];
        loop {
            let n = self.read(&mut byte)?;
            if n == 0 {
                return Err(Error::Other("管道被对端关了".into()));
            }
            if byte[0] == b'\n' {
                return Ok(());
            }
            out.push(byte[0] as char);
        }
    }

    /// 写一行（自动补 `\n`）。
    pub fn write_line(&mut self, line: &str) -> Result<()> {
        self.write_all(format!("{line}\n").as_bytes())
    }

    /// **克隆一个带独立事件句柄的管道连接**（给读线程并发读用）。
    ///
    /// 因为管道已开启 `FILE_FLAG_OVERLAPPED`，共享同一个底层句柄但各自持有独立
    /// `OVERLAPPED.hEvent` 即可全双工并发读写，不会触发同步 `FILE_OBJECT` 锁死锁。
    pub fn duplicate(&self) -> Result<Self> {
        Self::from_shared(self.handle.clone())
    }

    /// 写一帧管道协议（`[u32 len][u8 kind][payload]`）。
    ///
    /// 守护进程用它发 `STOP`（让 helper 退出）。
    pub fn write_frame(&mut self, kind: u8, payload: &[u8]) -> Result<()> {
        let len = payload.len() + 1;
        let mut out = Vec::with_capacity(5 + payload.len());
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out.push(kind);
        out.extend_from_slice(payload);
        self.write_all(&out)
    }

    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        unsafe {
            let _ = ResetEvent(self.event.0);
            let mut overlapped = OVERLAPPED {
                hEvent: self.event.0,
                ..Default::default()
            };
            let mut read_bytes = 0u32;
            let res = ReadFile(self.handle.get(), Some(buf), None, Some(&mut overlapped));
            let final_res = match res {
                Ok(()) => {
                    GetOverlappedResult(self.handle.get(), &overlapped, &mut read_bytes, false)
                }
                Err(err) if err.code() == ERROR_IO_PENDING.into() => {
                    GetOverlappedResult(self.handle.get(), &overlapped, &mut read_bytes, true)
                }
                Err(err) => Err(err),
            };
            match final_res {
                Ok(()) => Ok(read_bytes as usize),
                Err(err) => {
                    let code = err.code();
                    if code == ERROR_BROKEN_PIPE.into()
                        || code == ERROR_PIPE_NOT_CONNECTED.into()
                        || code == ERROR_HANDLE_EOF.into()
                    {
                        Ok(0)
                    } else {
                        Err(Error::Other(format!("读管道失败：{err}")))
                    }
                }
            }
        }
    }

    /// 写全部。
    pub fn write_all(&mut self, data: &[u8]) -> Result<()> {
        let mut sent = 0usize;
        while sent < data.len() {
            let mut written = 0u32;
            unsafe {
                let _ = ResetEvent(self.event.0);
                let mut overlapped = OVERLAPPED {
                    hEvent: self.event.0,
                    ..Default::default()
                };
                let res = WriteFile(
                    self.handle.get(),
                    Some(&data[sent..]),
                    None,
                    Some(&mut overlapped),
                );
                let final_res = match res {
                    Ok(()) => {
                        GetOverlappedResult(self.handle.get(), &overlapped, &mut written, false)
                    }
                    Err(err) if err.code() == ERROR_IO_PENDING.into() => {
                        GetOverlappedResult(self.handle.get(), &overlapped, &mut written, true)
                    }
                    Err(err) => Err(err),
                };
                if let Err(err) = final_res {
                    let code = err.code();
                    if code == ERROR_BROKEN_PIPE.into() || code == ERROR_PIPE_NOT_CONNECTED.into() {
                        return Err(Error::Other("管道被对端关了".into()));
                    }
                    return Err(Error::Other(format!("写管道失败：{err}")));
                }
            }
            if written == 0 {
                return Err(Error::Other("管道写不动了".into()));
            }
            sent += written as usize;
        }
        Ok(())
    }
}

impl NamedPipeConn {
    /// 拆成读写两半（各自拥有独立事件句柄，可真正全双工并发读写）。
    ///
    /// 用于「管道 ⇄ TCP」的双向搬运：两个线程各拿一半。
    pub fn split(self) -> (NamedPipeConn, NamedPipeConn) {
        let reader =
            NamedPipeConn::from_shared(self.handle.clone()).expect("创建管道读事件句柄失败");
        let writer = self;
        (reader, writer)
    }
}

/// 唤醒阻塞在 `ConnectNamedPipe` 上的服务端线程（会话提前结束时用来干净收尾）。
pub fn wake_pipe_accept(name: &str) {
    unsafe {
        let pipe_name = wide(name);
        if let Ok(handle) = CreateFileW(
            PCWSTR(pipe_name.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            windows::Win32::Storage::FileSystem::FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        ) {
            let _ = CloseHandle(handle);
        }
    }
}

impl Read for NamedPipeConn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        NamedPipeConn::read(self, buf).map_err(|err| std::io::Error::other(err.to_string()))
    }
}

impl Write for NamedPipeConn {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        NamedPipeConn::write_all(self, buf)
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl AsRawHandle for NamedPipeConn {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.handle.get().0 as std::os::windows::io::RawHandle
    }
}

/// 让服务端在 helper 断开后重新接受连接（helper 崩了要能重拉）。
pub fn reconnect(server: &NamedPipeServer, challenge: &str) -> Result<NamedPipeConn> {
    unsafe {
        let _ = DisconnectNamedPipe(server.handle.get());
    }
    server.accept(challenge)
}

/// 客户端侧：连上管道并回显挑战码（helper 用）。
pub fn connect_and_challenge(name: &str, challenge: &str) -> Result<NamedPipeConn> {
    unsafe {
        let pipe_name = wide(name);
        // **先等管道就绪**（带超时）——
        //
        // 直接 `CreateFileW` 在「管道实例存在但当前用户无权访问」时会
        // **一直阻塞**（实测），把调用方的线程（或整个 helper）卡死。
        // `WaitNamedPipeW` 超时后会明确报错，日志里能看出「是权限问题」。
        let wait_name = wide(name);
        let waited = WaitNamedPipeW(PCWSTR(wait_name.as_ptr()), PIPE_CONNECT_TIMEOUT_MS);
        if !waited.as_bool() {
            return Err(Error::Other(format!(
                "等命名管道 {name} 就绪失败（Win32 错误码 {}）—— 多半是 ACL 不允许当前用户访问",
                windows::Win32::Foundation::GetLastError().0
            )));
        }
        let handle = CreateFileW(
            PCWSTR(pipe_name.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            windows::Win32::Storage::FileSystem::FILE_SHARE_MODE(0),
            None,
            // **`dwCreationDisposition` 必须是 `OPEN_EXISTING`（值 3）** ——
            //
            // 这里原来写的是 `Default::default()`，而 `FILE_CREATION_DISPOSITION`
            // 的 `Default` 是 **0**，0 不是合法的创建方式（合法值是 1..=5），
            // `CreateFileW` 会直接返回 **`ERROR_INVALID_PARAMETER`（0x80070057）**。
            //
            // 症状极具迷惑性：管道 server 端建得好好的，**客户端永远连不上**，
            // 表现为「helper 一直没反应」。曾用 .NET 的 `NamedPipeClientStream`
            // 交叉验证才定位到是客户端参数的问题（同一管道 .NET 能连上）。
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
        .map_err(|err| Error::Other(format!("连命名管道 {name} 失败：{err}")))?;
        let mut conn = NamedPipeConn::from_shared(SharedHandle::new(handle))?;
        conn.write_line(challenge)?;
        Ok(conn)
    }
}

/// 生成一个随机的挑战码（hex）。
pub fn random_challenge() -> String {
    use rand::Rng;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill(&mut bytes);
    hex::encode(bytes)
}

/// 标记：编译期确认这个文件只在 Windows 上编。
#[cfg(not(windows))]
compile_error!("命名管道只在 Windows 上实现");

#[cfg(test)]
mod tests {
    use super::*;

    /// **生产 ACL（只放行 SYSTEM 与管理员）下也能配对**。
    ///
    /// 需要**管理员或 SYSTEM 身份**才能跑 —— 普通用户进程会被 ACL 挡住。
    /// 默认 `#[ignore]`，本地用 `cargo test -- --ignored`（管理员）验证。
    #[test]
    #[ignore = "需要管理员身份；本地用 cargo test -- --ignored 验证"]
    fn 生产_acl_下也能配对() {
        let challenge = random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(1, &challenge);
        let server = NamedPipeServer::create(&pipe_name).expect("建管道");
        let name = pipe_name.clone();
        let expected = challenge.clone();
        let handle =
            std::thread::spawn(move || connect_and_challenge(&name, &expected).map(|_| ()));
        let conn = server.accept(&challenge).expect("客户端应该能连上");
        drop(conn);
        let _ = handle.join();
    }

    /// **生产 ACL 仍然只放行 SYSTEM 与管理员**（防被本地普通进程劫持）。
    #[test]
    fn 生产管道_acl_只放行系统与管理员() {
        assert_eq!("D:(A;;GA;;;SY)(A;;GA;;;BA)", PIPE_SDDL);
        // 宽松 ACL 只在测试里用。
        assert_ne!(PIPE_SDDL, TEST_SDDL);
    }

    /// **管道 server 与客户端能配对**（管道机制本身的冒烟测试）。
    ///
    /// 没有这条的话，管道配对失败会表现为「helper 一直没连上」，
    /// 很难定位到底是管道参数不对还是 helper 的问题。
    #[test]
    fn 管道_server_与_客户端能配对() {
        let challenge = random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(1, &challenge);
        // **测试用宽松 ACL**：默认 ACL 只放行 SYSTEM 与管理员，
        // 普通用户进程连不上（`CreateFileW` 还会一直阻塞）。
        let server = NamedPipeServer::create_with_sddl(&pipe_name, TEST_SDDL).expect("建管道");
        let name = pipe_name.clone();
        let expected = challenge.clone();
        let handle =
            std::thread::spawn(move || connect_and_challenge(&name, &expected).map(|_| ()));
        let conn = server.accept(&challenge).expect("客户端应该能连上");
        drop(conn);
        let _ = handle.join();
    }

    /// **回归测试：`NamedPipeServer` 在 `accept` 返回后被释放，不能把已连上的 `NamedPipeConn` 断开或关句柄**。
    ///
    /// 真实生产路径（`host.rs::start_secure_helper`）在专用线程里 `server.accept()`，
    /// 拿到 `conn` 塞进 `SecureSession` 后线程立即返回、`server` 当场 `drop` ——
    /// 旧实现在 `NamedPipeServer::drop` 里无条件 `DisconnectNamedPipe` + `CloseHandle`，
    /// 当场踢断 helper 并关掉 `conn` 正在用的底层句柄。
    #[test]
    fn server_先释放后_conn_仍能正常收发数据() {
        let challenge = random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(1, &challenge);
        let server = NamedPipeServer::create_with_sddl(&pipe_name, TEST_SDDL).expect("建管道");
        let name = pipe_name.clone();
        let expected = challenge.clone();
        let client_thread = std::thread::spawn(move || {
            let mut client = connect_and_challenge(&name, &expected).expect("客户端连管道");
            let mut buf = [0u8; 4];
            let n = client.read(&mut buf).expect("客户端读数据");
            assert_eq!(&buf[..n], b"ping");
            client.write_all(b"pong").expect("客户端回写");
        });

        let mut conn = {
            let server = server;
            server.accept(&challenge).expect("accept 成功")
            // `server` 在这里离开作用域被 drop！
        };

        conn.write_all(b"ping")
            .expect("server 释放后 conn 仍必须能写");
        let mut reply = [0u8; 4];
        let n = conn
            .read(&mut reply)
            .expect("server 释放后 conn 仍必须能读");
        assert_eq!(&reply[..n], b"pong");
        client_thread.join().expect("客户端线程不应 panic");
    }

    /// **回归测试：一端读线程阻塞在 `read` 上时，同一端写线程仍能立刻 `write_all`（全双工不死锁）**。
    #[test]
    fn 读写半部能全双工并发互不阻塞() {
        let challenge = random_challenge();
        let pipe_name = crate::desktop::secure::pipe_name_for(1, &challenge);
        let server = NamedPipeServer::create_with_sddl(&pipe_name, TEST_SDDL).expect("建管道");
        let name = pipe_name.clone();
        let expected = challenge.clone();

        let client_thread = std::thread::spawn(move || {
            let mut client = connect_and_challenge(&name, &expected).expect("连管道");
            let mut reader = client.duplicate().expect("复制半部");
            // 模拟 helper：读线程立刻阻塞在 `read` 上等命令（服务端此时什么都没发！）。
            let read_done = std::thread::spawn(move || {
                let mut buf = [0u8; 4];
                let n = reader.read(&mut buf).expect("读命令");
                assert_eq!(&buf[..n], b"stop");
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            // 写线程此时往同一个管道写状态帧 —— 非重叠管道会在这里被 `FILE_OBJECT` 锁永久卡死！
            client.write_all(b"stat").expect("并发写不能被读线程阻塞");
            read_done.join().expect("读线程正常结束");
        });

        let conn = server.accept(&challenge).expect("accept 成功");
        let (mut srv_read, mut srv_write) = conn.split();
        let mut got = [0u8; 4];
        let n = srv_read
            .read(&mut got)
            .expect("服务端先收到客户端并发发来的帧");
        assert_eq!(&got[..n], b"stat");
        srv_write.write_all(b"stop").expect("服务端再回发命令");
        client_thread.join().expect("客户端全双工完成");
    }
}
