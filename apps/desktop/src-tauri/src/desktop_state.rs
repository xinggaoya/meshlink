//! 串流远程桌面的**会话状态**（桌面端）。
//!
//! ## 为什么要单独一个连接
//!
//! 界面命令走 `AppState.client`（那条连接内部是**整段持锁**的）。
//! 串流会话要走**自己的连接** —— 否则 60 Hz 的输入事件
//! 会和状态轮询互相排队，握手期间更会把整条命令面冻住。

use std::collections::HashMap;
use std::sync::Arc;

use meshlink_core::api::ndjson::Client;
use meshlink_core::error::Result;
use tokio::sync::Mutex;

use crate::desktop_view::Viewer;

/// 一个进行中的主控会话。
pub struct Session {
    /// 主控器（发输入、请求关键帧）。
    pub viewer: Viewer,
    /// 帧泵的任务句柄（结束时掐掉它）。
    pub pump: tauri::async_runtime::JoinHandle<()>,
}

/// 所有串流会话（按会话 ID 索引）。
///
/// **本期只允许一个会话**（设计 §12 Q3）。
#[derive(Default)]
pub struct DesktopState {
    /// 会话表。
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// 本机有没有登记成被控宿主。
    ///
    /// **登记成功 = 能被控**（守护进程那边有宿主了）。
    host_registered: std::sync::atomic::AtomicBool,
}

impl DesktopState {
    /// 登记一个会话。
    pub async fn insert(&self, session: Session) -> Arc<Session> {
        let id = session.viewer.session_id().to_string();
        let session = Arc::new(session);
        self.sessions.lock().await.insert(id, session.clone());
        session
    }

    /// 找一个会话。
    pub async fn get(&self, session_id: &str) -> Option<Arc<Session>> {
        self.sessions.lock().await.get(session_id).cloned()
    }

    /// 关掉并移除一个会话。
    pub async fn remove(&self, session_id: &str) -> Option<Arc<Session>> {
        self.sessions.lock().await.remove(session_id)
    }

    /// 当前有几个会话。
    pub async fn count(&self) -> usize {
        self.sessions.lock().await.len()
    }

    /// 记下「本机已登记成被控宿主」。
    pub fn set_host_registered(&self, registered: bool) {
        self.host_registered
            .store(registered, std::sync::atomic::Ordering::Relaxed);
    }

    /// 本机有没有登记成被控宿主。
    pub fn host_registered(&self) -> bool {
        self.host_registered
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// 连一条**独立**的守护进程连接（给串流用）。
pub async fn connect_desktop_client() -> Result<Arc<Client>> {
    let token = crate::state::api_token()
        .map_err(|err| meshlink_core::error::Error::Other(err.to_string()))?;
    let addr = crate::state::api_addr();
    let client = Client::connect(addr, &token).await?;
    Ok(Arc::new(client))
}
