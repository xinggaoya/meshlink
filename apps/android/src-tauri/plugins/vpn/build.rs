// 插件**不向前端暴露任何命令**（见 `src/lib.rs`）：
// `protect(fd)` 能对任意 fd 调用、`vpn_establish` 能建任意地址的 TUN ——
// 这两个能力绝不能开给 WebView。Rust 侧走 `app.state::<Vpn<R>>()` 直接调插件句柄。
//
// 所以这里**没有命令名**：没有命令就没有自动生成的 `allow-*` 权限，
// 能力文件（`capabilities/default.json`）里也就没有 `vpn:*` 可开。
//
// 将来若要给「重新授权」按钮开一个口子，只放行 `vpn_prepare` 一个命令即可：
// 在这里写回 `&["vpn_prepare"]`，并在 `src/lib.rs` 里加回那个 `#[tauri::command]`。
const COMMANDS: &[&str] = &[];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
