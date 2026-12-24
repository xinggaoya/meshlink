//! 端到端管线验证：**真实的编码器输出 → 前端的 SPS 解析 → WebCodecs 能解**，
//! 以及**硬编压力探针**（合成帧按生产条件喂给厂商 MFT）。
//!
//! 这一层以前没有：前端只测了手写的 SPS 字节，真机上「进入即黑屏」时
//! 没人能确定「编码器产出的码流」与「前端的解析」是不是对得上。
//!
//! 都要真实编码器，所以默认 `#[ignore]`：
//!
//! ```text
//! cargo test --test pipeline_probe -- --ignored --nocapture
//! # 硬编压力探针按环境变量指定条件，**一组参数起一个进程**：
//! MESHLINK_PROBE_W=3840 MESHLINK_PROBE_H=2160 MESHLINK_PROBE_FPS=30 \
//!   cargo test --test pipeline_probe 硬编压力探针 -- --ignored --exact --nocapture
//! ```

use meshlink_desktop_lib::desktop_host::{
    YuvFrame, annex_b_nal_types, bgra_to_i420_scaled, bgra_to_nv12_scaled, platform_encoder,
};

/// 取环境变量里的无符号数（没设 / 解不开用默认值）。
fn env_u32(key: &str, default: u32) -> u32 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// 有内容的渐变图（纯色可能被编码器当成「没变化」而跳过）。
fn gradient_bgra(width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let offset = ((y * width + x) * 4) as usize;
            data[offset] = (x * 255 / width.max(1)) as u8;
            data[offset + 1] = (y * 255 / height.max(1)) as u8;
            data[offset + 2] = ((x + y) % 256) as u8;
            data[offset + 3] = 255;
        }
    }
    data
}

/// 一帧编码输出必须是**能被前端解的关键帧**：Annex-B、带 SPS / PPS / IDR。
fn assert_decodable_keyframe(
    encoder: &str,
    frame: &meshlink_desktop_lib::desktop_host::EncodedFrame,
) {
    assert!(frame.keyframe, "{encoder} 首帧必须是关键帧");
    let types = annex_b_nal_types(&frame.data);
    assert!(
        types.contains(&7),
        "{encoder} 关键帧必须带 SPS（NAL 7）：{types:?}"
    );
    assert!(
        types.contains(&8),
        "{encoder} 关键帧必须带 PPS（NAL 8）：{types:?}"
    );
    assert!(
        types.contains(&5),
        "{encoder} 关键帧必须带 IDR（NAL 5）：{types:?}"
    );
    assert!(
        frame.data.windows(3).any(|w| w == [0, 0, 1]),
        "{encoder} 必须是 Annex-B（不是的话前端解不了 → 黑屏）"
    );
}

#[test]
#[ignore = "需要真实编码器"]
fn 管线产出可被_webcodecs_解的码流() {
    // `MESHLINK_PROBE_W/H` 指定尺寸（默认 640×360）；设了 `MESHLINK_PROBE_DUMP` 就把关键帧写到那个目录，
    // 供浏览器里用仓库的前端解析代码 + WebCodecs 验证（4K 这类大帧要这样验）。
    let (width, height) = (
        env_u32("MESHLINK_PROBE_W", 640),
        env_u32("MESHLINK_PROBE_H", 360),
    );
    let dump = std::env::var("MESHLINK_PROBE_DUMP").unwrap_or_default();
    let bgra = gradient_bgra(width, height);

    // ── 软编 ──
    let i420 = bgra_to_i420_scaled(&bgra, width, height, width, height);
    let (mut soft, name) = platform_encoder(false, width, height, 30, 2_000_000);
    let frame = soft
        .encode(&YuvFrame::I420(&i420), 0, true)
        .expect("软编失败")
        .expect("首帧被跳过了");
    assert_decodable_keyframe(&name, &frame);
    if !dump.is_empty() {
        std::fs::write(format!("{dump}/soft-{width}x{height}.bin"), &frame.data).expect("写文件");
        eprintln!("软编 {width}x{height}：{} 字节", frame.data.len());
    }

    // ── 硬编（Windows） ──
    #[cfg(windows)]
    {
        let nv12 = bgra_to_nv12_scaled(&bgra, width, height, width, height);
        let (mut hardware, name) = platform_encoder(true, width, height, 30, 2_000_000);
        // 这台机器没有硬编不算失败。
        if let Ok(Some(frame)) = hardware.encode(&YuvFrame::Nv12(&nv12), 0, true) {
            assert_decodable_keyframe(&name, &frame);
            if !dump.is_empty() {
                std::fs::write(format!("{dump}/hw-{width}x{height}.bin"), &frame.data)
                    .expect("写文件");
                eprintln!("硬编 {name} {width}x{height}：{} 字节", frame.data.len());
            }
        }
    }
}

