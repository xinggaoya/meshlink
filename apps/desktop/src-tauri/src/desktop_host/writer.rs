//! 往桥上写帧的**优先队列**（写路径与会话循环分离）。
//!
//! ## 为什么要有它
//!
//! 2026-12-01 跨公网实测踩出来的坑：**写帧和读控制帧在同一个 select! 循环里**，
//! 慢链路上视频写阻塞时整个循环就卡住 —— 于是
//!
//! * 被控端**读不到**主控端的分辨率请求 / 反馈 / 延迟探测；
//! * 守护进程那头（把 QUIC 流搬进桥）因为对端不读而**停止读 QUIC 流**，
//!   反过来把主控端的写入也堵死 —— 主控端那边看着像「链路断了」。
//!
//! 真机表现：分辨率回执收不到、拥塞反馈被拒、往返延迟测不出来，
//! 而两端的日志都看不出哪里不对（**两边都像链路坏了**）。
//!
//! ## 现在的分工
//!
//! * **读**留在会话循环里（永不阻塞 ⇒ 控制帧永远能收到）；
//! * **写**交给独立任务（阻塞也只堵它自己）；
//! * **控制帧插队**：分辨率回执、延迟应答、状态帧优先发；
//! * **光标只留最新的**：鼠标位置是「状态」不是「事件」——
//!   攒一堆再发毫无意义（用户看到的是旧位置），
//!   而且高频插队会把画面饿死（每来一个光标帧就插一次队，画面只剩 1/5 的帧率）。
//!
//! ## 队列
//!
//! | 队列 | 容量 | 满了怎么办 |
//! |---|---|---|
//! | 控制 | [`CONTROL_QUEUE`] | 丢最旧的（控制帧都是「越新越有用」） |
//! | 光标形状 | 1 | 换成更新的 |
//! | 光标状态 | 1 | 换成更新的 |
//! | 视频 | [`VIDEO_QUEUE`] | 丢最旧的（实时画面宁可丢帧也不能延迟堆着） |

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use meshlink_core::desktop::frame::{Frame, FrameType};

/// **视频队列的帧数上限**。
///
/// 只是兜底；真正限流的是 [`VIDEO_QUEUE_BYTES`]。
///
/// **为什么是 16 而不是 8**：8 帧在 30fps 下只有 **267ms** 的缓冲 ——
/// 写任务只要有一次卡过 267ms（GC、调度、编码器抖动）队列就满 ⇒ 丢帧。
/// 而**丢帧的代价很高**：清空队列（等 IDR）+ 画面顿挫。
/// 16 帧是 533ms，抗抖动能力翻倍。
pub const VIDEO_QUEUE: usize = 16;

/// **视频队列的字节下限**。
///
/// **按字节而不是按帧数限流**：视频帧的大小差一个数量级
///（静止画面几十 KB，全屏动画几百 KB）—— 按帧数限流的话，
/// 队列里可能压着几百 KB 的旧帧，**控制帧要排在它们后面**
///（实测：分辨率回执的往返被拖到 9.3 秒）。
///
/// **为什么是「下限」而不是「上限」**：一个 4K 的 IDR 就有几百 KB。
/// 队列里**必须能装下一个完整的关键帧** —— 否则它会被当成
/// 「最旧的帧」丢掉，主控端**永远收不到关键帧**
/// （真机症状：画面花着，直到下一次自然关键帧才恢复）。
///
/// 实际预算见 [`FrameWriter::video_budget`]：`max(本值, 3 × 见过的最大帧)`。
///
/// **为什么是 256 KiB 而不是 64 KiB**：64 KiB 在 3200x1440 下只装得下 1~2 帧 ——
/// 一次写任务抖动就把队列撑爆 ⇒ 丢帧 ⇒ 清队列 ⇒ 画面顿挫 ⇒ IDR 补发
/// ⇒ 更多字节 ⇒ 更容易撑爆。**这是个自我强化的循环**（真机症状：每隔几秒顿一下）。
///
/// 256 KiB 是 8 Mbps 的 256ms 缓冲，足够吸收突发抖动，
/// 又不会让控制帧排在太久的数据后面（控制帧走**独立的桥**，不受这个影响）。
pub const VIDEO_QUEUE_BYTES: usize = 256 * 1024;

