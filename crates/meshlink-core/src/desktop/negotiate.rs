//! 主控端与被控端的**参数协商**（纯函数）。
//!
//! ## 为什么要协商
//!
//! 主控端只能说「我最多要这么大、这么快」，被控端要结合**自己屏幕的实际大小**
//! 与**当前链路的实际情况**（直连还是中继）取交集 ——
//! 两边都按同一套规则算，才能得到一致的结果。

use serde::{Deserialize, Serialize};

/// 主控端发来的期望。
///
/// **字段全部 `#[serde(default)]`**：以后加字段不会把老版本客户端的握手搞坏
/// （老版本发来的 JSON 缺的字段用默认值，新版本多发的字段直接忽略）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hello {
    /// 协议版本（不是 1 就回 `End{unsupported}`）。
    pub ver: u32,
    /// 视频编码（本期只有 `h264`）。
    pub codec: String,
    /// 想要的最大宽度（0 = 不限制）。
    pub max_w: u32,
    /// 想要的最大高度（0 = 不限制）。
    pub max_h: u32,
    /// 想要的最大帧率（0 = 不限制）。
    pub max_fps: u32,
    /// 想要的码率（千比特每秒）。
    pub bitrate_kbps: u32,
    /// 选中的显示器序号（`None` = 主显示器）。
    pub monitor: Option<u32>,
    /// 要不要发送输入事件。
    pub controls: bool,
    /// **能力位**（见 [`crate::desktop::frame::caps`]）：0 = 一期对端。
    pub caps: u32,
    /// 分辨率策略：`host` / `viewer` / `preset`
    /// （旧值 `follow_host` / `follow_viewer` / `custom` 仍认；空 = `host`）。
    pub scale_mode: String,
    /// 主控端**视频内容区**的像素宽（`follow_viewer` 时用）。
    pub viewer_w: u32,
    /// 主控端**视频内容区**的像素高（`follow_viewer` 时用）。
    pub viewer_h: u32,
    /// 想要硬编码（被控端没有就回落软编，`HelloAck.encoder` 里说明实际用的）。
    pub prefer_hw: bool,
}

impl Default for Hello {
    fn default() -> Self {
        Self {
            ver: 1,
            codec: "h264".to_string(),
            max_w: 0,
            max_h: 0,
            max_fps: 0,
            bitrate_kbps: 0,
            monitor: None,
            controls: false,
            caps: 0,
            scale_mode: String::new(),
            viewer_w: 0,
            viewer_h: 0,
            prefer_hw: false,
        }
    }
}

/// 一个显示器的位置与大小。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorInfo {
    /// 显示器序号。
    pub id: u32,
    /// 在虚拟桌面里的左上角横坐标。
    pub x: i32,
    /// 在虚拟桌面里的左上角纵坐标。
    pub y: i32,
    /// 宽度（像素）。
    pub w: u32,
    /// 高度（像素）。
    pub h: u32,
}

/// 被控端回的应答。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelloAck {
    /// 视频编码。
    pub codec: String,
    /// 实际用的宽度。
    pub w: u32,
    /// 实际用的高度。
    pub h: u32,
    /// 实际用的帧率。
    pub fps: u32,
    /// 编码器标识。
    pub encoder: String,
    /// 可选的显示器列表。
    pub monitors: Vec<MonitorInfo>,
    /// **被控端的能力位**（主控端据此决定能不能发新帧类型）。
    pub caps: u32,
    /// 编码器与显示器刷新率共同约束的**帧率上限**（实际生效值看 `fps`）。
    pub max_fps: u32,
    /// 实际用的码率（千比特每秒）。
    ///
    /// 主控端工具栏要显示「实际生效值」，所以被控端必须把它报上来
    /// （主控端没给码率时是被控端按尺寸与帧率算的）。
    pub bitrate_kbps: u32,
}

impl Default for HelloAck {
    fn default() -> Self {
        Self {
            codec: "h264".to_string(),
            w: 0,
            h: 0,
            fps: 0,
            encoder: "openh264".to_string(),
            monitors: Vec::new(),
            caps: 0,
            max_fps: 0,
            bitrate_kbps: 0,
        }
    }
}

