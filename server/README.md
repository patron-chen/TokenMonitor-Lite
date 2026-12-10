# 在 Linux VPS 部署 Lite Hub

Lite Hub 服务于 Windows 版 Token Monitor Lite。一个 Hub 和一组共享密钥对应一个同步组，组内设备可读取该 Hub 的同步数据并移除离线设备。

## 安装

1. 在 VPS 安装 Node.js 24.15 或更高的 24.x 版本及 Caddy。将 Lite 仓库检出到 `/opt/token-monitor-lite`。Hub 使用 Node.js 内置 SQLite，可直接运行 `npm run hub`。
2. 将部署样例安装到系统目录。用 `command -v node` 确认 Node 路径，必要时调整服务文件中的 `ExecStart`。

```bash
sudo install -d -m 0750 /etc/token-monitor-lite
sudo install -m 0600 /opt/token-monitor-lite/server/deploy/hub.env.example /etc/token-monitor-lite/hub.env
sudo install -m 0644 /opt/token-monitor-lite/server/deploy/token-monitor-lite-hub.service /etc/systemd/system/token-monitor-lite-hub.service
```

3. 用 `openssl rand -hex 32` 生成共享密钥，保存到 `/etc/token-monitor-lite/hub.env` 的 `TOKEN_MONITOR_LITE_HUB_SECRET`。保留一份密钥用于设置客户端。活动 SQLite 及 WAL 文件由 systemd 保存在 `/var/lib/token-monitor-lite-hub`。
4. 将域名的 A 记录及启用时的 AAAA 记录指向 VPS，放行公网 TCP 80 和 443。将 [Caddy 样例](deploy/Caddyfile.example)加入 Caddyfile，把域名换成实际域名，再校验并重载 Caddy。已有 HTTPS 反向代理时，为该域名转发到 `127.0.0.1:17321`，并让 `text/event-stream` 响应即时发出。
5. 启动并验证。健康检查返回 `{"ok":true,"version":1}`。

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now token-monitor-lite-hub
sudo caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
curl -fsS https://tokens.example.com/api/v1/health
```

## 接入 Windows

在每台设备的「设置 → 多设备同步」选择「连接到 Hub」，填入名称、HTTPS 域名和相同密钥。点「测试连接」，再保存。保存会启用同步。设备名称默认为 Windows 主机名，安装 ID 与 Lite 的用户数据目录绑定。各机器使用独立的数据目录。

连接后可按全设备、本机或单台设备查看用量。选实时上传时，日志变化会在托盘空闲期间照常触发采集。断线时继续本机采集，使用已有的同步缓存并显示离线状态。DAY、MONTH、WEEK 和滚动周期按来源设备本地日历计算，跨设备视图的 WEEK 从周一开始。近期会话摘要覆盖 DAY 和 MONTH，原始日志及逐轮内容留在本机。每台设备每个窗口最多共享 200 条会话摘要。额度历史和预测也在本机维护。

可在服务端设 `TOKEN_MONITOR_LITE_HUB_ALLOW_TITLES=1` 并重启，然后由每台发送设备单独开启「同步会话标题」。关闭客户端开关会撤销该设备已共享的标题，服务暂不可达时持续重试。将服务端变量设回 `0` 并重启，可清除整个 Hub 的已共享标题。访问密钥能读取该 Hub 授权共享的标题。

## 运维

- 状态和日志使用 `systemctl status token-monitor-lite-hub` 及 `journalctl -u token-monitor-lite-hub` 查看。TLS 或连接故障先检查域名、Caddy、端口及 Lite 的代理。更新程序文件后重启服务。
- 使用 SQLite 的 `.backup` 创建一致的在线备份，或在停止服务后备份数据库文件。恢复时停止服务，确保恢复的数据库及相应目录可由服务访问，再启动服务。保留同一个数据库可保留 Hub 身份及设备记录。
- 更换共享密钥时更新环境文件，重启 Hub，再更新每台 Windows 的已保存连接。停用一台设备后，可在它离线时从设备列表移除。若该应用再次同步，设备会重新加入。
- 在仓库运行 `npm run test:hub` 验证鉴权、快照替换、实时通知、标题撤销及重启恢复。
