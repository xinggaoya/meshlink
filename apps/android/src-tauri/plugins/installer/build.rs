// 插件**不向前端暴露任何命令**（见 `src/lib.rs`）：
// 「起系统安装器」这件事必须由用户点确认，不能让 WebView 静悄悄把应用换了。
//
// Rust 侧走 `app.state::<Installer<R>>()` 直接调插件句柄。
//
// 所以这里**没有命令名**：没有命令就没有自动生成的 `allow-*` 权限，
// 能力文件（`capabilities/default.json`）里也就没有 `installer:*` 可开。
const COMMANDS: &[&str] = &[];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