/// 按码率定**编码尺寸上限**（像素数上限 → 宽高）。
///
/// 软编 OpenH264 在 30 fps 下的甜点：1080p 要 8 Mbps、1440p 要 14 Mbps、4K 软编扛不住
/// （上限 1440p）。主控端说「不限制」（`max_* = 0`）时由这里兜底，
/// 否则 4K 屏会被压成 1080p（文字糊）或者原样 4K 软编（卡成幻灯片）。
///
/// 返回 `(最大宽, 最大高)`：**保持 16:9 的档位**，调用方再按实际屏幕等比缩。
pub fn encode_size_cap(bitrate_kbps: u32) -> (u32, u32) {
    if bitrate_kbps >= 14_000 {
        (2560, 1440)
    } else if bitrate_kbps >= 7_000 {
        (1920, 1080)
    } else if bitrate_kbps >= 3_500 {
        (1280, 720)
    } else {
        (960, 540)
    }
}

/// 默认码率（千比特每秒）：桌面内容 1080p 的甜点。
pub const DEFAULT_BITRATE_KBPS: u32 = 8_000;

/// 合并主控端的期望与被控端的实际情况。
///
/// `screen` 是被控端**当前显示器**的分辨率；`max_fps_cap` 是被控端的帧率上限。
/// 主控端说的 `0` 表示「不限制」，这时取被控端的值。
///
/// 显示器列表**不在这里填** —— 由被控端调用方补（它才知道自己有几块屏）。
pub fn merge_hello(hello: &Hello, screen: (u32, u32), max_fps_cap: u32) -> HelloAck {
    let (sw, sh) = screen;
    // **主控端说不限制时，由码率兜底**（否则 4K 屏会原样软编）。
    let (cap_w, cap_h) = encode_size_cap(if hello.bitrate_kbps == 0 {
        DEFAULT_BITRATE_KBPS
    } else {
        hello.bitrate_kbps
    });
    let max_w = if hello.max_w == 0 {
        cap_w.min(sw)
    } else {
        hello.max_w.min(sw).min(cap_w)
    };
    let max_h = if hello.max_h == 0 {
        cap_h.min(sh)
    } else {
        hello.max_h.min(sh).min(cap_h)
    };
    let (w, h) = if sw == 0 || sh == 0 {
        (0, 0)
    } else if max_w >= sw && max_h >= sh {
        (sw & !1, sh & !1)
    } else {
        // 等比放入 (max_w, max_h) 矩形内，用 u64 避免大分辨率乘法溢出。
        let by_w_h = (sh as u64 * max_w as u64 / sw as u64) as u32;
        if by_w_h <= max_h {
            (max_w & !1, by_w_h & !1)
        } else {
            let by_h_w = (sw as u64 * max_h as u64 / sh as u64) as u32;
            (by_h_w & !1, max_h & !1)
        }
    };
    let fps = if hello.max_fps == 0 {
        max_fps_cap
    } else {
        hello.max_fps.min(max_fps_cap)
    };
    HelloAck {
        codec: "h264".to_string(),
        w,
        h,
        fps,
        encoder: "openh264".to_string(),
        monitors: Vec::new(),
        caps: 0,
        max_fps: fps,
        bitrate_kbps: hello.bitrate_kbps,
    }
}

// ---------------------------------------------------------------------------
// 二期：分辨率策略 / 码率公式 / H.264 Level
// ---------------------------------------------------------------------------

/// 能力位的扁平别名（`frame::caps` 里的常量）。
pub use crate::desktop::frame::caps::{
    ALL as CAPS_ALL, CONTROL_CHANNEL as CAP_CONTROL_CHANNEL, CURSOR_CHANNEL as CAP_CURSOR_CHANNEL,
    DISPLAY_MODE as CAP_DISPLAY_MODE, LATENCY_PROBE as CAP_LATENCY_PROBE,
    PRIVACY_SCREEN as CAP_PRIVACY_SCREEN, SECURE_DESKTOP as CAP_SECURE_DESKTOP,
    SET_DISPLAY as CAP_SET_DISPLAY,
};

/// 分辨率档位阶梯（借 crossdesk 的做法）。
///
/// 缩放后取**最接近的档位**，再夹到实际可用范围内。
pub const RESOLUTION_STEPS: [(u32, u32); 8] = [
    (320, 180),
    (480, 270),
    (640, 360),
    (960, 540),
    (1280, 720),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
];

/// 编码器的能力上限（决定协商能到多大）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderCaps {
    /// 最大宽度（像素）。
    pub max_w: u32,
    /// 最大高度（像素）。
    pub max_h: u32,
    /// 最大帧率。
    pub max_fps: u32,
}

