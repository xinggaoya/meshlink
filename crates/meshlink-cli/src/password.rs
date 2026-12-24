//! 密码：命令行 → 环境变量 → 交互输入。
//!
//! **为什么不在命令行里写密码**：命令行会留在 shell 历史里
//! （`~/.bash_history`、PowerShell 的历史），别人拿到就能登录你的账号。
//!
//! 所以：
//!
//! 1. `--password`（还是能用，但**不推荐**）；
//! 2. 环境变量 `MESHLINK_PASSWORD`；
//! 3. 都没给 → **交互式输入**（尽量不回显）。

use std::io::{BufRead, Write};

/// 密码环境变量名。
pub const PASSWORD_ENV: &str = "MESHLINK_PASSWORD";

/// 密码的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordSource {
    /// 命令行参数。
    Flag,
    /// 环境变量。
    Env,
    /// 交互式输入。
    Prompt,
}

/// 取密码。
///
/// * `flag`：`--password` 的值（`None` / 空 → 当没给）；
/// * `env`：环境变量 `MESHLINK_PASSWORD` 的值（测试里直接传进来）。
///
/// 都没给 → 交互式问用户（隐藏输入）。
pub fn resolve(flag: Option<&str>, env: Option<&str>) -> Result<String, String> {
    if let Some(password) = flag.map(str::trim).filter(|p| !p.is_empty()) {
        return Ok(password.to_string());
    }
    if let Some(password) = env.map(str::trim).filter(|p| !p.is_empty()) {
        return Ok(password.to_string());
    }
    prompt()
}

/// 密码是从哪儿来的（给用户看的提示用）。
pub fn source_of(flag: Option<&str>, env: Option<&str>) -> PasswordSource {
    if flag.map(str::trim).is_some_and(|p| !p.is_empty()) {
        PasswordSource::Flag
    } else if env.map(str::trim).is_some_and(|p| !p.is_empty()) {
        PasswordSource::Env
    } else {
        PasswordSource::Prompt
    }
}

/// 交互式输入密码（尽量**不回显**）。
pub fn prompt() -> Result<String, String> {
    print!("密码（不回显）：");
    let _ = std::io::stdout().flush();
    let password = read_hidden_line()?;
    println!();
    if password.is_empty() {
        return Err("密码不能为空".to_string());
    }
    Ok(password)
}

/// 读一行（输入时**不回显**）。
fn read_hidden_line() -> Result<String, String> {
    let stdin = std::io::stdin();
    let mut line = String::new();
    // 关掉回显 → 读 → 打开。
    let restore = disable_echo();
    let result = stdin.lock().read_line(&mut line);
    restore();
    result.map_err(|err| format!("读密码失败：{err}"))?;
    // 去掉行尾的换行。
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Ok(line)
}

/// 关掉终端的回显；返回一个「恢复」的闭包。
#[cfg(windows)]
fn disable_echo() -> Box<dyn Fn()> {
    use std::os::windows::io::AsRawHandle;

    // 直接调 Win32：不想为了「不回显」引一个新依赖。
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut core::ffi::c_void, mode: u32) -> i32;
    }

    /// 输入缓冲的「回显」开关。
    const ENABLE_ECHO_INPUT: u32 = 0x0004;

    let handle = std::io::stdin().as_raw_handle();
    let mut mode: u32 = 0;
    // 不是控制台（比如重定向到文件）→ 没法关，直接返回。
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return Box::new(|| {});
    }
    let restored = mode;
    unsafe {
        SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT);
    }
    Box::new(move || unsafe {
        SetConsoleMode(handle, restored);
    })
}

/// 关掉终端的回显；返回一个「恢复」的闭包。
#[cfg(not(windows))]
fn disable_echo() -> Box<dyn Fn()> {
    // Unix：用 `stty -echo`（POSIX 的标准做法）。
    let restore = std::process::Command::new("stty")
        .arg("-echo")
        .stdin(std::process::Stdio::inherit())
        .status()
        .is_ok();
    Box::new(move || {
        if restore {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 命令行给了 → 用命令行的。
    #[test]
    fn the_flag_wins() {
        assert_eq!(resolve(Some("命令行"), Some("环境里的")).unwrap(), "命令行");
        assert_eq!(
            source_of(Some("命令行"), Some("环境里的")),
            PasswordSource::Flag
        );
    }

    /// 命令行没给 → 用环境变量的。
    #[test]
    fn the_environment_is_the_second_choice() {
        assert_eq!(resolve(None, Some("环境里的")).unwrap(), "环境里的");
        assert_eq!(source_of(None, Some("环境里的")), PasswordSource::Env);
        // 空串当没给。
        assert_eq!(resolve(Some(""), Some("环境里的")).unwrap(), "环境里的");
        assert_eq!(resolve(None, Some("  ")).unwrap_or_default(), "");
    }

    /// 都没有 → 提示输入（**测试里不真的去读 stdin**，只看来源判断）。
    #[test]
    fn neither_given_means_prompt() {
        assert_eq!(source_of(None, None), PasswordSource::Prompt);
        assert_eq!(source_of(Some(""), Some("")), PasswordSource::Prompt);
    }
}
