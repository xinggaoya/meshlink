//! 真机验证安全桌面 helper 的本地管线（**手动跑，需要管理员**）。
//!
//! 它扮演「守护进程 + 桌面端」：建命名管道 → 让本机的 `MeshlinkSpike` 服务以 SYSTEM 身份在
//! 当前控制台会话里拉起**真实的** `meshlinkd secure-desktop-helper` → 读状态、存帧、注入按键。
//! 不需要第二台机器，一台锁着屏的 Windows 就能把「锁屏 → 登录界面 → 抓屏 → 注入」整条链路走一遍。
//!
//! ## 前置
//!
//! * 装好 `MeshlinkSpike` 服务（一个只会「SYSTEM → 改会话 → `CreateProcessAsUser`」的原型服务，
//!   源码在 `target/spike-secure-desktop`，见 `docs/HANDOFF.md` §4.7·一）；
//! * 本机处于锁屏状态（先 `rundll32 user32.dll,LockWorkStation`）。
//!
//! ## 跑法
//!
//! ```powershell
//! cargo build -p meshlink-daemon --bin meshlinkd --example secure_helper_harness
//! Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command',
//!   '& "<target>\debug\examples\secure_helper_harness.exe" --helper "<target>\debug\meshlinkd.exe" --out C:\ProgramData\meshlink-spike'
//! ```
//!
//! 结果写在 `<out>/harness.log`，帧存在 `<out>/frame-<阶段>-<宽>x<高>.bmp`。
//!
//! ## 它做什么
//!
//! 1. 等 helper 连上并报出首个状态（锁屏画面是 `LockApp = 1`，登录界面是 `LogonUi = 2`）；
//! 2. 发抓屏尺寸，收 0.8 秒的帧（`before`）；
//! 3. 注入一下 `Esc`：锁屏画面会收起、切到登录界面（等状态变成 `LogonUi`）；
//!    已经在登录界面时改按 `Shift`（只为验证注入通路，不会打进密码框）；
//! 4. 收 2 秒登录界面的帧：统计帧率，首帧 / 末帧存盘 ——
//!    末帧里要能看到账号 / 密码框，才说明注入与抓屏都到了安全桌面；
//! 5. 发 `STOP`，等 helper 退出。
//!
//! **不碰密码框**：只注入修饰键与 `Esc`，不会往密码框里打字。
//!
//! 实测（2026-11-29，HOST-A）：`Esc` 后 1 秒内切到 `LogonUi`，登录界面约 6~7 fps
//! （瓶颈是从 Winlogon 桌面读像素，不是缩放模式），末帧里账号、PIN 框、链接都清晰可辨。

#[cfg(windows)]
fn main() {
    let mut helper = None;
    let mut out = r"C:\ProgramData\meshlink-spike".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--helper" => helper = args.next(),
            "--out" => out = args.next().unwrap_or(out),
            _ => {}
        }
    }
    let Some(helper) = helper else {
        eprintln!("用法：secure_helper_harness --helper <meshlinkd.exe> [--out <目录>]");
        std::process::exit(2);
    };
    if let Err(err) = harness::run(&harness::Options {
        helper,
        out: out.clone(),
    }) {
        harness::say(&out, &format!("FAIL：{err}"));
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("安全桌面 helper 的本地管线只在 Windows 上有");
    std::process::exit(2);
}

#[cfg(windows)]
mod harness {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use meshlink_core::desktop::frame::{encode_input, InputEvent, InputKind};
    use meshlink_core::desktop::keys;
    use meshlink_core::desktop::secure::pipe_frame;
    use meshlink_daemon::desktop::secure::pipe::{
        random_challenge, NamedPipeConn, NamedPipeServer,
    };
    use meshlink_daemon::desktop::secure::{
        helper_command_line, pipe_name_for, windows_impl, SecureHelperSpec,
    };

    /// 原型服务的名字（它负责以 SYSTEM 身份在目标会话里拉起 helper）。
    const SERVICE: &str = "MeshlinkSpike";
    /// 原型服务启动时要执行的命令行（一行；跑一次删一次）。
    const LAUNCH_FILE: &str = r"C:\ProgramData\meshlink-spike\launch.txt";

    /// 协议里的安全桌面状态值。
    const STATE_NORMAL: u8 = 0;
    const STATE_LOCK_APP: u8 = 1;
    const STATE_LOGON_UI: u8 = 2;

