# ProxyGo

> 让远程服务器，安全使用你本机的代理。

作者：**wcode-wzx** · GitHub：[wcode-wzx/ProxyGo](https://github.com/wcode-wzx/ProxyGo)

远程仓库：`https://github.com/wcode-wzx/ProxyGo.git`

还在为手动配置远程服务器的 `.bashrc` 代理而烦恼吗？每换一台主机，就要重新填写代理地址、端口和环境变量；端口改了，又要登录服务器修改配置；不小心覆盖了原有 `.bashrc`，还可能影响其他用户或脚本。代理是否真的可用，也经常只能登录服务器后手动执行 `curl` 才知道。

ProxyGo 是一个 Rust + Tauri 2 桌面工具，把本机的 HTTP、HTTPS 或 SOCKS5 代理通过 SSH 反向隧道带到远程服务器。你只需要在界面中管理主机和隧道，ProxyGo 会处理远程端口、Shell 环境变量、代理连通性测试和 Docker 配置。

## 桌面安装包

在 [GitHub Actions 构建记录](https://github.com/wcode-wzx/ProxyGo/actions/workflows/desktop-build.yml) 选择成功的构建，下载对应平台的工件并解压。每份工件包含安装包和 `SHA256SUMS.txt`，保留 90 天。工作流只上传构建产物，不创建 GitHub Release。

- **macOS** · `ProxyGo-macOS-universal` 包含兼容 Apple Silicon 和 Intel 的 DMG。打开映像，将 ProxyGo 拖入“应用程序”。应用使用临时签名，未进行 Apple 公证。
- **Windows** · `ProxyGo-Windows-x64` 包含当前用户安装的 NSIS 程序，支持简体中文和英文。安装包未使用发布者证书签名。
- 两个平台都需要系统能运行 `ssh`。切换到安装版前，请先从托盘退出正在运行的开发版。如已开启登录自启，请在安装版中重新设置。

## 界面预览

### 首页

主机列表、快捷操作和工作台入口集中在左侧，右侧保留清晰的欢迎引导。

![ProxyGo 首页](docs/首页.png)

### 操作页

在操作页可以管理 SSH 隧道、Shell 代理，并测试 Google、GitHub 或自定义目标的代理延迟。

![ProxyGo 操作页](docs/操作页.png)

## 它解决什么问题

- **按终端开启代理**。ProxyGo 在 `.bashrc` 中安装 Bash 函数，新会话默认不启用。输入 `pg` 开启，`upg` 关闭。
- **保护共享账号**。检测到其他设备安装的 ProxyGo 配置时会提示并停止写入。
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

### 启动与后台

- 关闭主窗口后，隧道会继续运行。点击菜单栏或系统托盘的 ProxyGo 图标可以查看隧道数量、打开主窗口，或选择“退出并停止全部隧道”。再次启动应用会打开已有窗口。若无法创建托盘，应用会显示主窗口并保留正常的关窗退出行为。
- 在左侧“启动与后台”中开启“登录系统时启动 ProxyGo”，下次登录后会在后台运行。该开关默认关闭，会使用当前可执行文件的路径。移动程序后请重新设置。
- 在主机“配置 → 连接策略”中勾选“启动时自动连接”并保存。每次启动 ProxyGo 时只自动开启勾选主机的隧道，保持远程 Shell 配置不变。该设置默认关闭，与断线后的“自动重连”分开控制。

### 远程端口冲突

停止隧道后，在“配置 → 本地代理”点击“检测远程端口”。如果 OpenSSH 报告远程端口转发失败，ProxyGo 也会自动检测一次，并在操作页显示结果。检测会通过 SSH 在远程服务器上尝试绑定当前端口。端口被占用或没有绑定权限时会推荐其他端口。点击建议只会填入表单，请确认并保存主机后再启动。

- 优先使用远程 `python3` 临时绑定 `127.0.0.1`，检测后立即释放。没有 Python 时用 `ss` 检查 IPv4 监听列表，结果仅供参考。两者都没有时会提示无法检测。
- 端口可能在检测后被占用，SSH 服务器也可能限制转发。最终以隧道连接结果为准。
- 如果主机已有 Shell 配置，请先在原主机移除并恢复，再更改端口。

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

### 在当前终端使用代理

等隧道连接成功后，进入“操作”页，点击“应用到 Shell”。在服务器上新开一个会加载 `~/.bashrc` 的 Bash 会话，或在已有 Bash 中执行以下命令。

```bash
source ~/.bashrc
pg                 # 开启，也可以输入 proxygo
upg                # 关闭，也可以输入 unproxygo
```

已安装命令且隧道已连接时，点击“复制激活命令”，即可将 `source ~/.bashrc && pg` 粘贴到已有远程 Bash 终端执行。

加载函数不会更改代理变量。`pg` 为当前 Bash 及其后续启动的进程设置大小写的 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`。`upg` 恢复开启前的值，原本没有的变量会清除。重复开启不会丢失原值。关闭代理不影响其他终端、已运行的进程或 SSH 隧道。

旧版已配置的主机可点击“升级为命令模式”。确认后，ProxyGo 会核对本地记录、远端操作记录和旧版配置块，再替换自动导出的代理变量。**升级后请重新登录**，已打开的终端会保留旧版导出的变量。

### 共享账号与配置保护

- 同一个远程账号共用一份 `~/.bashrc`。应用或移除前，ProxyGo 获取该账号的操作锁，检查 `proxygo:<host-id>` 标记和设备标识。遇到其他设备的配置、无法核实归属的旧块或安装时发现同名函数、别名，会停止写入并提示。
- 共享账号需要分别使用各自的代理时，请选择不同的远程监听端口，在冲突提示中点击“复制环境变量”，粘贴到自己的终端执行即可，无需改动共享文件。
- 设备标识是保存在本地配置目录中 `device-id` 文件内的随机 UUID。请勿在设备间同步此文件。归属检查用于防止误操作，拥有同一 SSH 账号写权限的人仍可手动编辑文件。共用账号的设备应都升级到支持归属检测的版本。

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
5. 需要远程 Shell 使用代理时，点击“应用到 Shell”，在服务器上加载 `~/.bashrc` 后执行 `pg`。用完执行 `upg`。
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

### 构建安装包

推送主分支的应用代码或手动运行 `Desktop installers` 会触发双平台构建。macOS 会验证映像、签名和两种 CPU 架构，Windows 会执行静默安装并检查应用架构。也可以在对应系统上使用与 CI 一致的 Tauri CLI。

```bash
# macOS，使用 rustup 管理的 Rust 工具链
rustup target add aarch64-apple-darwin x86_64-apple-darwin
CI=true npx --yes @tauri-apps/cli@2.13.1 build --ci --target universal-apple-darwin --bundles app,dmg -- --locked

# Windows x64，在 PowerShell 中运行
npx --yes "@tauri-apps/cli@2.13.1" build --ci --target x86_64-pc-windows-msvc --bundles nsis -- --locked
```

产物在 `target/<目标平台>/release/bundle/` 中。macOS 仅需当前架构时可省略 `--target universal-apple-darwin`，输出目录为 `target/release/bundle/`。

### 常用检查

```bash
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
node --check web/app.js
cargo build --features custom-protocol
```

端口检测的本地测试需要 Python 3。界面回归测试用模拟数据运行，不会连接服务器。安装 Node.js 的 `playwright` 包及对应的浏览器后，可执行以下命令。

```bash
node --test tests/dashboard.cjs
BROWSER=chromium node --test tests/dashboard.cjs
```

已使用 macOS 15.4 SDK 验证 Rust 工程的格式化和依赖检查。若系统默认 SDK 使用了更新但不兼容当前链接器的 `.tbd` 架构标记，可显式设置：

```bash
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk
```
