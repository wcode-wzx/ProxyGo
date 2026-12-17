# ProxyGo 开发方案

## 产品目标

ProxyGo 在本地管理多个 SSH 主机，把本地代理通过 SSH 反向端口转发提供给远程程序。核心原则是所有远程修改可追踪、可备份、可恢复；只修改 ProxyGo 自己管理的字段或标记块；检测外部修改时不静默覆盖。

## 架构

```text
Tauri Web UI -> Rust commands -> JSON repository
                         -> OpenSSH process/tunnel manager
                         -> remote change manager
                                      -> remote ~/.proxygo + user config
```

当前使用系统 `ssh`，复用主机指纹、SSH Agent、ProxyJump 和用户现有 SSH 配置。

## 数据与回滚

本地 JSON 保存主机、代理和已应用变更的恢复元数据。私钥内容、密码和 token 不进入 JSON。远程每次变更生成 `~/.proxygo/operations/<operation>.json`，备份放在 `~/.proxygo/backups/`，记录目标、备份、应用前哈希和应用后哈希。

移除时：哈希未变化则恢复原始备份；哈希变化则仅删除 ProxyGo 标记块，保留用户改动，并保留备份供人工恢复。

## 迭代

### Phase 1：基础 MVP（当前）

- 主机 CRUD 和 JSON 原子保存；
- HTTP/HTTPS/SOCKS5 配置；
- SSH 反向隧道生命周期；
- SSH 和实际 `curl` 代理测试；
- Google、GitHub 及自定义 URL 的代理延迟测试；
- Shell 标记块、备份、哈希检测和恢复；
- Tauri 桌面 UI。

### Phase 2：可靠性（已完成基础部分）

- 隧道退出监控、自动重连和指数退避（已完成）；
- SSH config / ProxyJump 选项（已完成）；
- 详细连接日志；
- 应用关闭时的进程回收；
- 隧道退出后的 UI 状态回收；
- 编辑状态保护，避免自动刷新覆盖未保存内容（已完成）；
- 连接状态、下次重试倒计时和最近错误展示（已完成）。

### Phase 3：Docker（已开始）

- 生成 Docker Compose 环境变量和 Linux host 网络片段（已完成）；
- 生成 Compose 运行时代理、build 代理和 Docker daemon 镜像加速配置；
- 首页主机工作台和快捷操作；
- 生成配置支持复制到系统剪贴板（已完成）；
- `host.docker.internal:host-gateway` 片段；
- 用户确认后才修改 Compose；
- 备份、结构化 YAML/JSON 修改和回滚；
- 容器内实际代理测试。

### Phase 4：Docker daemon

- `/etc/docker/daemon.json` 备份和 JSON 合并；
- 保留原字段、权限和所有者；
- systemd/launchd 重启与健康检查；
- systemd service、Git、npm/pip/apt 适配器。

## 验证

单元测试覆盖配置序列化、校验和标记块；集成测试覆盖真实反向转发、Shell 修改、回滚和外部修改。发布前执行 `cargo fmt --check`、`cargo clippy -- -D warnings`、`cargo test` 和 Tauri 打包。

0.1 只管理远程用户的 `~/.bashrc`，Docker 在下一阶段接入，先验证远程变更的可恢复性。