    pub struct Options {
        /// `meshlinkd.exe` 的路径（helper 就是它的一个子命令）。
        pub helper: String,
        /// 输出目录（日志与帧）。
        pub out: String,
    }

    /// 读线程送来的消息。
    enum Msg {
        State(u8),
        Frame { w: u32, h: u32, bgra: Vec<u8> },
        Closed(String),
    }

    pub fn say(out: &str, line: &str) {
        println!("{line}");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(out).join("harness.log"))
        {
            let _ = writeln!(
                file,
                "{} {line}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            );
        }
    }

    pub fn run(opts: &Options) -> Result<(), String> {
        std::fs::create_dir_all(&opts.out).map_err(|err| err.to_string())?;
        let log = |line: String| say(&opts.out, &line);

        let session_id = windows_impl::active_console_session();
        let challenge = random_challenge();
        let pipe_name = pipe_name_for(session_id, &challenge);
        let command = helper_command_line(&SecureHelperSpec {
            exe_path: opts.helper.clone(),
            pipe_name: pipe_name.clone(),
            challenge: challenge.clone(),
            session_id,
        });
        log(format!("会话 {session_id}，管道 {pipe_name}"));
        log(format!("让服务拉起：{command}"));

        // 先建管道再让服务拉 helper（helper 连不上管道就白起了）。
        let server = NamedPipeServer::create_with_sddl(&pipe_name, "D:(A;;GA;;;WD)")
            .map_err(|err| err.to_string())?;
        std::fs::create_dir_all(Path::new(LAUNCH_FILE).parent().unwrap())
            .map_err(|err| err.to_string())?;
        std::fs::write(LAUNCH_FILE, &command).map_err(|err| err.to_string())?;

        // `sc start` 会等服务的状态（原型服务不接 SCM）—— 放后台线程，不等它。
        std::thread::spawn(|| {
            let _ = std::process::Command::new("sc.exe")
                .args(["start", SERVICE])
                .output();
        });

        // 等 helper 连上（服务启动 + helper 进程初始化要一两秒）。
        let started = Instant::now();
        let conn = loop {
            match server.accept(&challenge) {
                Ok(conn) => break conn,
                Err(err) => {
                    if started.elapsed() > Duration::from_secs(20) {
                        return Err(format!("helper 一直没连上管道：{err}"));
                    }
                    log(format!("还没连上（{err}），再等"));
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        };
        log(format!(
            "helper 已连上（用时 {} ms）",
            started.elapsed().as_millis()
        ));

        let (tx, rx) = mpsc::channel::<Msg>();
        let reader = conn.duplicate().map_err(|err| err.to_string())?;
        std::thread::spawn(move || read_loop(reader, tx));
        let mut conn = conn;

        // 1) 首个状态。
        let mut scratch = None;
        let first = wait_state(
            &rx,
            &|_| true,
            Duration::from_secs(10),
            &mut scratch,
            "first",
            opts,
        )?
        .ok_or("没等到首个状态")?;
        log(format!("首个状态：{first}（{}）", state_name(first)));

        // 2) 抓屏尺寸；先收 0.8 秒的帧（切之前）。
        send_capture_size(&mut conn, 1120, 630)?;
        let (_, before) = collect(&rx, Duration::from_millis(800), "before", opts)?;
        log(format!("切之前 0.8 秒内 {before} 帧"));

        // 3) 一记按键把锁屏画面切到登录界面（已经在登录界面时按 Shift，只为验证注入通路）。
        let dismiss = if first == STATE_LOCK_APP {
            keys::VK_ESC
        } else {
            keys::VK_SHIFT
        };
        tap(&mut conn, dismiss)?;
        if first == STATE_LOCK_APP {
            let (state, _) = collect(&rx, Duration::from_secs(8), "after", opts)?;
            match state {
                Some(STATE_LOGON_UI) => log("按键之后切到了登录界面".to_string()),
                Some(other) => log(format!("按键之后状态：{other}（{}）", state_name(other))),
                None => log("按键之后 8 秒内没切到登录界面".to_string()),
            }
        }

        // 4) 收 2 秒登录界面的帧：帧率 + 首帧 / 末帧存盘。
        //    桌面刚切过去时密码框还在淡入 —— 末帧才是稳定后的画面。
        let started = Instant::now();
        let (state, frames) = collect(&rx, Duration::from_secs(2), "logonui", opts)?;
        let elapsed = started.elapsed().as_millis();
        log(format!(
            "登录界面 2 秒内 {frames} 帧（约 {:.1} fps；期间状态：{}）",
            frames as f64 * 1000.0 / elapsed.max(1) as f64,
            state.map(state_name).unwrap_or("没变化"),
        ));

        // 5) 收工。
        conn.write_frame(pipe_frame::STOP, &[])
            .map_err(|err| err.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("发了 STOP 之后 helper 5 秒内没退出".to_string());
            }
            match rx.recv_timeout(remaining) {
                Ok(Msg::Closed(reason)) => {
                    log(format!("helper 断开了（{reason}）"));
                    break;
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err("发了 STOP 之后 helper 5 秒内没退出".to_string())
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    log("helper 断开了（读线程退出）".to_string());
                    break;
                }
            }
        }
        log("PASS".to_string());
        Ok(())
    }

    fn state_name(state: u8) -> &'static str {
        match state {
            STATE_NORMAL => "Normal",
            STATE_LOCK_APP => "LockApp",
            STATE_LOGON_UI => "LogonUi",
            3 => "Consent",
            _ => "未知",
        }
    }