/// **控制队列的容量**（帧）。
///
/// 控制帧很小（几十字节）而且都是「越新越有用」；
/// 丢一个过期的心跳无所谓，丢一个分辨率回执就白改了。
pub const CONTROL_QUEUE: usize = 256;

/// **连续发多少个控制帧之后必须让一个视频帧插队**。
///
/// 兜底：控制帧正常很稀疏（回执 / 应答 / 心跳），但万一对端疯了似地发，
/// 也不能让画面彻底停住。
const CONTROL_BURST: usize = 4;

#[derive(Default)]
struct Inner {
    /// 控制帧（优先发）。
    control: Mutex<VecDeque<Frame>>,
    /// **正在等一个关键帧**（丢过视频帧，解码链断了）。
    ///
    /// **这是花屏的根因所在**：H.264 的 P 帧引用的是**前一帧**，
    /// 中间丢一帧 ⇒ 后面那一串 P 帧全都解不出来（马赛克 / 错位 / 绿屏）。
    /// 所以丢帧之后**必须**来一个 IDR 重建解码链。
    ///
    /// 这个位为真时，**非关键帧一律丢掉**（它们引用的是已经丢掉的帧）。
    awaiting_keyframe: AtomicBool,
    /// **光标形状位图**（只留最新的一份）。
    shape: Mutex<Option<Frame>>,
    /// **光标状态**（只留最新的一份）。
    cursor: Mutex<Option<Frame>>,
    /// 视频帧（排队等位）。
    video: Mutex<VecDeque<Frame>>,
    /// **视频队列里的字节数**（按字节限流，见 [`VIDEO_QUEUE_BYTES`]）。
    video_bytes: std::sync::atomic::AtomicUsize,
    /// **见过的最大视频帧字节数**（用来把预算撑到能装下一个关键帧）。
    max_frame_bytes: std::sync::atomic::AtomicUsize,
    /// 「有视频帧了」的信号。
    ///
    /// **为什么要与控制帧分开**：视频写任务与控制写任务**各等各的**
    /// （`next_video` / `next_control`）——
    /// 共用一个 `Notify` 时，`notify_one` 唤醒的可能不是自己那个任务
    /// ⇒ 两个任务互相「偷」唤醒信号 ⇒ 有一个在等一个不会来的通知
    /// ⇒ **会话卡住**。
    notify_video: tokio::sync::Notify,
    /// 「有控制帧了」的信号。
    notify_control: tokio::sync::Notify,
    /// 写任务收工信号。
    closed: AtomicBool,
    /// 已经连续发了多少个控制帧（给视频帧留位用）。
    burst: AtomicU64,
}

/// 往桥上写帧的队列（**克隆后共用同一份队列**）。
#[derive(Clone, Default)]
pub struct FrameWriter {
    inner: Arc<Inner>,
}

