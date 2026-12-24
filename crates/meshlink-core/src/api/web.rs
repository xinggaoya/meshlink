//! Web 控制台的 HTTP 层（守护进程内置的浏览器界面）。
//!
//! **为什么要有这一层**：Linux / macOS 上的界面只要这一份就够用了 ——
//! 无桌面的机器（NAS）装个浏览器标签页就能操作，不用为了「有个界面」
//! 去打包原生应用。
//!
//! ## 端点
//!
//! | 端点 | 作用 |
//! | --- | --- |
//! | `GET /` `GET /assets/*` | 静态资源（界面本体） |
//! | `POST /api` | body = [`Request`] → [`Response`]（与 NDJSON **同结构**） |
//! | `GET /api/events` | SSE：推设备列表与状态 |
//! | `GET /api/health` | 存活探针 |
//! | `GET /api/desktop/{id}/frames` | 串流帧流（HTTP 分块） |
//!
//! ## 鉴权
//!
//! **令牌跟本地 API 是同一枚**。中间件接受 `X-Meshlink-Token` 头
//! **或** `?token=` 查询参数 ——
//! 浏览器的 `EventSource` 不能设自定义头，事件流只能走查询参数。
//!
//! **静态资源不鉴权**（那只是界面外壳，数据仍然要令牌）。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Request as HttpRequest, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response as HttpResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tower_http::services::ServeDir;

use super::ndjson::{secret_eq, snapshot_events, PushedVersions};
use super::{ApiHandler, EventSnapshot, Request, Response};

/// 串流帧的数据源（守护进程注入）。
///
/// **Web 控制台不解析帧**：它把会话的帧通道原样转发给浏览器。
pub trait DesktopFrameSource: Send + Sync {
    /// 取某个会话的帧通道（`None` = 没这个会话）。
    fn frames(&self, session_id: &str) -> Option<tokio::sync::mpsc::Receiver<Bytes>>;
}

/// Web 控制台要接的东西。
#[derive(Debug, Clone)]
pub struct WebOptions {
    /// 监听地址（**默认只监听回环**）。
    pub addr: SocketAddr,
    /// 令牌（与本地 API 同一枚）。
    pub token: String,
    /// 静态资源目录（里面要有 index.html）。
    pub root: PathBuf,
}

/// Web 服务共享的状态。
#[derive(Clone)]
struct WebState {
    token: String,
    handler: Arc<dyn ApiHandler>,
    /// 串流帧的数据源（没注入就没有帧端点）。
    desktop_frames: Option<Arc<dyn DesktopFrameSource>>,
}

/// 起 Web 控制台（一直跑到进程结束）。
pub async fn serve_web(opts: WebOptions, handler: Arc<dyn ApiHandler>) -> crate::error::Result<()> {
    serve_web_with_frames(opts, handler, None).await
}

/// 起 Web 控制台（带串流帧的数据源）。
pub async fn serve_web_with_frames(
    opts: WebOptions,
    handler: Arc<dyn ApiHandler>,
    desktop_frames: Option<Arc<dyn DesktopFrameSource>>,
) -> crate::error::Result<()> {
    let listener = tokio::net::TcpListener::bind(opts.addr)
        .await
        .map_err(|err| crate::error::Error::Other(format!("监听 {} 失败：{err}", opts.addr)))?;
    serve_web_with_listener_and_frames(listener, opts, handler, desktop_frames).await
}

/// 用已经绑好的监听器起 Web 控制台（测试里用随机端口）。
pub async fn serve_web_with_listener(
    listener: tokio::net::TcpListener,
    opts: WebOptions,
    handler: Arc<dyn ApiHandler>,
) -> crate::error::Result<()> {
    serve_web_with_listener_and_frames(listener, opts, handler, None).await
}

/// 用已经绑好的监听器起 Web 控制台（带串流帧的数据源）。
pub async fn serve_web_with_listener_and_frames(
    listener: tokio::net::TcpListener,
    opts: WebOptions,
    handler: Arc<dyn ApiHandler>,
    desktop_frames: Option<Arc<dyn DesktopFrameSource>>,
) -> crate::error::Result<()> {
    if !opts.root.is_dir() {
        return Err(crate::error::Error::Other(format!(
            "Web 资源目录不存在：{}",
            opts.root.display()
        )));
    }
    let app = build_router(&opts, handler, desktop_frames);
    axum::serve(listener, app)
        .await
        .map_err(|err| crate::error::Error::Other(format!("Web 控制台退出：{err}")))
}

