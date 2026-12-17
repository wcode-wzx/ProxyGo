# ProxyGo

> 让远程服务器，安全使用你本机的代理。

作者：**wcode-wzx** · GitHub：[wcode-wzx/ProxyGo](https://github.com/wcode-wzx/ProxyGo)

远程仓库：`https://github.com/wcode-wzx/ProxyGo.git`

还在为手动配置远程服务器的 `.bashrc` 代理而烦恼吗？每换一台主机，就要重新填写代理地址、端口和环境变量；端口改了，又要登录服务器修改配置；不小心覆盖了原有 `.bashrc`，还可能影响其他用户或脚本。代理是否真的可用，也经常只能登录服务器后手动执行 `curl` 才知道。

ProxyGo 是一个 Rust + Tauri 2 桌面工具，把本机的 HTTP、HTTPS 或 SOCKS5 代理通过 SSH 反向隧道带到远程服务器。你只需要在界面中管理主机和隧道，ProxyGo 会处理远程端口、Shell 环境变量、代理连通性测试和 Docker 配置。

## 界面预览

### 首页

主机列表、快捷操作和工作台入口集中在左侧，右侧保留清晰的欢迎引导。

![ProxyGo 首页](docs/首页.png)

### 操作页

在操作页可以管理 SSH 隧道、Shell 代理，并测试 Google、GitHub 或自定义目标的代理延迟。

![ProxyGo 操作页](docs/操作页.png)

## 它解决什么问题

- **不再手动改 `.bashrc`**：ProxyGo 使用独立标记块写入代理变量，不覆盖用户已有内容。
- **不再记远程端口**：每台主机独立配置远程监听端口，复制环境变量时自动使用远程端口。
- **不再猜代理是否可用**：默认测试 Google 和 GitHub，并显示通过远程代理访问的实际延迟；也可以添加自定义名称、图标和 URL。
- **不再重复敲 SSH 命令**：开启、停止、SSH 测试、代理测试、Shell 配置和 Docker 配置都集中在主机快捷操作中。
- **不怕网络短暂断开**：隧道异常退出时自动重连，并按 1、2、4、8 秒逐步退避，最长间隔 60 秒。
- **不让配置修改失控**：远程 Shell 文件会先备份并记录哈希；移除时检测外部修改，尽量只删除 ProxyGo 自己的配置块。

## 功能

### SSH 代理隧道

- 支持 HTTP、HTTPS、SOCKS5 本地代理。
- 使用系统 OpenSSH，复用 SSH Agent、SSH config、私钥路径和 ProxyJump。
- 每台主机独立设置本地代理地址、远程监听端口和自动重连策略。
- 支持测试 SSH 连接和实际代理访问。
- 隧道仅绑定远程 `127.0.0.1`，不会直接暴露到公网。

### 代理延迟测试

- 默认提供 Google 和 GitHub 两个测试目标。
- 支持自定义测试名称、图标和 HTTP/HTTPS 地址。
- 支持单独测试或一键测试全部目标。
- 延迟测试从远程服务器发起请求，测量的是实际代理链路延迟。
- 支持复制远程目标环境变量，例如：

  ```bash
  export https_proxy=http://127.0.0.1:18080
  export http_proxy=http://127.0.0.1:18080
  export all_proxy=http://127.0.0.1:18080
  ```

  其中 `18080` 会根据当前主机的远程监听端口自动生成，不是本机代理端口。

### Shell 配置保护

- 使用 `proxygo:<host-id>` 标记块管理 Bash 代理变量。
- 首次应用时创建远程备份和操作记录。
- 重复应用沿用最初备份，不覆盖用户原始内容。
- 移除时会检查标记、哈希和备份。检测到外部改动时只删除自己的完整标记块。标记残缺、重复或嵌套时会停止操作，保留原文件和恢复记录。
- 首次应用前先在本机保存待确认记录。如果 SSH 中断或应用结果未能写入本地，重新打开应用后仍可对原主机执行“移除并恢复”。待确认状态仅移除可识别的完整标记块。
- 更换 SSH 目标、代理协议或远程监听端口前，请先恢复原主机的 Shell。修改名称和测试目标无需恢复。隧道停止后，也可单独修改本地代理地址和端口。

### Docker 配置

ProxyGo 分别生成三类配置：

- Docker Compose runtime 代理。
- Docker Compose build 代理参数。
- Docker daemon `registry-mirrors` 配置片段。

ProxyGo 不会直接修改远程 Docker 配置文件，也不会写死可能失效的公共镜像地址。镜像加速地址由用户自行填写，可使用企业 Harbor、云厂商服务或自建 registry mirror。

## 使用方式

1. 添加一台 SSH 主机。
2. 填写远程服务器地址、用户名、SSH 端口和本地代理地址。
3. 点击主机卡片中的“开启隧道”，等 SSH 确认远程转发。隧道已连接后，仍可在“连接”页查看本地代理的转发错误。
4. 在“操作”页面测试 Google、GitHub 或自定义目标。
5. 需要远程 Shell 使用代理时，点击“应用到 Shell”。
6. 需要给 Docker 使用代理时，在 Docker 页面生成对应配置并复制使用。

## 数据与安全

- 本地配置使用 JSON，不使用 SQLite。
- 本地配置由 `dirs` 决定。macOS 通常使用 `~/Library/Application Support/proxygo/config.json`，Linux 通常使用 `~/.config/proxygo/config.json`。
- 配置读取或解析失败时，应用会提示文件路径并停用写入。修复文件后重启即可。
- 远程操作记录和备份位于 `~/.proxygo/operations/`、`~/.proxygo/backups/`。
- 私钥只保存路径，不保存私钥内容、密码或 token。
- 远程配置修改会备份、记录操作 ID，并在移除时检查文件哈希。

## 技术栈

- Rust
- Tauri 2
- 原生 HTML / CSS / JavaScript
- 系统 OpenSSH
- JSON 配置存储

## 开发

需要 Rust、Cargo、Node.js、系统 OpenSSH 和 Tauri 2 平台依赖：

```bash
cargo install tauri-cli --version '^2'
cargo tauri dev
```

常用检查：

```bash
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
node --check web/app.js
cargo build --features custom-protocol
```

界面回归测试用模拟数据运行，不会连接服务器。安装 Node.js 的 `playwright` 包及对应的浏览器后，可执行以下命令。

```bash
node --test tests/dashboard.cjs
BROWSER=chromium node --test tests/dashboard.cjs
```

已使用 macOS 15.4 SDK 验证 Rust 工程的格式化和依赖检查。若系统默认 SDK 使用了更新但不兼容当前链接器的 `.tbd` 架构标记，可显式设置：

```bash
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk
```
