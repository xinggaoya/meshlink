//! 接收端反馈 → 编码参数的决策（**纯函数**）。
//!
//! ## 策略
//!
//! 借 crossdesk 的 `MaintainResolution`：**降帧率 / 升 QP，不降分辨率** ——
//! 桌面上的文字一旦缩小就看不清了，宁可画面糙一点、动作糙一点。
//!
//! ## 为什么是纯函数
//!
//! 这段逻辑要在**被控端**跑，而被控端可能是 Linux / macOS ——
//! 写成纯函数，Windows CI 上就能测它的行为。

use crate::desktop::frame::Feedback;

/// 编码参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderParams {
    /// 量化参数（越小越清晰、码率越高）。
    pub qp: u32,
    /// 目标帧率。
    pub fps: u32,
    /// 强制关键帧的间隔（毫秒）。
    pub keyframe_interval_ms: u64,
    /// 连续多少轮反馈是「拥塞」的。
    ///
    /// **为什么要记这个**：降帧率是比调 QP 更重的手段 ——
    /// 画面已经糙了还是卡，才降帧率。所以要连续几次拥塞才动它。
    pub congested_streak: u32,
}

/// 一轮反馈的摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackSample {
    /// 本轮收到的帧数。
    pub recv_frames: u32,
    /// 本轮丢掉的帧数（**增量**，不是累计值）。
    pub lost_frames: u32,
    /// 本周期解码一帧的最坏耗时（毫秒）。
    pub dec_ms: u32,
    /// 本周期解码队列的延迟（毫秒）。
    pub queue_ms: u32,
    /// 最近 10 秒内收到的关键帧请求次数。
    pub keyframe_reqs: u32,
}

/// QP 的下限（再高就看不出画面了）。
pub const QP_MIN: u32 = 24;
/// QP 的上限。
pub const QP_MAX: u32 = 42;
/// **QP 的中间档**（开始明显降质了）。
///
/// **为什么要有**：被控端按 QP 判断「链路有多吃力」，
/// 而 QP 只有上限与下限两个刻度时，中间状态只能粗略地当“没降”。
/// 三档（正常 / 降质 / 很吃力）才能让关键帧间隔之类的策略**分级**。
pub const QP_MID: u32 = 34;
/// 初始 QP。
pub const QP_START: u32 = 28;
/// 帧率下限。
pub const FPS_MIN: u32 = 8;
/// 默认帧率。
pub const FPS_DEFAULT: u32 = 30;
/// 队列延迟超过这个值就算「积压」（毫秒）。
pub const QUEUE_HIGH_MS: u32 = 150;
/// 队列延迟低于这个值就算「健康」（毫秒）。
pub const QUEUE_LOW_MS: u32 = 40;
/// 连续多少轮拥塞才降帧率。
pub const CONGESTED_STREAK_TO_DROP_FPS: u32 = 3;
/// 关键帧请求的间隔（毫秒）。
pub const KEYFRAME_INTERVAL_MS: u64 = 2000;

/// 根据一轮反馈决定下一轮的编码参数。
///
/// `feedback.lost_frames` 是**本轮增量**（调用方负责从累计值里做差）——
/// 这样这个函数不依赖历史，可以单测。
pub fn decide(prev: &EncoderParams, feedback: &FeedbackSample) -> EncoderParams {
    let mut next = *prev;
    let congested = feedback.queue_ms > QUEUE_HIGH_MS || feedback.lost_frames > 0;
    if congested {
        next.congested_streak = next.congested_streak.saturating_add(1);
        // 积压了：先把质量降下来（涨 QP）。
        next.qp = (next.qp + 4).min(QP_MAX);
        // 连续几轮都积压 → 降帧率（宁可动作糙，不要延迟堆着）。
        if next.congested_streak >= CONGESTED_STREAK_TO_DROP_FPS {
            next.fps = (next.fps / 2).max(FPS_MIN);
        }
    } else {
        next.congested_streak = 0;
        if feedback.queue_ms < QUEUE_LOW_MS && next.qp > QP_MIN {
            // 队列健康：把质量慢慢加回来。
            next.qp = next.qp.saturating_sub(2).max(QP_MIN);
        }
    }
    next.keyframe_interval_ms = KEYFRAME_INTERVAL_MS;
    next
}