/// 拼路由（纯函数：测试直接拿它发请求）。
fn build_router(
    opts: &WebOptions,
    handler: Arc<dyn ApiHandler>,
    desktop_frames: Option<Arc<dyn DesktopFrameSource>>,
) -> Router {
    let state = WebState {
        token: opts.token.clone(),
        handler,
        desktop_frames,
    };

    // **只有接口要令牌**：静态资源不鉴权（那只是界面外壳）。
    // 反过来做的话，浏览器加载 index.html 之后的 JS / CSS 请求就全被拦了
    // （那些请求的 URL 里没有令牌）。
    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api", post(call_api))
        .route("/api/events", get(events))
        // **axum 0.8 的路径参数是 `{id}`**（写 `:id` 会在建路由时 panic）。
        .route("/api/desktop/{id}/frames", get(frames))
        .layer(axum::middleware::from_fn_with_state(state.clone(), auth));

    Router::new()
        .merge(api)
        .fallback_service(ServeDir::new(&opts.root).append_index_html_on_directories(true))
        .with_state(state)
}

/// 鉴权中间件：头或查询参数里的令牌要对。
async fn auth(State(state): State<WebState>, request: HttpRequest, next: Next) -> HttpResponse {
    let provided = token_of(&request);
    match provided {
        Some(token) if secret_eq(state.token.as_bytes(), token.as_bytes()) => {
            next.run(request).await
        }
        // **不回显令牌**（回显了等于把令牌写进日志与浏览器历史）。
        _ => (StatusCode::UNAUTHORIZED, "令牌不对或没给").into_response(),
    }
}

/// 从请求里取令牌：先看头，再看查询参数。
fn token_of(request: &HttpRequest) -> Option<String> {
    request
        .headers()
        .get("x-meshlink-token")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .or_else(|| {
            let query = request.uri().query()?;
            query.split('&').find_map(|pair| {
                let (key, value) = pair.split_once('=')?;
                if key == "token" {
                    Some(value.to_string())
                } else {
                    None
                }
            })
        })
}

/// 存活探针。
async fn health() -> Json<Value> {
    Json(serde_json::json!({ "ok": true }))
}

/// 调一次接口（body 是 [`Request`]，回的是 [`Response`]）。
async fn call_api(State(state): State<WebState>, Json(request): Json<Request>) -> Json<Response> {
    // Web 控制台**不能**登记 / 注销桌面宿主（浏览器没有桌面端；
    // 注销还会让守护进程以为桌面端是自己退出的，不再拉起它）。
    if matches!(
        request,
        Request::DesktopHostRegister { .. } | Request::DesktopHostUnregister
    ) {
        return Json(Response::Err {
            code: "api".to_string(),
            message: "Web 控制台不能登记或注销桌面宿主".to_string(),
        });
    }
    match state.handler.call(request).await {
        Ok(result) => Json(Response::Ok { result }),
        Err((code, message)) => Json(Response::Err { code, message }),
    }
}

/// 串流帧流：把会话的帧字节原样转发给浏览器。
///
/// **不解析帧** —— 通道里已经是编好的字节，浏览器自己解。
async fn frames(
    State(state): State<WebState>,
    AxumPath(session_id): AxumPath<String>,
) -> HttpResponse {
    let Some(source) = state.desktop_frames.as_ref() else {
        return (StatusCode::NOT_FOUND, "没有帧数据源").into_response();
    };
    let Some(rx) = source.frames(&session_id) else {
        return (StatusCode::NOT_FOUND, "没有这个会话").into_response();
    };
    let stream = ReceiverStream::new(rx).map(Ok::<_, std::io::Error>);
    (StatusCode::OK, axum::body::Body::from_stream(stream)).into_response()
}

/// 事件流（SSE）：推设备列表与状态。
///
/// **与 NDJSON 的事件格式逐字一致**（`{"type":"event","result":{…}}`）——
/// 前端一套解析代码通吃。
async fn events(
    State(state): State<WebState>,
) -> Sse<
    axum::response::sse::KeepAliveStream<
        ReceiverStream<std::result::Result<Event, std::convert::Infallible>>,
    >,