impl FrameWriter {
    /// 新建一个空的写队列。
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner::default()),
        }
    }

    /// 塞一个**控制帧**（分辨率回执 / 延迟应答 / 心跳 / 状态）。
    ///
    /// 控制帧优先于视频帧发出去。
    pub fn push_control(&self, frame: Frame) {
        {
            let mut control = self.inner.control.lock().expect("控制队列锁中毒了");
            if control.len() >= CONTROL_QUEUE {
                // 队列满：丢最旧的（控制帧都是「越新越有用」）。
                control.pop_front();
            }
            control.push_back(frame);
        }
        self.inner.notify_control.notify_one();
    }

    /// 塞一个**光标形状位图**（只留最新的一份）。
    ///
    /// 形状帧比状态帧大（几十 KB），而且主控端按编号缓存 ——
    /// 旧的形状发过去也是白费带宽。
    pub fn push_shape(&self, frame: Frame) {
        {
            let mut shape = self.inner.shape.lock().expect("光标形状槽锁中毒了");
            *shape = Some(frame);
        }
        self.inner.notify_control.notify_one();
    }

    /// 塞一个**光标状态**（只留最新的一份）。
    ///
    /// **为什么合并**：鼠标位置是「状态」不是「事件」—— 攒一堆再发毫无意义
    ///（用户看到的是旧位置），而且高频插队会把画面饿死。
    pub fn push_cursor(&self, frame: Frame) {
        {
            let mut cursor = self.inner.cursor.lock().expect("光标状态槽锁中毒了");
            *cursor = Some(frame);
        }
        self.inner.notify_control.notify_one();
    }

    /// 塞一个**视频帧**（排队等位）。
    ///
    /// 返回 true = 为了塞这一帧**丢了一个旧帧**（链路跟不上的信号）。
    ///
    /// ## 丢帧时为什么还要「等关键帧」
    ///
    /// H.264 的 P 帧是**差分编码**，它引用的是**前一帧**。
    /// 中间丢一帧 ⇒ 后面那一串 P 帧**全都解不出来**
    /// （真机症状：马赛克、错位、绿屏 —— 用户说的「花屏」）。
    ///
    /// 所以这里做两件事：
    ///
    /// 1. **丢帧时把队列清空**（不是只丢最旧的一帧）——
    ///    队列里剩下的那些 P 帧**全都引用了已经丢掉的帧**，
    ///    留着它们只会让主控端解出一段花屏；
    /// 2. **置「等关键帧」** —— 在下一个 IDR 到来之前，
    ///    所有 P 帧一律丢掉（它们引用的是已经不存在的帧）。
    ///
    /// 调用方（[被控宿主](super::Host)）看到 `true` 就会
    /// **让编码器下一个帧出关键帧** ⇒ 解码链重建 ⇒ 花屏只持续一帧。
    pub fn push_video(&self, frame: Frame) -> bool {
        let size = frame.payload.len();
        // **记住见过的最大帧** —— 预算要能装下它（关键帧不能被丢）。
        self.inner
            .max_frame_bytes
            .fetch_max(size, Ordering::Relaxed);
        // **这一帧是不是关键帧**（只看标志位，不拷码流）。
        let is_keyframe = frame.kind == FrameType::Video
            && meshlink_core::desktop::frame::video_flags(&frame.payload)
                .is_some_and(|flags| flags & meshlink_core::desktop::frame::FLAG_KEYFRAME != 0);
        let dropped = {
            let mut video = self.inner.video.lock().expect("视频队列锁中毒了");
            // **正在等关键帧**：来的不是 IDR 就丢掉（它引用的帧已经没了）。
            if self.inner.awaiting_keyframe.load(Ordering::Relaxed) && !is_keyframe {
                return true;
            }
            if is_keyframe {
                // 关键帧到了 ⇒ 解码链重建，清掉「等关键帧」这个状态。
                self.inner.awaiting_keyframe.store(false, Ordering::Relaxed);
            }
            let mut dropped = false;
            // **按字节限流**：队列里的字节超了上限就腾地方。
            while !video.is_empty()
                && (video.len() >= VIDEO_QUEUE
                    || self.inner.video_bytes.load(Ordering::Relaxed) + size > self.video_budget())
            {
                if let Some(old) = video.pop_front() {
                    减字节(&self.inner, old.payload.len());
                    dropped = true;
                }
            }
            if dropped {
                // **队列里剩下的 P 帧全都引用了已经丢掉的帧** ⇒ 一并清掉。
                //
                // 不清的话：主控端会先收到一个残缺的 GOP ⇒ 花屏一直持续到下一个 IDR。
                while let Some(old) = video.pop_front() {
                    减字节(&self.inner, old.payload.len());
                }
                // **下一个帧必须是关键帧**（解码链要重建）。
                self.inner.awaiting_keyframe.store(true, Ordering::Relaxed);
            }
            video.push_back(frame);
            self.inner.video_bytes.fetch_add(size, Ordering::Relaxed);
            dropped
        };
        self.inner.notify_video.notify_one();
        dropped
    }

    /// **视频队列的字节预算**。
    ///
    /// `max(下限, 2 × 见过的最大帧)` —— **必须能装下一个完整的关键帧**，
    /// 否则 4K 的 IDR 会被当成「最旧的帧」丢掉，
    /// 主控端就永远收不到关键帧（画面一直花着）。
    fn video_budget(&self) -> usize {
        let max_frame = self.inner.max_frame_bytes.load(Ordering::Relaxed);
        // **3 倍而不是 2 倍**：要能装下「一个 IDR + 两个 P 帧」——
        // 丢帧时清空队列后要立刻能塞进关键帧 + 后续帧，
        // 2 倍的话关键帧刚进来就把预算用光，下一帧又得丢（⇒ 反复抖）。
        VIDEO_QUEUE_BYTES.max(max_frame.saturating_mul(3))
    }

    /// **现在是不是在等关键帧**（丢过帧）。
    pub fn awaiting_keyframe(&self) -> bool {
        self.inner.awaiting_keyframe.load(Ordering::Relaxed)
    }

    /// 取下一帧（**控制优先**，但会给视频帧留位）。
    ///
    /// 队列空了就等着；写任务收工（close）后返回 None。
    ///
    /// **为什么等两个信号**：这个取法是「混合队列」的
    /// （老主控端没有控制桥时，控制帧与视频帧走同一个写任务），
    /// 而视频与控制的唤醒信号是分开的 ⇒ **两个都要等**。
    pub async fn next(&self) -> Option<Frame> {
        loop {
            if let Some(frame) = self.pop() {
                return Some(frame);
            }
            if self.inner.closed.load(Ordering::Acquire) {
                return None;
            }
            // notify_one 在没有等待者时会**存一个许可** ⇒ 不会漏唤醒。
            tokio::select! {
                _ = self.inner.notify_video.notified() => {}
                _ = self.inner.notify_control.notified() => {}
            }
        }
    }

    /// 取下一个**视频帧**（给「视频专用写任务」用）。
    ///
    /// **为什么要单独的取法**：视频与控制**各走一条写任务**
    /// （见 [`super::Host::pump`]）——
    /// 控制桥一慢（守护进程那边停止读）就把视频写拖停，
    /// 画面直接停住（真机踩过：控制通道把「控制帧不排队」的效果反转了）。
    ///
    /// 两个任务**各写各的 socket** ⇒ 互不阻塞。
    pub async fn next_video(&self) -> Option<Frame> {
        loop {
            let frame = {
                let mut video = self.inner.video.lock().expect("视频队列锁中毒了");
                video.pop_front().inspect(|frame| {
                    减字节(&self.inner, frame.payload.len());
                })
            };
            if let Some(frame) = frame {
                return Some(frame);
            }
            if self.inner.closed.load(Ordering::Acquire) {
                return None;
            }
            self.inner.notify_control.notified().await;
        }
    }

    /// 取下一个**控制帧**（给「控制专用写任务」用）。
    ///
    /// **顺序很重要**：形状帧必须在光标状态帧之前 ——
    /// 主控端按编号缓存位图，顺序反了会用旧图案画新编号。
    pub async fn next_control(&self) -> Option<Frame> {
        loop {
            let frame = {
                let mut control = self.inner.control.lock().expect("控制队列锁中毒了");
                let mut shape = self.inner.shape.lock().expect("光标形状槽锁中毒了");
                let mut cursor = self.inner.cursor.lock().expect("光标状态槽锁中毒了");
                if let Some(frame) = shape.take() {
                    Some(frame)
                } else if let Some(frame) = cursor.take() {
                    Some(frame)
                } else {
                    control.pop_front()
                }
            };
            if let Some(frame) = frame {
                return Some(frame);
            }
            if self.inner.closed.load(Ordering::Acquire) {
                return None;
            }
            self.inner.notify_control.notified().await;
        }
    }

    /// 收工：写任务下一次取帧时拿到 None 并退出。
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.notify_video.notify_waiters();
        self.inner.notify_control.notify_waiters();
    }

    /// 取一帧（**不等待**）。
    fn pop(&self) -> Option<Frame> {
        let mut control = self.inner.control.lock().expect("控制队列锁中毒了");
        let mut shape = self.inner.shape.lock().expect("光标形状槽锁中毒了");
        let mut cursor = self.inner.cursor.lock().expect("光标状态槽锁中毒了");
        let mut video = self.inner.video.lock().expect("视频队列锁中毒了");
        if control.is_empty() && shape.is_none() && cursor.is_none() && video.is_empty() {
            return None;
        }
        let burst = self.inner.burst.load(Ordering::Relaxed);
        // 控制帧优先；但不能让它们把画面饿死。
        if !control.is_empty() && (video.is_empty() || burst < CONTROL_BURST as u64) {
            self.inner.burst.store(burst + 1, Ordering::Relaxed);
            return control.pop_front();
        }
        self.inner.burst.store(0, Ordering::Relaxed);
        // **形状帧必须在光标状态帧之前** —— 主控端按编号缓存位图，
        // 顺序反了会用旧图案画新编号。
        if let Some(frame) = shape.take() {
            return Some(frame);
        }
        // 光标状态：只留最新的一份（见 push_cursor）。
        if let Some(frame) = cursor.take() {
            return Some(frame);
        }
        if let Some(frame) = video.pop_front() {
            减字节(&self.inner, frame.payload.len());
            return Some(frame);
        }
        control.pop_front()
    }
}