impl Default for EncoderCaps {
    fn default() -> Self {
        // **默认按软编的上限**：调用方拿不到编码器时就该假设最保守的那个，
        // 不能按「OpenH264 理论上能编 4K」去协商 —— 4K 软编只有十几帧，
        // 而 4K60 的硬编在消费级 MFT 上会直接把进程带走（见 HANDOFF §4.7·一 57）。
        SOFT_CAPS
    }
}

/// 软编（OpenH264）的**安全上限**：1080p30。
///
/// OpenH264 在 1080p 实测约 20~50 ms/帧（视 CPU），4K 要 150 ms/帧以上 ——
/// 协商到 4K 只会得到一个「能连上但画面像幻灯片」的会话。
/// 更高的分辨率只用于**显式**的显示模式切换，不参与自动跟随。
pub const SOFT_CAPS: EncoderCaps = EncoderCaps {
    max_w: 1920,
    max_h: 1080,
    max_fps: 30,
};

/// 硬编（Media Foundation）的**安全上限**：4K、60fps（4K 另有 30fps 的帧率封顶，见 [`fps_limit`]）。
///
/// 以前收到 1440p / 1080p，是因为真机上「切到 4K 就崩」—— 后来查明那是
/// **换编码器后旧尺寸的帧被送进了新 MFT**（越界读），与 4K 本身无关，已经修掉。
pub const HW_CAPS: EncoderCaps = EncoderCaps {
    max_w: 3840,
    max_h: 2160,
    max_fps: 60,
};

/// 超过这么多像素（比 1440p 大，也就是 4K 一档）的画面，帧率封顶 30。
const BIG_FRAME_PIXELS: u64 = 2560 * 1440;
/// 4K 一档的帧率上限。
const BIG_FRAME_MAX_FPS: u32 = 30;

/// 按「软编 / 硬编」取安全上限。
///
/// **这是被控端唯一的权威口径**：`Hello` / `SetDisplay` / 窗口自适应
/// 都要用它夹一次。
pub fn encoder_caps(hardware: bool) -> EncoderCaps {
    if hardware {
        HW_CAPS
    } else {
        SOFT_CAPS
    }
}

/// 在编码器上限之下，再按**画面大小**限帧率。
///
/// 4K 一帧「抓屏 + 转换」要 75~100 ms（真机），60fps 是跑不到的 —— 与其让编码器
/// 按说好的 60fps 配码率、实际只出十几帧，不如如实按 30 协商。
pub fn fps_limit(caps: EncoderCaps, w: u32, h: u32) -> u32 {
    if u64::from(w) * u64::from(h) > BIG_FRAME_PIXELS {
        caps.max_fps.min(BIG_FRAME_MAX_FPS)
    } else {
        caps.max_fps
    }
}

/// 按**尺寸与帧率**算目标码率（千比特每秒）。
///
/// `bitrate = 0.0027 kbps/像素 × w × h × √(fps / 30)`
///
/// 系数 0.0027 来自 crossdesk 的实测标定（30 fps 下锐利的 H.264 桌面文字）；
/// 帧率用**平方根**缩放而不是线性 —— 时域预测下 60 fps 并不需要两倍码率。
///
/// 验算：1920 × 1080 × 0.0027 = 5598.72 → 5599 kbps（≈5.6 Mbps @30fps）。
pub fn bitrate_for(w: u32, h: u32, fps: u32) -> u32 {
    if w == 0 || h == 0 {
        return 0;
    }
    let fps = fps.max(1);
    let base = 0.0027 * w as f64 * h as f64;
    let scaled = base * (fps as f64 / 30.0).sqrt();
    scaled.round() as u32
}

/// H.264 的 Level（`level_idc`：40 = 4.0，42 = 4.2，…）。
///
/// 表按设计文档 §4.7。**144 fps 任何 Level 都不支持**（要 6.x，消费级
/// 硬编 MFT 不做）—— 调用方要靠 [`EncoderCaps::max_fps`] 先挡住。
pub fn level_for(w: u32, h: u32, fps: u32) -> u32 {
    /// (level_idc, 最大宽, 最大高, 最大帧率)
    const LEVELS: [(u32, u32, u32, u32); 8] = [
        (30, 720, 480, 30),
        (31, 1280, 720, 30),
        (40, 1920, 1080, 30),
        (42, 1920, 1080, 60),
        (50, 2560, 1440, 30),
        (51, 2560, 1440, 60),
        (51, 3840, 2160, 30),
        (52, 3840, 2160, 60),
    ];
    for (level, max_w, max_h, max_fps) in LEVELS {
        if w <= max_w && h <= max_h && fps <= max_fps {
            return level;
        }
    }
    // 超表（144 fps / 8K）→ 最高的 Level，交给调用方兜底。
    LEVELS[LEVELS.len() - 1].0
}

