//! 安卓端的**串流会话状态**。
//!
//! **安卓端没有守护进程**：链路层就在本进程里，
//! 所以会话状态也只是本进程的一个表。

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::desktop_view::Viewer;

/// 一个进行中的主控会话。
pub struct Session {
    /// 主控器（发输入、请求关键帧）。
    pub viewer: Viewer,
}

/// 所有串流会话（按会话 ID 索引）。
///
/// **本期只允许一个会话**（设计 §12 Q3）。
#[derive(Default)]
pub struct DesktopState {
    /// 会话表。
    sessions: Mutex<HashMap<String, Arc<Session>>>,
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
}