/// **写任务的句柄**：会话结束时自动收工（不留野任务）。
///
/// 会话可能在任何地方结束（对端关流、链路断、空闲超时……），
/// 所以用 Drop 兜底 —— 不用在每个返回点都记得收工。
pub struct WriterTask(Option<tokio::task::JoinHandle<()>>);

impl WriterTask {
    /// 接管一个写任务。
    pub fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }
}

impl Drop for WriterTask {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// 扣掉视频队列的字节数（**饱和减**，别让它绕回去）。
fn 减字节(inner: &Inner, n: usize) {
    let _ = inner
        .video_bytes
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            Some(value.saturating_sub(n))
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshlink_core::desktop::frame::FrameType;

    fn frame(kind: FrameType, tag: u8) -> Frame {
        Frame {
            kind,
            payload: vec![tag],
        }
    }

    /// **控制帧插队**：视频帧先到，控制帧后到 ⇒ 控制帧先发。
    #[tokio::test]
    async fn 控制帧插到视频帧前面() {
        let writer = FrameWriter::new();
        writer.push_video(frame(FrameType::Video, 1));
        writer.push_control(frame(FrameType::Pong, 2));
        let first = writer.next().await.expect("有帧");
        assert_eq!(first.kind, FrameType::Pong, "控制帧要先发");
        let second = writer.next().await.expect("有帧");
        assert_eq!(second.kind, FrameType::Video);
    }

    /// **视频队列满了就腾地方**（实时画面宁可丢帧也不能延迟堆着）。
    ///
    /// **丢帧时整队列清空** —— 队列里剩下的 P 帧全都引用了已经丢掉的帧，
    /// 留着它们只会让主控端解出一段花屏。
    #[tokio::test]
    async fn 视频队列满了会腾地方() {
        let writer = FrameWriter::new();
        for tag in 0..VIDEO_QUEUE as u8 {
            assert!(!writer.push_video(frame(FrameType::Video, tag)), "还没满");
        }
        // 再塞一个 ⇒ 队列满了 ⇒ 腾地方（返回值 = 丢了东西）。
        assert!(writer.push_video(frame(FrameType::Video, 99)));
        // **整队列被清空**（只剩最后塞进去的那一帧）。
        let first = writer.next().await.expect("有帧");
        assert_eq!(first.payload, vec![99], "只剩最后那一帧");
    }

    /// **光标状态只留最新的**：鼠标位置是「状态」，攒一堆没有意义。
    #[tokio::test]
    async fn 光标状态只留最新的() {
        let writer = FrameWriter::new();
        writer.push_cursor(frame(FrameType::CursorState, 1));
        writer.push_cursor(frame(FrameType::CursorState, 2));
        writer.push_cursor(frame(FrameType::CursorState, 3));
        let first = writer.next().await.expect("有帧");
        assert_eq!(first.payload, vec![3], "只该发最新的那个位置");
        // 收工后再取：应当没有别的光标帧了（旧的都合并掉了）。
        writer.close();
        assert!(
            writer.next().await.is_none(),
            "旧的位置不该再发（用户看到的是旧位置）"
        );
    }

    /// **形状帧必须在光标状态帧之前**（主控端按编号缓存位图）。
    #[tokio::test]
    async fn 形状帧排在光标状态帧前面() {
        let writer = FrameWriter::new();
        writer.push_cursor(frame(FrameType::CursorState, 1));
        writer.push_shape(frame(FrameType::CursorShape, 2));
        let first = writer.next().await.expect("有帧");
        assert_eq!(first.kind, FrameType::CursorShape);
        let second = writer.next().await.expect("有帧");
        assert_eq!(second.kind, FrameType::CursorState);
    }

    /// **光标不能把画面饿死**：光标只占一个槽位，视频帧照发。
    #[tokio::test]
    async fn 光标不能把画面饿死() {
        let writer = FrameWriter::new();
        writer.push_video(frame(FrameType::Video, 1));
        // 模拟鼠标在动：一堆光标状态。
        for tag in 0..50u8 {
            writer.push_cursor(frame(FrameType::CursorState, tag));
        }
        let first = writer.next().await.expect("有帧");
        assert_eq!(first.kind, FrameType::CursorState, "光标优先于视频");
        let second = writer.next().await.expect("有帧");
        assert_eq!(second.kind, FrameType::Video, "光标不能把画面饿死");
    }

    /// **收工后取不到帧**（写任务据此退出）。
    #[tokio::test]
    async fn 收工后取不到帧() {
        let writer = FrameWriter::new();
        writer.close();
        assert!(writer.next().await.is_none(), "收工后不该再给帧");
    }

    /// 造一个视频帧（带关键帧标志）。
    fn video(tag: u8, keyframe: bool) -> Frame {
        let mut payload = vec![0u8; 9];
        payload[8] = if keyframe {
            meshlink_core::desktop::frame::FLAG_KEYFRAME
        } else {
            0
        };
        payload.push(tag);
        Frame {
            kind: FrameType::Video,
            payload,
        }
    }

    /// **丢帧之后必须等关键帧** —— 这是花屏的根因修复。
    ///
    /// H.264 的 P 帧引用前一帧：丢一帧 ⇒ 后面那串 P 帧全都解不出来。
    /// 所以丢帧后**非关键帧一律丢掉**，直到 IDR 到来重建解码链。
    #[tokio::test]
    async fn 丢帧后要等关键帧才放行() {
        let writer = FrameWriter::new();
        // **塞满队列**（帧数上限）⇒ 下一帧必然触发丢帧。
        for tag in 0..VIDEO_QUEUE as u8 {
            writer.push_video(video(tag, false));
        }
        let dropped = writer.push_video(video(100, false));
        assert!(dropped, "队列满了就该丢帧");
        assert!(writer.awaiting_keyframe(), "丢帧后要等关键帧");
        // **非关键帧要丢掉**（它引用的帧已经没了）。
        assert!(
            writer.push_video(video(101, false)),
            "等关键帧时 P 帧要被丢掉"
        );
        // **关键帧放行**（解码链重建）。
        assert!(!writer.push_video(video(102, true)), "关键帧不该被丢");
        assert!(!writer.awaiting_keyframe(), "关键帧到了就不等了");
    }

    /// **队列里剩下的 P 帧要跟着清掉** ——
    /// 它们引用的是已经丢掉的帧，留着只会让主控端解出一段花屏。
    #[tokio::test]
    async fn 丢帧后队列里剩下的帧要清掉() {
        let writer = FrameWriter::new();
        // 塞满队列（帧数上限）。
        for tag in 0..VIDEO_QUEUE as u8 {
            writer.push_video(video(tag, false));
        }
        // 再塞一帧 ⇒ 触发丢帧。
        assert!(writer.push_video(video(200, false)), "该丢帧了");
        // 队列里只剩最后那一帧（前面的 P 帧被连带清掉）。
        let first = writer.next_video().await.expect("还有帧");
        assert_eq!(first.payload[9], 200, "旧的 P 帧应该被连带清掉");
        // **没有别的帧了**（关掉写任务，让取帧直接返回 None 而不是干等）。
        writer.close();
        assert!(writer.next_video().await.is_none(), "不该还有别的帧");
    }

    /// **一个关键帧能装进队列** ——
    /// 否则它会被当成「最旧的帧」丢掉，主控端**永远收不到关键帧**
    /// （真机症状：画面一直花着）。
    #[tokio::test]
    async fn 关键帧装得进队列() {
        let writer = FrameWriter::new();
        // 一个 200 KiB 的关键帧（比默认预算 64 KiB 大得多）。
        let mut idr = video(1, true);
        idr.payload.resize(200 * 1024, 7);
        assert!(!writer.push_video(idr), "关键帧不该被丢");
        // 它还在队列里。
        let first = writer.next().await.expect("关键帧在队列里");
        assert_eq!(first.payload.len(), 200 * 1024);
    }
}
