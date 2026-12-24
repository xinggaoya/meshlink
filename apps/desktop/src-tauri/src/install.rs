//! 各平台「怎么把下载好的安装包装上去」。
//!
//! 下载在 [`crate::updater`]，**装**在这里 —— 三个平台的产物形态完全不同：
//!
//! | 平台 | 产物 | 做法 |
//! | --- | --- | --- |
//! | Windows | `.exe`（NSIS，清单 `requireAdministrator`） | `runas` 提权启动（弹 UAC），见 [`crate::elevate`] |
//! | macOS | `.dmg` | `open` 挂载镜像，用户把 app 拖进「应用程序」 |
//! | Linux | `.deb` | 交给系统的软件安装器（gdebi / gnome-software / xdg-open / pkexec apt） |
//! | Linux | `.AppImage` | 覆盖当前运行的那个 AppImage 文件（`$APPIMAGE`） |
//!
//! **不做静默替换**：装什么、怎么装由系统安装器说了算，桌面端只负责把它拉起来。
//!
//! 每个平台返回一句**给用户看的话**（界面显示在提示条里）——
//! 各平台做完的事不一样（「已打开安装器」/「已替换文件，重启后生效」）。

use std::path::Path;

/// 把下载好的安装包装上去。
///
/// 返回一句给用户看的话；失败时返回一句能照着做的原因。
pub fn install(package: &Path) -> Result<String, String> {
    // 下载目录可能被清理掉了（或者用户自己删了）——先说清楚，别让系统弹一个天书般的错。
    if !package.exists() {
        return Err("安装包不见了，重新下载一次".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        install_windows(package)
    }
    #[cfg(target_os = "macos")]
    {
        install_macos(package)
    }
    #[cfg(target_os = "linux")]
    {
        install_linux(package)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = package;
        Err("这个平台不支持自动安装".to_string())
    }
}

/// Windows：NSIS 安装包要管理员权限 → 提权启动（弹 UAC）。
///
/// 桌面端自己**不提权**（权限模型：界面永远不提权），
/// 所以必须走 `ShellExecuteEx` + `runas`，否则 `CreateProcess` 会报 740。
#[cfg(target_os = "windows")]
fn install_windows(package: &Path) -> Result<String, String> {
    crate::elevate::spawn_elevated(package)?;
    Ok("安装程序已启动，请在安装器里完成安装".to_string())
}

/// macOS：挂载镜像并打开窗口，用户把 app 拖进「应用程序」。
///
/// 正在运行的那个 app 不用管：Finder 拖过去时会问「要不要退出正在运行的 MeshLink」。
#[cfg(target_os = "macos")]
fn install_macos(package: &Path) -> Result<String, String> {
    std::process::Command::new("open")
        .arg(package)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("打不开镜像：{err}"))?;
    Ok("镜像已打开，把应用拖进「应用程序」后重新打开".to_string())
}

/// Linux：`.deb` 交给软件安装器；`.AppImage` 覆盖当前运行的那个文件。
#[cfg(target_os = "linux")]
fn install_linux(package: &Path) -> Result<String, String> {
    let ext = package
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if ext.eq_ignore_ascii_case("deb") {
        return install_deb(package);
    }
    if ext.eq_ignore_ascii_case("AppImage") {
        return replace_appimage(package);
    }
    // 其它格式（理论上没有）：交给桌面环境打开。
    std::process::Command::new("xdg-open")
        .arg(package)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("打开安装包失败：{err}"))?;
    Ok("安装程序已启动".to_string())
}

/// 装 `.deb`：找一个系统里**真有**的安装器。
///
/// 顺序有讲究：
/// * `gdebi` / `gnome-software` 是图形安装器，会弹窗问密码 —— 体验最好；
/// * `xdg-open` 靠 mime 关联（桌面环境里装了软件中心才有效），**短命**，可以看退出码；
/// * 都没有就退回 `pkexec apt install`（polkit 弹密码框，纯命令行安装）。
#[cfg(target_os = "linux")]
fn install_deb(package: &Path) -> Result<String, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();

    // 图形安装器：起来了就算成功（它是长驻 GUI，等它退出没意义）。
    for handler in ["gdebi-gtk", "gdebi", "gnome-software"] {
        if find_program(handler, &path).is_some() {
            return spawn_detached(handler, &[&package.to_string_lossy()]);
        }
    }

    // xdg-open：短命，跑完看退出码（没有关联程序时它返回非 0）。
    if find_program("xdg-open", &path).is_some() {
        match std::process::Command::new("xdg-open").arg(package).status() {
            Ok(status) if status.success() => return Ok("软件安装器已打开".to_string()),
            Ok(status) => tracing::warn!("xdg-open 退出码 {status}"),
            Err(err) => tracing::warn!("xdg-open 跑不起来：{err}"),
        }
    }

    // 最后退回命令行：pkexec 会弹 polkit 密码框。
    if find_program("pkexec", &path).is_some() {
        let file = package.to_string_lossy().into_owned();
        let candidates = [
            vec!["apt", "install", "-y", file.as_str()],
            vec!["dpkg", "-i", file.as_str()],
        ];
        for argv in candidates {
            if find_program(argv[0], &path).is_some() {
                return spawn_detached("pkexec", &argv);
            }
        }
    }

    Err("系统里没有可用的软件安装器，请手动安装这个文件".to_string())
}

