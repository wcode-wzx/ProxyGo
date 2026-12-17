# ProxyGo

ProxyGo 是一个本地桌面工具，通过 SSH 反向端口转发，把本机 HTTP/HTTPS/SOCKS5 代理提供给没有代理的远程服务器。

## 当前版本

0.1 MVP 包含 JSON 主机配置、系统 OpenSSH 反向隧道、SSH/代理测试、远程 Shell 代理块、备份、哈希检测和安全移除，以及 Tauri 本地界面。代理测试默认提供 Google 和 GitHub，可按主机添加名称、图标和 URL，并显示经远程代理访问的延迟。隧道由 Rust 后台监控，异常断开时按 1/2/4/8…最多 60 秒自动重连；Docker 配置会分别生成 Compose 运行时代理、build 代理和 Docker daemon 镜像加速片段，不会直接修改远程 Docker 文件。

本地配置由 `dirs` 决定，通常是 `~/.config/proxygo/config.json`。远程状态和备份位于 `~/.proxygo/`。私钥只保存路径，不保存私钥内容。

## 开发

需要 Rust、Cargo、Node.js、系统 OpenSSH 和 Tauri 2 平台依赖：

```bash
cargo install tauri-cli --version '^2'
cargo tauri dev
```

已使用 macOS 15.4 SDK 验证 Rust 工程的格式化和依赖检查。若系统默认 SDK 使用了更新但不兼容当前链接器的 `.tbd` 架构标记，可显式设置 `SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk`。