/// 硬编压力探针：合成帧按**生产条件**喂给厂商 MFT，看会不会卡住、在 Stop 时崩。
///
/// 环境变量：`MESHLINK_PROBE_W/H/FPS/FRAMES`（尺寸、帧率、帧数）、
/// `MESHLINK_PROBE_BITRATE`（码率 bps）、`MESHLINK_PROBE_IDR`（每隔几帧强一个关键帧）、
/// `MESHLINK_PROBE_BITRATE_EVERY`（每隔几帧改一次码率，模拟反馈调码率）、
/// `MESHLINK_PROBE_PACE_MS`（每帧之前的等待，模拟抓屏 + 转换的耗时）。
///
/// 每组参数**各起一个进程**跑：厂商 MFT 崩没崩，看的是进程退出码而不是断言。
#[test]
#[ignore = "需要真实硬件编码器"]
fn 硬编压力探针() {
    let (w, h, fps, frames) = (
        env_u32("MESHLINK_PROBE_W", 1920),
        env_u32("MESHLINK_PROBE_H", 1080),
        env_u32("MESHLINK_PROBE_FPS", 30),
        env_u32("MESHLINK_PROBE_FRAMES", 120),
    );
    let bitrate = env_u32("MESHLINK_PROBE_BITRATE", 8_000_000);
    let idr_every = env_u32("MESHLINK_PROBE_IDR", 60);
    let bitrate_every = env_u32("MESHLINK_PROBE_BITRATE_EVERY", 15);
    let pace = std::time::Duration::from_millis(u64::from(env_u32("MESHLINK_PROBE_PACE_MS", 0)));

    let (mut encoder, name) = platform_encoder(true, w, h, fps, bitrate);
    assert!(name != "openh264", "没拿到硬编：{name}");
    eprintln!(
        "编码器 {name}：{w}x{h} @ {fps}fps，码率 {} kbps，编 {frames} 帧",
        bitrate / 1000
    );

    // 底图只造一次；每帧只动一个小方块（逐像素填满 4K 要半秒，喂帧节拍就不像生产了）。
    let mut bgra = gradient_bgra(w, h);
    let side = (w / 8).max(8) as usize;
    let mut produced = 0usize;
    let mut worst = std::time::Duration::ZERO;
    let started = std::time::Instant::now();
    for i in 0..frames {
        std::thread::sleep(pace);
        let ox = (i as usize * 37) % (w as usize - side);
        let oy = (i as usize * 23) % (h as usize - side);
        for y in oy..oy + side {
            let row = (y * w as usize + ox) * 4;
            for x in 0..side {
                let at = row + x * 4;
                bgra[at] = (i * 11 % 256) as u8;
                bgra[at + 1] = 200;
                bgra[at + 2] = (i * 5 % 256) as u8;
            }
        }
        let nv12 = bgra_to_nv12_scaled(&bgra, w, h, w, h);
        if bitrate_every > 0 && i.is_multiple_of(bitrate_every) {
            encoder.set_bitrate_bps(if (i / bitrate_every).is_multiple_of(2) {
                bitrate / 2
            } else {
                bitrate
            });
        }
        let force_key = i == 0 || (idr_every > 0 && i.is_multiple_of(idr_every));
        let t = std::time::Instant::now();
        let out = encoder
            .encode(
                &YuvFrame::Nv12(&nv12),
                u64::from(i) * 1_000_000 / u64::from(fps.max(1)),
                force_key,
            )
            .unwrap_or_else(|err| panic!("第 {i} 帧编码失败：{err}"));
        worst = worst.max(t.elapsed());
        produced += usize::from(out.is_some());
    }
    eprintln!(
        "结果：产出 {produced}/{frames} 帧，总耗时 {} ms，单帧最长 {} ms；现在丢掉编码器",
        started.elapsed().as_millis(),
        worst.as_millis()
    );
    drop(encoder);
    eprintln!("编码器已正常释放");
    assert_eq!(produced, frames as usize, "有帧没编出来（硬编卡住了）");
}
