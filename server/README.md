# Lite Hub 打包、部署与使用

Lite Hub 为 Windows 版 Token Monitor Lite 提供多设备同步。同一个 Hub 和共享密钥组成一个同步组，组内设备可查看同步数据及移除离线设备。

## 构建 Hub 源码包

Hub 由 Node.js 直接运行 `server/index.mjs`，使用内置 HTTP 和 SQLite 模块。VPS 使用 Node.js 24.15 或更高的 24.x 版本。完整仓库也可用 `npm run hub` 启动同一入口。[Node.js SQLite 文档](https://nodejs.org/api/sqlite.html)

在 Windows 双击仓库根目录的 `package-hub.cmd`。脚本使用 PATH 上的 Git，把当前提交的 `server/` 和许可证打包到 `release/token-monitor-lite-hub.tar.gz`，并保留命令窗口显示结果。

手动打包时，在仓库根目录创建 `release/` 后执行。

```sh
git archive --format=tar.gz --output=release/token-monitor-lite-hub.tar.gz HEAD LICENSE server
```

也可把 `HEAD` 换成要部署的提交或标签。仓库和解压后的源码包均可运行 `node --test server/hub.test.mjs`，验证鉴权、快照替换、实时通知、标题撤销和重启恢复。

用实际 SSH 端口、用户和主机替换下例，将源码包上传到 VPS。

```sh
scp -P 22 release/token-monitor-lite-hub.tar.gz user@vps.example.com:/tmp/
```

## 首次部署到 Linux VPS

### 安装 systemd 服务

以下使用随仓库提供的 systemd 单元，程序目录为 `/opt/token-monitor-lite`。

```sh
sudo install -d -m 0755 /opt/token-monitor-lite
sudo tar -xzf /tmp/token-monitor-lite-hub.tar.gz -C /opt/token-monitor-lite
sudo install -d -m 0750 /etc/token-monitor-lite
sudo install -m 0600 /opt/token-monitor-lite/server/deploy/hub.env.example /etc/token-monitor-lite/hub.env
sudo install -m 0644 /opt/token-monitor-lite/server/deploy/token-monitor-lite-hub.service /etc/systemd/system/token-monitor-lite-hub.service
```

编辑 `/etc/token-monitor-lite/hub.env`。

- `TOKEN_MONITOR_LITE_HUB_SECRET` 填入 `openssl rand -hex 32` 生成的共享密钥。各客户端使用同一密钥。
- `TOKEN_MONITOR_LITE_HUB_PORT` 默认 `17321`。Hub 监听回环地址 `127.0.0.1`，此端口供本机反向代理使用。
- `TOKEN_MONITOR_LITE_HUB_DB` 默认 `/var/lib/token-monitor-lite-hub/hub.sqlite`。样例单元用 `StateDirectory` 管理该目录。
- `TOKEN_MONITOR_LITE_HUB_ALLOW_TITLES` 默认 `0`。设为 `1` 后允许客户端自行开启会话标题共享。

用 `node --version` 确认版本，再用 `command -v node` 确认服务用户可执行的 Node 路径。如果与样例中的 `/usr/bin/node` 不同，调整已安装单元的 `ExecStart`。

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now token-monitor-lite-hub.service
curl -fsS --retry 3 --retry-connrefused http://127.0.0.1:17321/api/v1/health
```

健康检查应返回 `{"ok":true,"version":1}`。

### 配置 HTTPS 反向代理

将域名的 A 记录和启用的 AAAA 记录指向 VPS，放行 TCP 443。在现有 Apache2 或 Caddy 中配置转发。客户端填写 HTTPS 基地址，例如 `https://tokens.example.com`。反代保留 `Authorization` 请求头，并即时转发 `/api/v1/stats/stream` 的 SSE 响应。

#### Apache2

在对应域名且已配置证书的 HTTPS `<VirtualHost *:443>` 内加入以下规则。同一虚拟主机内如有通用的 `ProxyPass "/"`，先写 `/api/v1/` 规则。[Apache ProxyPass 文档](https://httpd.apache.org/docs/2.4/mod/mod_proxy.html#proxypass)

```apache
ProxyPass        "/api/v1/" "http://127.0.0.1:17321/api/v1/"
ProxyPassReverse "/api/v1/" "http://127.0.0.1:17321/api/v1/"
```

在 Debian 或 Ubuntu 上启用模块、校验并重载 Apache。

```sh
sudo a2enmod proxy proxy_http
sudo apache2ctl configtest && sudo systemctl reload apache2
```

#### Caddy

将仓库中的 Caddy 样例加入 `/etc/caddy/Caddyfile`，替换示例域名。使用自动 HTTPS 时放行公网 TCP 80 和 443。[Caddy 样例](deploy/Caddyfile.example)

```sh
sudo caddy validate --config /etc/caddy/Caddyfile && sudo systemctl reload caddy
```

### 验证 HTTPS

在客户端所在网络验证 HTTPS 入口。换成实际域名，应得到同样的健康检查结果。

```sh
curl -fsS https://tokens.example.com/api/v1/health
```

## 更新已有部署

先确认实际运行入口、环境文件和绑定挂载。

```sh
sudo systemctl show token-monitor-lite-hub.service \
  -p ExecStart -p EnvironmentFiles -p BindReadOnlyPaths -p BindPaths
```

上传新源码包后，将包里的 `server/` 解压到原程序目录。按本文首次安装的路径，用 `sudo tar -xzf /tmp/token-monitor-lite-hub.tar.gz -C /opt/token-monitor-lite server`。沿用现有的 `hub.env` 和 SQLite 数据库，以保留密钥、Hub 身份和设备记录。

如果单元将 `/root/TokenHub/server` 挂载到 `/run/token-monitor-lite-hub/server`，以 root 登录后更新挂载源 `~/TokenHub`。

```sh
tar -xzf /tmp/token-monitor-lite-hub.tar.gz -C "$HOME/TokenHub" server
```

更新源码或编辑 `EnvironmentFiles` 指定的 `hub.env` 后，重启 Hub 并验证。

```sh
sudo systemctl restart token-monitor-lite-hub.service
sudo systemctl is-active token-monitor-lite-hub.service
curl -fsS --retry 3 --retry-connrefused http://127.0.0.1:17321/api/v1/health
```

修改 systemd 单元时先执行 `sudo systemctl daemon-reload`。修改 Apache 反代配置时单独校验并重载 Apache。

## 接入 Windows

在每台设备的「设置 → 多设备同步」选择「连接到 Hub」，填入名称、HTTPS 基地址和共享密钥。点「测试连接」，再保存以启用同步。设备名称默认为 Windows 主机名，安装 ID 与 Lite 的用户数据目录绑定。各机器使用独立的数据目录。

连接后可按全部设备、本机或指定设备查看用量。支持实时或每 10、20、30 分钟上传，也可点「立即同步」。选实时上传时，日志变化会在托盘空闲期间照常触发采集。断线时继续本机采集，使用已有的同步缓存并显示离线状态。DAY、MONTH、WEEK 和滚动周期按来源设备本地日历计算，跨设备视图的 WEEK 从周一开始。近期会话摘要覆盖 DAY 和 MONTH，每台设备每个窗口最多共享 200 条。原始日志、逐轮内容、额度历史和预测留在本机。

### 同步会话标题

在服务实际读取的 `hub.env` 里设 `TOKEN_MONITOR_LITE_HUB_ALLOW_TITLES=1` 并重启 Hub。客户端重连后，每台发送设备在「多设备同步」勾选「同步会话标题」，再点「共享标题」。持有共享密钥的设备可读取已共享标题。

关闭客户端开关会撤销该设备已共享的标题，服务暂不可达时持续重试。将服务端变量设回 `0` 并重启，可清除整个 Hub 的已共享标题。

## 日常运维

```sh
sudo systemctl status token-monitor-lite-hub.service
sudo journalctl -u token-monitor-lite-hub.service -n 100 --no-pager
```

- 本机健康检查失败时看 Hub 服务日志。若本机通过但 HTTPS 失败，检查域名、证书和反代。若 HTTPS 通过但客户端连不上，在 Lite 检查地址、代理和共享密钥。
- 用 SQLite 的 `.backup` 为 `TOKEN_MONITOR_LITE_HUB_DB` 指定的数据库建一致的在线备份。绑定挂载部署以宿主机路径为准，例如 `~/TokenHub/data/hub.sqlite`。恢复时先停 Hub，确保恢复后的数据库及所在目录可由服务访问，再启动。
- 更换密钥时修改环境文件并重启 Hub，再更新各客户端的连接。设备离线后可从设备列表移除，之后再次同步时会重新加入。