/// 关键帧请求是不是多得不对劲（说明主控端解码器起不来）。
///
/// 10 秒内请求 3 次以上，就该放弃这个会话了 ——
/// 不然它会一直要，画面还是花的。
pub fn should_request_keyframe(requests_in_10s: u32) -> bool {
    requests_in_10s >= 3
}

/// 累计的反馈 → 本轮的增量摘要。
///
/// `prev` 是上一轮的累计值（`None` = 这是第一轮）。
pub fn sample(prev: Option<&Feedback>, current: &Feedback) -> FeedbackSample {
    let lost = match prev {
        Some(prev) => current.lost_frames.wrapping_sub(prev.lost_frames),
        None => current.lost_frames,
    };
    FeedbackSample {
        recv_frames: current.recv_frames,
        lost_frames: lost,
        dec_ms: current.dec_ms,
        queue_ms: current.queue_ms,
        keyframe_reqs: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feedback_sample(queue_ms: u32, lost: u32) -> FeedbackSample {
        FeedbackSample {
            recv_frames: 100,
            lost_frames: lost,
            dec_ms: 5,
            queue_ms,
            keyframe_reqs: 0,
        }
    }

    #[test]
    fn 队列积压时调高_qp() {
        let prev = EncoderParams {
            qp: QP_START,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        let next = decide(&prev, &feedback_sample(300, 0));
        assert!(next.qp > prev.qp);
        assert_eq!(next.fps, prev.fps, "第一次只调 QP，不立刻降帧率");
    }

    #[test]
    fn 队列健康时回调_qp() {
        let prev = EncoderParams {
            qp: 32,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        let next = decide(&prev, &feedback_sample(10, 0));
        assert!(next.qp < prev.qp);
    }

    #[test]
    fn qp_有上下限() {
        let mut prev = EncoderParams {
            qp: QP_MAX,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        for _ in 0..10 {
            prev = decide(&prev, &feedback_sample(300, 0));
        }
        assert_eq!(prev.qp, QP_MAX);

        let mut prev = EncoderParams {
            qp: QP_MIN,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        for _ in 0..10 {
            prev = decide(&prev, &feedback_sample(10, 0));
        }
        assert_eq!(prev.qp, QP_MIN);
    }

    #[test]
    fn 连续拥塞才降帧率() {
        let mut prev = EncoderParams {
            qp: QP_START,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        prev = decide(&prev, &feedback_sample(300, 0));
        prev = decide(&prev, &feedback_sample(300, 0));
        prev = decide(&prev, &feedback_sample(300, 0));
        assert!(prev.fps < FPS_DEFAULT);
        assert!(prev.fps >= FPS_MIN);
    }

    #[test]
    fn 拥塞恢复了就清零连续计数() {
        let mut prev = EncoderParams {
            qp: QP_START,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        prev = decide(&prev, &feedback_sample(300, 0));
        prev = decide(&prev, &feedback_sample(300, 0));
        assert_eq!(prev.congested_streak, 2);
        prev = decide(&prev, &feedback_sample(10, 0));
        assert_eq!(prev.congested_streak, 0, "队列健康了就重新计数");
    }

    #[test]
    fn 关键帧请求过多判定为解码器起不来() {
        assert!(!should_request_keyframe(2));
        assert!(should_request_keyframe(3));
    }

    #[test]
    fn 丢帧也算拥塞() {
        let prev = EncoderParams {
            qp: QP_START,
            fps: FPS_DEFAULT,
            keyframe_interval_ms: 2000,
            congested_streak: 0,
        };
        let next = decide(&prev, &feedback_sample(10, 3));
        assert!(next.qp > prev.qp, "队列看着健康但丢了帧，也要降质量");
    }

    #[test]
    fn 累计值转增量() {
        let prev = Feedback {
            recv_frames: 10,
            lost_frames: 2,
            dec_ms: 1,
            queue_ms: 1,
            ..Default::default()
        };
        let current = Feedback {
            recv_frames: 20,
            lost_frames: 5,
            dec_ms: 3,
            queue_ms: 7,
            ..Default::default()
        };
        let sample = sample(Some(&prev), &current);
        assert_eq!(sample.lost_frames, 3, "增量是本轮新丢的帧数");
        assert_eq!(sample.queue_ms, 7);
    }

    #[test]
    fn 第一轮的丢帧数就是累计值() {
        let current = Feedback {
            recv_frames: 20,
            lost_frames: 5,
            dec_ms: 3,
            queue_ms: 7,
            ..Default::default()
        };
        assert_eq!(sample(None, &current).lost_frames, 5);
    }
}