/// 覆盖当前运行的 AppImage。
///
/// AppImage **本身就是应用本体**：直接跑下载的那份等于起了第二个实例
/// （单例插件会让它立刻退出 —— 什么也没更新）。正确做法是覆盖正在跑的那个文件。
#[cfg(target_os = "linux")]
fn replace_appimage(package: &Path) -> Result<String, String> {
    let Some(current) = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from) else {
        return Err(format!(
            "这是 AppImage 安装包，但找不到当前运行的 AppImage 文件；请手动用它替换 {}",
            package.display()
        ));
    };
    // 先写同目录的临时文件再改名：rename 是原子的，不会留下半个文件。
    let mut tmp = current.clone();
    tmp.set_extension("AppImage.new");
    std::fs::copy(package, &tmp).map_err(|err| format!("写入临时文件失败：{err}"))?;
    set_executable(&tmp).map_err(|err| format!("加执行权限失败：{err}"))?;
    std::fs::rename(&tmp, &current).map_err(|err| {
        format!(
            "覆盖 {} 失败：{err}（多半是没有写权限，用管理员权限装一次）",
            current.display()
        )
    })?;
    Ok("已替换安装文件，重新打开应用后生效".to_string())
}

/// 拉起一个程序（不等它退出）。
#[cfg(target_os = "linux")]
fn spawn_detached(program: &str, args: &[&str]) -> Result<String, String> {
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map(|_| "安装程序已启动".to_string())
        .map_err(|err| format!("启动 {program} 失败：{err}"))
}

/// 给文件加执行权限（Unix）。
#[cfg(target_os = "linux")]
fn set_executable(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms)
}

/// PATH 里找得到这个程序吗（而且可执行）。
///
/// **纯函数**（PATH 由参数传进来）—— 这样 Windows CI 上也能测 Linux 的分支。
#[cfg(any(target_os = "linux", test))]
fn find_program(name: &str, path: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file() && is_executable(candidate))
}

/// 文件是不是可执行的。
#[cfg(all(unix, any(target_os = "linux", test)))]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// 文件是不是可执行的（Windows 上看扩展名）。
#[cfg(all(not(unix), any(target_os = "linux", test)))]
fn is_executable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假程序的文件名（Windows 上可执行性看扩展名）。
    #[cfg(windows)]
    const FAKE_NAME: &str = "meshlink-fake-tool.exe";
    #[cfg(not(windows))]
    const FAKE_NAME: &str = "meshlink-fake-tool";

    #[test]
    fn 找不到的程序返回_none() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        assert!(find_program("meshlink-不存在的程序", &path).is_none());
    }

    #[test]
    fn path_里的可执行文件找得到() {
        let dir = std::env::temp_dir().join("meshlink-install-test");
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join(FAKE_NAME);
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&program).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&program, perms).unwrap();
        }
        let found = find_program(FAKE_NAME, std::ffi::OsStr::new(dir.to_str().unwrap()));
        assert_eq!(found.as_deref(), Some(program.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 没有执行权限的文件不算() {
        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join("meshlink-install-test-noexec");
            std::fs::create_dir_all(&dir).unwrap();
            let program = dir.join(FAKE_NAME);
            std::fs::write(&program, b"not executable").unwrap();
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&program).unwrap().permissions();
            perms.set_mode(0o644);
            std::fs::set_permissions(&program, perms).unwrap();
            assert!(
                find_program(FAKE_NAME, std::ffi::OsStr::new(dir.to_str().unwrap())).is_none(),
                "没有执行权限的文件不该被当成安装器"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