/// 把 `(sw, sh)` 等比缩到能放进 `(bw, bh)` 盒子里（**不放大**，宽高对齐偶数）。
pub fn fit_inside(sw: u32, sh: u32, bw: u32, bh: u32) -> (u32, u32) {
    if sw == 0 || sh == 0 || bw == 0 || bh == 0 {
        return (sw, sh);
    }
    let scale = (bw as f64 / sw as f64).min(bh as f64 / sh as f64).min(1.0);
    let w = (((sw as f64 * scale).round() as u32) & !1).max(2);
    let h = (((sh as f64 * scale).round() as u32) & !1).max(2);
    (w, h)
}

/// 把分辨率策略归一化到新取值。
///
/// **旧的三个取值继续有效**（老前端发旧值照样认）：
/// - `follow_host` → `host`
/// - `follow_viewer` → `viewer`
/// - `custom` → `preset`
///
/// 未知值（含空串）按 `host` 处理 —— 最保守，
/// 不会让被控端去编一个离谱的尺寸。
pub fn normalize_scale_mode(raw: &str) -> &'static str {
    match raw {
        "viewer" | "follow_viewer" => "viewer",
        "preset" | "custom" => "preset",
        _ => "host",
    }
}

/// 二期协商：按分辨率策略算实际的编码尺寸、帧率与码率。
///
/// **方向是单向的**：用户给了码率 → 码率夹尺寸（一期的
/// [`encode_size_cap`]）；没给 → 尺寸定码率（[`bitrate_for`]）。不会成环。
///
/// * `scale_mode = "viewer"` → 按主控端**视频内容区**的尺寸等比缩放；
/// * `scale_mode = "preset"` → 用 `max_w` × `max_h`；
/// * 其它（含空串）→ 跟随被控端显示器原始尺寸。
///
/// `refresh_hz` 是被控端显示器的刷新率（与编码器上限、请求帧率取小）。
pub fn merge_hello_v2(
    hello: &Hello,
    screen: (u32, u32),
    caps: &EncoderCaps,
    refresh_hz: u32,
    host_caps: u32,
) -> HelloAck {
    // 1) 目标尺寸。
    let (mut w, mut h) = match normalize_scale_mode(&hello.scale_mode) {
        "viewer" => {
            if hello.viewer_w > 0 && hello.viewer_h > 0 {
                let (mut vw, mut vh) =
                    fit_inside(screen.0, screen.1, hello.viewer_w, hello.viewer_h);
                // 下限：不要缩到 960×540 以下（除非主控窗口本身就小）。
                if (vw < 960 || vh < 540) && hello.viewer_w >= 960 && hello.viewer_h >= 540 {
                    let scale = (960.0 / vw as f64).max(540.0 / vh as f64);
                    vw = ((vw as f64 * scale).round() as u32) & !1;
                    vh = ((vh as f64 * scale).round() as u32) & !1;
                }
                (vw, vh)
            } else {
                screen
            }
        }
        "preset" => {
            if hello.max_w > 0 && hello.max_h > 0 {
                (hello.max_w & !1, hello.max_h & !1)
            } else {
                screen
            }
        }
        _ => screen,
    };

    // 2) 夹到**编码器安全上限**（等比）。
    //
    // `caps` 由被控端按「软编 / 硬编」给（[`SOFT_CAPS`] / [`HW_CAPS`]），
    // 不是「理论上能编多大」。4K 屏 + 跟随主控窗口曾经协商到 4K60，
    // 硬编 MFT 建起来就崩，主控端表现为**进入即黑屏**。
    if w > caps.max_w || h > caps.max_h {
        let (nw, nh) = fit_inside(w, h, caps.max_w, caps.max_h);
        w = nw;
        h = nh;
    }
    // 宽高必须是偶数（I420/NV12 都是 2×2 下采样）。
    w = (w & !1).max(2);
    h = (h & !1).max(2);

    // 3) 夹到码率档位（一期的「码率 → 尺寸上限」）。只在**用户给了码率**时用。
    if hello.bitrate_kbps > 0 {
        let (cw, ch) = encode_size_cap(hello.bitrate_kbps);
        if w > cw || h > ch {
            let (nw, nh) = fit_inside(w, h, cw, ch);
            w = nw;
            h = nh;
        }
    }

    // 4) 帧率：请求、上限、显示器刷新率取小。
    //
    // 主控端没给（0）时默认 **30**：60 是「用户显式选择」才开的档位，
    // 一进来就按 60 协商会让窗口自适应立刻触发一次高码率重建。
    let requested_fps = if hello.max_fps == 0 {
        30
    } else {
        hello.max_fps
    };
    let fps = requested_fps
        .min(fps_limit(*caps, w, h))
        .min(if refresh_hz == 0 {
            u32::MAX
        } else {
            refresh_hz
        })
        .max(1);

    // 5) 码率：用户给了就用，否则按尺寸与帧率算。
    let bitrate_kbps = if hello.bitrate_kbps > 0 {
        hello.bitrate_kbps
    } else {
        bitrate_for(w, h, fps)
    };

    HelloAck {
        codec: "h264".to_string(),
        w,
        h,
        fps,
        encoder: "openh264".to_string(),
        monitors: Vec::new(),
        // **`HelloAck.caps` 是「被控端的能力位」**（不是回显主控端的）。
        // 主控端据此决定能不能给被控端发新帧类型；
        // 反过来，主控端的能力位在 `Hello.caps` 里。
        // **掩码是「已知能力位」的并集** —— 被控端声明了新位（光标通道 /
        // 延迟探测 / 控制通道）也要能透过去，否则主控端永远看不到被控端支持新功能。
        //
        // **控制通道漏在这里的后果很隐蔽**（2026-12-02 实测踩到）：
        // 主控端看不到这个位 ⇒ 不开控制流 ⇒ 被控端已经把控制帧写进控制桥，
        // 却没人收 ⇒ **控制帧全丢**（心跳 / 光标状态 / 分辨率回执 / 延迟应答
        // 全没有，而视频帧正常 —— 看着像「界面没画」，其实是通道没开）。
        caps: host_caps & (CAPS_ALL | CAP_CURSOR_CHANNEL | CAP_LATENCY_PROBE | CAP_CONTROL_CHANNEL),
        max_fps: caps.max_fps,
        bitrate_kbps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        Hello {
            ver: 1,
            codec: "h264".into(),
            max_w: 1920,
            max_h: 1080,
            max_fps: 30,
            bitrate_kbps: 8000,
            monitor: None,
            controls: true,
            // 二期新增字段用默认值（加字段时不必改这里）。
            ..Default::default()
        }
    }

    #[test]
    fn 码率公式对得上_1080p30_的_5_6_mbps() {
        // 0.0027 kbps/像素 × 1920 × 1080 = 5598.72 → 5599
        assert_eq!(bitrate_for(1920, 1080, 30), 5599);
    }

    #[test]
    fn 码率随帧率按平方根缩放而不是翻倍() {
        let base = bitrate_for(1920, 1080, 30);
        let sixty = bitrate_for(1920, 1080, 60);
        let ratio = sixty as f64 / base as f64;
        assert!(
            (ratio - 2f64.sqrt()).abs() < 0.01,
            "60fps 的码率应是 30fps 的 √2 倍（比例 {ratio}）"
        );
    }

    #[test]
    fn 尺寸档位表是_从_180p_到_4k() {
        assert_eq!(RESOLUTION_STEPS.len(), 8);
        assert_eq!(RESOLUTION_STEPS[0], (320, 180));
        assert_eq!(RESOLUTION_STEPS[7], (3840, 2160));
    }

    #[test]
    fn level_表覆盖常见档位() {
        assert_eq!(level_for(1920, 1080, 30), 40);
        assert_eq!(level_for(1920, 1080, 60), 42);
        assert_eq!(level_for(2560, 1440, 30), 50);
        assert_eq!(level_for(2560, 1440, 60), 51);
        assert_eq!(level_for(3840, 2160, 30), 51);
        assert_eq!(level_for(3840, 2160, 60), 52);
    }

    #[test]
    fn 跟随主控窗口时尺寸被夹到主控窗口内() {
        let hello = Hello {
            caps: CAP_SET_DISPLAY,
            scale_mode: "follow_viewer".into(),
            viewer_w: 1600,
            viewer_h: 900,
            max_fps: 60,
            ..Default::default()
        };
        let caps = EncoderCaps {
            max_w: 3840,
            max_h: 2160,
            max_fps: 60,
        };
        let ack = merge_hello_v2(&hello, (3840, 2160), &caps, 60, CAPS_ALL);
        assert!((ack.w, ack.h) == (1600, 900), "得到 {:?}", (ack.w, ack.h));
        assert_eq!(ack.fps, 60);
    }

    #[test]
    fn 跟随被控端时尺寸是屏幕尺寸但不超过编码器上限() {
        let hello = Hello {
            caps: CAP_SET_DISPLAY,
            scale_mode: "follow_host".into(),
            max_fps: 60,
            ..Default::default()
        };
        let caps = EncoderCaps {
            max_w: 3840,
            max_h: 2160,
            max_fps: 60,
        };
        let ack = merge_hello_v2(&hello, (3840, 2160), &caps, 60, CAPS_ALL);
        assert_eq!((ack.w, ack.h), (3840, 2160));

        // 软编上限 1080p / 30fps
        let soft = EncoderCaps {
            max_w: 1920,
            max_h: 1080,
            max_fps: 30,
        };
        let ack = merge_hello_v2(&hello, (3840, 2160), &soft, 144, CAPS_ALL);
        assert_eq!((ack.w, ack.h), (1920, 1080));
        assert_eq!(ack.max_fps, 30);
        assert_eq!(ack.fps, 30);
    }

    #[test]
    fn 没给码率时按尺寸与帧率算() {
        let hello = Hello {
            caps: CAP_SET_DISPLAY,
            scale_mode: "follow_host".into(),
            max_fps: 30,
            bitrate_kbps: 0,
            ..Default::default()
        };
        let caps = EncoderCaps {
            max_w: 1920,
            max_h: 1080,
            max_fps: 30,
        };
        let ack = merge_hello_v2(&hello, (1920, 1080), &caps, 60, CAPS_ALL);
        assert_eq!(ack.bitrate_kbps, 5599);
    }

    #[test]
    fn 给了码率时按码率档位夹尺寸() {
        let hello = Hello {
            caps: CAP_SET_DISPLAY,
            scale_mode: "follow_host".into(),
            max_fps: 30,
            bitrate_kbps: 8000,
            ..Default::default()
        };
        let caps = EncoderCaps {
            max_w: 3840,
            max_h: 2160,
            max_fps: 60,
        };
        // 8 Mbps 档 → 1920×1080 上限（`encode_size_cap`）。
        let ack = merge_hello_v2(&hello, (3840, 2160), &caps, 60, CAPS_ALL);
        assert_eq!((ack.w, ack.h), (1920, 1080));
        assert_eq!(ack.bitrate_kbps, 8000);
    }

    #[test]
    fn ack_的_caps_是被控端的能力位而不是回显主控端() {
        let mut hello = hello();
        hello.caps = CAP_SET_DISPLAY;
        let caps = EncoderCaps {
            max_w: 3840,
            max_h: 2160,
            max_fps: 60,
        };
        // 被控端只支持 `SET_DISPLAY`（不支持安全桌面）。
        let ack = merge_hello_v2(&hello, (1920, 1080), &caps, 60, CAP_SET_DISPLAY);
        assert_eq!(ack.caps, CAP_SET_DISPLAY);
        // 被控端的能力位与主控端的不同，**以被控端的为准**。
        let ack2 = merge_hello_v2(
            &hello,
            (1920, 1080),
            &caps,
            60,
            CAP_SET_DISPLAY | CAP_SECURE_DESKTOP,
        );
        assert_eq!(ack2.caps, CAP_SET_DISPLAY | CAP_SECURE_DESKTOP);
        // 主控端声明了但被控端不支持的位，**不能**出现在 ack 里。
        let ack3 = merge_hello_v2(&hello, (1920, 1080), &caps, 60, 0);
        assert_eq!(ack3.caps, 0);
    }

    /// **控制通道能力位必须透传给主控端**（2026-12-02 跨公网实测踩到的坑）。
    ///
    /// 漏了它，后果很隐蔽：主控端看不到这个位 ⇒ **不开控制流** ⇒
    /// 被控端已经把控制帧写进控制桥，却没人收 ⇒ **控制帧全丢**
    /// （心跳 / 光标状态 / 分辨率回执 / 延迟应答全没有，
    /// 而视频帧正常 —— 看着像「界面没画」，其实是通道没开）。
    #[test]
    fn 控制通道能力位要透传给主控端() {
        let mut hello = hello();
        hello.caps = CAP_SET_DISPLAY;
        let caps = EncoderCaps {
            max_w: 3840,
            max_h: 2160,
            max_fps: 60,
        };
        let ack = merge_hello_v2(
            &hello,
            (1920, 1080),
            &caps,
            60,
            CAP_SET_DISPLAY | CAP_CONTROL_CHANNEL,
        );
        assert_ne!(
            ack.caps & CAP_CONTROL_CHANNEL,
            0,
            "主控端看不到这个位就不会开控制流（控制帧会全丢）"
        );
    }

    #[test]
    fn 老版本_hello_补齐默认值后能力位为零() {
        let hello: Hello = serde_json::from_str(r#"{"ver":1,"codec":"h264"}"#).unwrap();
        assert_eq!(hello.caps, 0);
        assert_eq!(hello.scale_mode, "");
        assert!(!hello.prefer_hw);
    }

    #[test]
    fn 分辨率取请求与屏幕的较小值() {
        let ack = merge_hello(&hello(), (1280, 720), 60);
        assert_eq!((ack.w, ack.h), (1280, 720));
    }

    #[test]
    fn 帧率不超过上限() {
        let mut request = hello();
        request.max_fps = 60;
        let ack = merge_hello(&request, (1920, 1080), 30);
        assert_eq!(ack.fps, 30);
    }

    #[test]
    fn 未知字段被忽略() {
        let hello: Hello = serde_json::from_str(
            r#"{"ver":1,"codec":"h264","max_w":800,"max_h":600,"max_fps":15,"bitrate_kbps":2000,"controls":true,"未来字段":42}"#,
        )
        .unwrap();
        assert_eq!(hello.max_w, 800);
    }

    #[test]
    fn 缺失字段用默认值() {
        let hello: Hello = serde_json::from_str(r#"{"ver":1}"#).unwrap();
        assert_eq!(hello.max_w, 0);
        assert!(!hello.controls);
        assert_eq!(hello.ver, 1, "ver 的默认值是 1");
    }

    #[test]
    fn 说零表示不限制() {
        let mut request = hello();
        request.max_w = 0;
        request.max_h = 0;
        request.max_fps = 0;
        let ack = merge_hello(&request, (1920, 1080), 30);
        assert_eq!((ack.w, ack.h, ack.fps), (1920, 1080, 30));
    }

    #[test]
    fn 往返后字段不变() {
        let original = hello();
        let json = serde_json::to_string(&original).unwrap();
        let back: Hello = serde_json::from_str(&json).unwrap();
        assert_eq!(original, back);
    }

    #[test]
    fn 软编默认上限是_1080p30_而不是_4k() {
        assert_eq!(encoder_caps(false), SOFT_CAPS);
        assert_eq!((SOFT_CAPS.max_w, SOFT_CAPS.max_h), (1920, 1080));
        assert_eq!(SOFT_CAPS.max_fps, 30);
        assert_eq!(EncoderCaps::default(), SOFT_CAPS);
    }

    #[test]
    fn 硬编安全上限是_4k() {
        assert_eq!(encoder_caps(true), HW_CAPS);
        assert_eq!((HW_CAPS.max_w, HW_CAPS.max_h), (3840, 2160));
        assert_eq!(HW_CAPS.max_fps, 60);
    }

    #[test]
    fn 四k画面帧率封顶_30() {
        assert_eq!((HW_CAPS.max_w, HW_CAPS.max_h), (3840, 2160));
        assert_eq!(HW_CAPS.max_fps, 60);
        assert_eq!(fps_limit(HW_CAPS, 2560, 1440), 60);
        assert_eq!(fps_limit(HW_CAPS, 3840, 2160), 30);
        assert_eq!(fps_limit(HW_CAPS, 3841, 2160), 30);
        // 软编本来就 30，不受影响。
        assert_eq!(fps_limit(SOFT_CAPS, 3840, 2160), 30);
    }

    /// **回归：4K 屏一进远程桌面不能自动协商到 4K60**。
    ///
    /// 真机：窗口自适应用 4K 屏的物理像素发 `follow_viewer`，
    /// 硬编 MFT 在 4K60 重建时访问冲突、整个桌面端崩溃 —— 主控端进入即黑屏。
    #[test]
    fn 四k屏跟随主控窗口也不会超过软编的安全上限() {
        let hello = Hello {
            caps: CAP_SET_DISPLAY,
            scale_mode: "follow_viewer".into(),
            viewer_w: 3840,
            viewer_h: 2160,
            max_fps: 60,
            ..Default::default()
        };
        let ack = merge_hello_v2(&hello, (3840, 2160), &encoder_caps(false), 60, CAPS_ALL);
        assert_eq!((ack.w, ack.h), (1920, 1080), "软编不能自动上 4K");
        assert_eq!(ack.fps, 30);

        let ack = merge_hello_v2(&hello, (3840, 2160), &encoder_caps(true), 60, CAPS_ALL);
        // 硬编可以到 4K，但 4K 档帧率封顶 30（抓屏 + 转换跑不到 60）。
        assert_eq!((ack.w, ack.h), (3840, 2160), "硬编自动跟随可以到 4K");
        assert_eq!(ack.fps, 30);
    }

    #[test]
    fn 旧的分辨率策略取值映射到新取值() {
        assert_eq!(normalize_scale_mode("follow_host"), "host");
        assert_eq!(normalize_scale_mode("follow_viewer"), "viewer");
        assert_eq!(normalize_scale_mode("custom"), "preset");
        // 新取值原样返回。
        assert_eq!(normalize_scale_mode("host"), "host");
        assert_eq!(normalize_scale_mode("viewer"), "viewer");
        assert_eq!(normalize_scale_mode("preset"), "preset");
        // 未知值 → 当作跟随被控端（最保守）。
        assert_eq!(normalize_scale_mode("乱写的"), "host");
        assert_eq!(normalize_scale_mode(""), "host");
    }

    #[test]
    fn 老策略取值在协商里与新取值等价() {
        let mut old = hello();
        old.scale_mode = "follow_viewer".into();
        old.viewer_w = 1280;
        old.viewer_h = 720;
        let mut fresh = old.clone();
        fresh.scale_mode = "viewer".into();
        let caps = encoder_caps(false);
        let a = merge_hello_v2(&old, (1920, 1080), &caps, 60, CAPS_ALL);
        let b = merge_hello_v2(&fresh, (1920, 1080), &caps, 60, CAPS_ALL);
        assert_eq!((a.w, a.h), (b.w, b.h));

        let mut old = hello();
        old.scale_mode = "custom".into();
        old.max_w = 1280;
        old.max_h = 720;
        let mut fresh = old.clone();
        fresh.scale_mode = "preset".into();
        let a = merge_hello_v2(&old, (1920, 1080), &caps, 60, CAPS_ALL);
        let b = merge_hello_v2(&fresh, (1920, 1080), &caps, 60, CAPS_ALL);
        assert_eq!((a.w, a.h), (b.w, b.h));
    }

    #[test]
    fn 没给帧率时默认_30_而不是_60() {
        let hello = Hello {
            caps: CAP_SET_DISPLAY,
            max_fps: 0,
            ..Default::default()
        };
        let ack = merge_hello_v2(&hello, (2560, 1440), &HW_CAPS, 60, CAPS_ALL);
        assert_eq!(ack.fps, 30);
    }

    #[test]
    fn 四k屏在高码率下编码到_1440p_而不是_1080p() {
        let mut request = hello();
        request.max_w = 0;
        request.max_h = 0;
        request.bitrate_kbps = 14_000;
        let ack = merge_hello(&request, (3840, 2160), 30);
        assert_eq!((ack.w, ack.h), (2560, 1440));
        // 码率只有 8 Mbps → 退到 1080p 档。
        request.bitrate_kbps = 8_000;
        let ack = merge_hello(&request, (3840, 2160), 30);
        assert_eq!((ack.w, ack.h), (1920, 1080));
    }

    #[test]
    fn 码率决定编码尺寸档位() {
        assert_eq!(
            encode_size_cap(20_000),
            (2560, 1440),
            "高码率最高到 1440p，不开 4K"
        );
        assert_eq!(encode_size_cap(8_000), (1920, 1080));
        assert_eq!(encode_size_cap(4_000), (1280, 720));
        assert_eq!(encode_size_cap(1_000), (960, 540));
    }

    #[test]
    fn 超限缩小时保持宽高比且对齐偶数() {
        // 16:10 屏幕（2560x1600）在 1920x1080 上限下应等比缩放到 1728x1080，不能压扁成 1920x1080。
        let ack = merge_hello(&hello(), (2560, 1600), 30);
        assert_eq!((ack.w, ack.h), (1728, 1080));
        // 奇数屏幕尺寸必须向下取整为偶数（I420 要求偶数宽高）。
        let mut unlim = hello();
        unlim.max_w = 0;
        unlim.max_h = 0;
        let ack_odd = merge_hello(&unlim, (1366, 765), 30);
        assert_eq!((ack_odd.w, ack_odd.h), (1366, 764));
    }
}