    /// 读线程：把管道帧翻成消息。
    fn read_loop(mut conn: NamedPipeConn, tx: mpsc::Sender<Msg>) {
        loop {
            let mut header = [0u8; 5];
            if !read_exact(&mut conn, &mut header) {
                let _ = tx.send(Msg::Closed("管道关了".to_string()));
                return;
            }
            let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
            let kind = header[4];
            let mut payload = vec![0u8; len.saturating_sub(1)];
            if !payload.is_empty() && !read_exact(&mut conn, &mut payload) {
                let _ = tx.send(Msg::Closed("管道关了".to_string()));
                return;
            }
            let message = match kind {
                pipe_frame::SECURE_STATE => match payload.first() {
                    Some(state) => Msg::State(*state),
                    None => continue,
                },
                pipe_frame::RAW_FRAME if payload.len() >= 12 => {
                    let w = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    let h = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                    let stride =
                        u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]])
                            as usize;
                    let end = 12 + stride * h as usize;
                    if stride == 0 || payload.len() < end {
                        continue;
                    }
                    Msg::Frame {
                        w,
                        h,
                        bgra: payload[12..end].to_vec(),
                    }
                }
                _ => continue,
            };
            if tx.send(message).is_err() {
                return;
            }
        }
    }

    fn read_exact(conn: &mut NamedPipeConn, buf: &mut [u8]) -> bool {
        let mut filled = 0;
        while filled < buf.len() {
            match conn.read(&mut buf[filled..]) {
                Ok(0) => return false,
                Ok(n) => filled += n,
                Err(_) => return false,
            }
        }
        true
    }

    fn send_capture_size(conn: &mut NamedPipeConn, w: u32, h: u32) -> Result<(), String> {
        let mut payload = Vec::with_capacity(8);
        payload.extend_from_slice(&w.to_be_bytes());
        payload.extend_from_slice(&h.to_be_bytes());
        conn.write_frame(pipe_frame::SET_CAPTURE_SIZE, &payload)
            .map_err(|err| err.to_string())
    }

    /// 按一下键（down + up）。
    fn tap(conn: &mut NamedPipeConn, vk: u16) -> Result<(), String> {
        for down in [true, false] {
            let payload = encode_input(&InputEvent {
                kind: InputKind::Key,
                vk,
                down,
                ..Default::default()
            });
            conn.write_frame(pipe_frame::INPUT, &payload)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// 等一个满足条件的状态；期间收到的帧照常计数、第一帧存盘。超时返回 `Ok(None)`。
    fn wait_state(
        rx: &mpsc::Receiver<Msg>,
        done: &dyn Fn(u8) -> bool,
        timeout: Duration,
        saved: &mut Option<PathBuf>,
        tag: &str,
        opts: &Options,
    ) -> Result<Option<u8>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            match rx.recv_timeout(remaining) {
                Ok(Msg::State(state)) => {
                    say(
                        &opts.out,
                        &format!("状态：{state}（{}）", state_name(state)),
                    );
                    if done(state) {
                        return Ok(Some(state));
                    }
                }
                Ok(Msg::Frame { w, h, bgra }) => keep_first_frame(saved, tag, opts, w, h, &bgra),
                Ok(Msg::Closed(reason)) => return Err(format!("helper 提前断开了：{reason}")),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("读线程退出了".to_string()),
            }
        }
    }

    /// 收一段时间内的消息：返回（期间出现的最后一个状态，帧数）；
    /// 首帧存成 `frame-<tag>-first-…`，末帧存成 `frame-<tag>-last-…`（最多每 500ms 写一次盘）。
    fn collect(
        rx: &mpsc::Receiver<Msg>,
        duration: Duration,
        tag: &str,
        opts: &Options,
    ) -> Result<(Option<u8>, usize), String> {
        let deadline = Instant::now() + duration;
        let mut frames = 0usize;
        let mut state = None;
        let mut first_saved = false;
        let mut last_path: Option<PathBuf> = None;
        let mut last_saved_at = Instant::now() - Duration::from_secs(1);
        let mut pending: Option<(u32, u32, Vec<u8>)> = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(Msg::Frame { w, h, bgra }) => {
                    frames += 1;
                    if !first_saved {
                        first_saved = true;
                        save_frame(opts, tag, "first", w, h, &bgra);
                    }
                    if last_saved_at.elapsed() >= Duration::from_millis(500) {
                        last_saved_at = Instant::now();
                        pending = None;
                        last_path = save_frame(opts, tag, "last", w, h, &bgra);
                    } else {
                        pending = Some((w, h, bgra));
                    }
                }
                Ok(Msg::State(value)) => {
                    say(
                        &opts.out,
                        &format!("状态：{value}（{}）", state_name(value)),
                    );
                    state = Some(value);
                }
                Ok(Msg::Closed(reason)) => return Err(format!("helper 提前断开了：{reason}")),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("读线程退出了".to_string()),
            }
        }
        if let Some((w, h, bgra)) = pending {
            last_path = save_frame(opts, tag, "last", w, h, &bgra);
        }
        let _ = last_path;
        Ok((state, frames))
    }

    /// 存一帧，返回路径。
    fn save_frame(
        opts: &Options,
        tag: &str,
        which: &str,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) -> Option<PathBuf> {
        let path = Path::new(&opts.out).join(format!("frame-{tag}-{which}-{w}x{h}.bmp"));
        match write_bgra_bmp(&path, w, h, bgra) {
            Ok(()) => Some(path),
            Err(err) => {
                say(&opts.out, &format!("存帧失败：{err}"));
                None
            }
        }
    }

    /// 第一帧存成 BMP（后面的帧不重复存）。
    fn keep_first_frame(
        saved: &mut Option<PathBuf>,
        tag: &str,
        opts: &Options,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) {
        if saved.is_some() {
            return;
        }
        let path = Path::new(&opts.out).join(format!("frame-{tag}-{w}x{h}.bmp"));
        if let Err(err) = write_bgra_bmp(&path, w, h, bgra) {
            say(&opts.out, &format!("存帧失败：{err}"));
            return;
        }
        *saved = Some(path);
    }

    /// 32 位 BGRA（top-down）存成 BMP。
    fn write_bgra_bmp(path: &Path, w: u32, h: u32, bgra: &[u8]) -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        let data_size = (w as usize * 4 * h as usize).min(bgra.len()) as u32;
        file.write_all(b"BM")?;
        file.write_all(&(54 + data_size).to_le_bytes())?;
        file.write_all(&0u32.to_le_bytes())?;
        file.write_all(&54u32.to_le_bytes())?;
        file.write_all(&40u32.to_le_bytes())?;
        file.write_all(&(w as i32).to_le_bytes())?;
        file.write_all(&(-(h as i32)).to_le_bytes())?;
        file.write_all(&1u16.to_le_bytes())?;
        file.write_all(&32u16.to_le_bytes())?;
        file.write_all(&0u32.to_le_bytes())?;
        file.write_all(&data_size.to_le_bytes())?;
        file.write_all(&2835u32.to_le_bytes())?;
        file.write_all(&2835u32.to_le_bytes())?;
        file.write_all(&0u32.to_le_bytes())?;
        file.write_all(&0u32.to_le_bytes())?;
        file.write_all(&bgra[..data_size as usize])
    }
}