> {
    let (tx, rx) =
        tokio::sync::mpsc::channel::<std::result::Result<Event, std::convert::Infallible>>(16);
    let mut watcher = state.handler.events();
    tokio::spawn(async move {
        let mut pushed = PushedVersions::default();
        loop {
            let current: Option<EventSnapshot> = watcher.borrow().clone();
            if let Some(snapshot) = current {
                for event in snapshot_events(&snapshot, &mut pushed) {
                    let payload =
                        serde_json::to_string(&Response::Event(event)).unwrap_or_default();
                    if tx.send(Ok(Event::default().data(payload))).await.is_err() {
                        return;
                    }
                }
            }
            if watcher.changed().await.is_err() {
                return;
            }
        }
    });
    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Request as HttpRequest;
    use axum::http::header;
    use tokio::sync::watch;
    use tower::ServiceExt;

    /// 只会回状态的处理（测试用）。
    struct TestHandler {
        events: watch::Sender<Option<EventSnapshot>>,
    }

    #[async_trait::async_trait]
    impl ApiHandler for TestHandler {
        async fn call(&self, request: Request) -> crate::api::Result<Value, (String, String)> {
            match request {
                Request::Status => Ok(serde_json::json!({ "joined": true })),
                other => Err(("api".to_string(), format!("不支持：{other:?}"))),
            }
        }

        fn events(&self) -> watch::Receiver<Option<EventSnapshot>> {
            self.events.subscribe()
        }
    }

    fn app(token: &str) -> Router {
        app_with_frames(token, None)
    }

    fn app_with_frames(token: &str, frames: Option<Arc<dyn DesktopFrameSource>>) -> Router {
        let (tx, _rx) = watch::channel(None);
        let opts = WebOptions {
            addr: "127.0.0.1:0".parse().unwrap(),
            token: token.to_string(),
            root: std::env::temp_dir(),
        };
        build_router(&opts, Arc::new(TestHandler { events: tx }), frames)
    }

    fn post_request(uri: &str, token: Option<&str>) -> HttpRequest {
        let mut builder = HttpRequest::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            builder = builder.header("x-meshlink-token", token);
        }
        builder.body(Body::from(r#"{"method":"status"}"#)).unwrap()
    }

    /// 令牌不对 → 401，且**响应里不能回显令牌**。
    #[tokio::test]
    async fn 令牌不对时接口回_401() {
        let response = app("right-token")
            .oneshot(post_request("/api", Some("wrong-token")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("right-token"), "响应里不该回显令牌：{text}");
    }

    /// 没给令牌 → 401。
    #[tokio::test]
    async fn 没给令牌时接口回_401() {
        let response = app("right-token")
            .oneshot(post_request("/api", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    /// 令牌对 → 正常回结果。
    #[tokio::test]
    async fn 令牌对时能查状态() {
        let response = app("right-token")
            .oneshot(post_request("/api", Some("right-token")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["type"], "ok");
        assert_eq!(value["result"]["joined"], true);
    }

    /// 令牌放查询参数里也行（浏览器的 EventSource 只能这么带）。
    #[tokio::test]
    async fn 令牌在查询参数里也行() {
        let response = app("right-token")
            .oneshot(post_request("/api?token=right-token", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// 静态资源不鉴权（界面外壳是公开的，数据仍然要令牌）。
    #[tokio::test]
    async fn 静态资源不鉴权() {
        let response = app("right-token")
            .oneshot(
                HttpRequest::builder()
                    .uri("/index.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // 找不到文件是 404（不是 401）—— 说明请求确实过了鉴权这一层。
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    /// Web 控制台不能登记桌面宿主（它没有桌面端）。
    #[tokio::test]
    async fn web_拒绝登记桌面宿主() {
        let request = Request::DesktopHostRegister {
            caps: Default::default(),
            exe_path: None,
        };
        let response = app("right-token")
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-meshlink-token", "right-token")
                    .body(Body::from(serde_json::to_vec(&request).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["type"], "err", "actual: {json}");
    }

    /// 没有帧源时，帧端点返回 404。
    #[tokio::test]
    async fn 帧端点没有数据源时是_404() {
        let response = app("right-token")
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/desktop/s1/frames")
                    .header("x-meshlink-token", "right-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    /// 帧源里有这个会话 → 帧流能把字节送出来。
    #[tokio::test]
    async fn 帧端点能送出帧() {
        struct Source {
            sessions: std::sync::Mutex<
                std::collections::HashMap<String, tokio::sync::mpsc::Receiver<Bytes>>,
            >,
        }
        impl DesktopFrameSource for Source {
            fn frames(&self, session_id: &str) -> Option<tokio::sync::mpsc::Receiver<Bytes>> {
                self.sessions.lock().unwrap().remove(session_id)
            }
        }
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let mut sessions = std::collections::HashMap::new();
        sessions.insert("s1".to_string(), rx);
        let source = Arc::new(Source {
            sessions: std::sync::Mutex::new(sessions),
        });
        // 往通道里塞一帧，**然后关掉发送端**——
        // 否则流不会结束，读 body 会一直等。
        tx.send(Bytes::from_static(b"frame")).await.unwrap();
        drop(tx);
        let response = app_with_frames("right-token", Some(source))
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/desktop/s1/frames")
                    .header("x-meshlink-token", "right-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"frame");
    }

    /// 帧端点也要鉴权（令牌不对 → 401）。
    #[tokio::test]
    async fn 帧端点要鉴权() {
        let response = app("right-token")
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/desktop/s1/frames")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
