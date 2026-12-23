# Token Monitor Lite

Windows 10/11 x64 本机用量托盘，使用 Rust、Tauri v2 和 Svelte 5。支持 Codex、Antigravity CLI／IDE SQLite、DeepSeek Harness。

## 来源与致谢

Token Monitor Lite 受 Token Monitor 启发，是按个人的 Windows 本机用量统计需求制作的精简版。感谢 Javis 和 Token Monitor 的贡献者开源原项目。Lite 延续原项目的主要界面与交互，并复用了部分图标。[Token Monitor 原项目](https://github.com/Javis603/token-monitor) · [图标许可](licenses/ICON-NOTICES.md)

## 使用

1. 解压完整 ZIP，运行 `TokenMonitorLite.exe`。详情窗口依赖 Microsoft Edge WebView2 Evergreen Runtime。
2. 托盘悬停查看简写的今日 Token 和估算成本。左键在托盘图标旁打开或关闭详情，点到窗口之外时详情自动收起。右键打开、刷新、退出。Win11 优先使用系统圆角和毛玻璃，Win10 按当前显示器的缩放比例裁切窗口四角。毛玻璃不可用时，窗口仍显示圆角半透明渐变。右下角齿轮打开设置，按 Esc 返回原来的视图。
3. 右上用 `DAY`、中间页签和 `TOTAL` 切换统计周期。在「设置 → 采集 → 统计范围」选择本周、近 7 天或近 30 天（默认），中间页签对应 `WEEK`、`7D` 或 `30D`。本周按系统的周首日计算，近 7 天和近 30 天均包含今天。会话支持 `DAY`、`MONTH` 和 `TOTAL`。
4. 左下点击当前视图依次切换主页、额度、工具、模型、会话，箭头直接选页。首页额度区任意位置可进入额度页，点工具名可定位到对应工具。工具页展示 Token 用量，工具、模型和提示摘要均可展开。会话支持按工具筛选、搜索和翻页，全页 Token 用 K／M／B 简写。

拖动详情窗口边缘调整大小后，Lite 会把宽高和外观设置一起保存到本机的 `appearance.json`。重启后按上次调整的尺寸打开，并根据当前显示器的缩放比例和可用空间适配。窗口较矮时，可用滚轮或触控板滚动内容。

工具和模型的展开行按输入总量计算缓存命中与未命中的比例。缓存写入计入未命中，推理计入输出。

首页「活动」和「趋势」统计截至昨天的 Token 用量。在托盘打开首页时，Lite 在创建窗口前读取 SQLite 中的活动缓存，随首页展示。缺少当天缓存时，窗口先显示，后台补算历史。在活动图上悬停某天，可查看以 K／M／B 简写的该日 Token 总量。

首页最近会话在全部统计周期内均展示当前周期最近活跃的会话（默认 5 条，可在「设置 → 外观」中调整为 0–20 条，设为 0 可隐藏），并把可用的模型、思考等级、时间、调用次数、缓存命中和生成速率排在同一行。会话列表和详情顶部显示当前周期的会话平均生成速率。Codex 的上下文占用取自最近一次请求，活跃会话结束一段时间后收起。展开提示摘要可查看逐轮明细，可点击会话 ID 复制。费用显示在会话层。

首页、会话列表和同步摘要按主会话汇总。Codex 的子代理和自动审批、Antigravity 的子代理、DeepSeek Harness 的委派会话均按明确的父子关系归组。每次模型请求的 Token、调用次数和费用只计一次。本机详情可分别展开各个子代理和后台审批，查看逐次调用。Antigravity 的非文本输入也会单独分组。

缺少父会话信息的旧审批仍单列为「后台审批」。同名工作区下的独立会话、DeepSeek 的手动分叉都保留独立记录。仅复制的历史用量不重复计入。

Antigravity 从执行配置的模型变体读取思考等级，会话摘要显示主会话最新一条有用量的生成记录的档位。DeepSeek Harness 的摘要取最近一份请求配置，逐轮优先显示提供方记录的档位。档位缺失时留空。

逐轮计时可读取本机 CC Switch 数据库中与响应 ID 对应的路由记录。路由速率取首字到结束，输出至少 100 Token 才显示。思考未外露且有推理计数时，速率注明近似。日志估算以 `≈` 标记，速率含首字等待，输出至少 200 Token 才显示。Antigravity 使用 SQLite 记录的首字等待与后续输出耗时。Codex 需要新版日志的输出项开始时间，开头直接调用工具时省略首字估算。

费用是 API 价格估算。部分模型或 Token 项缺价时显示已计价小计，全部缺价时显示暂无估价。Lite 和 Tokscale 共用数据目录下的 `tokscale/cache/pricing-litellm.json`。启动时先读取本机缓存，缓存缺失或损坏时使用 [内置价表](https://github.com/BerriAI/litellm/blob/0862d514db51561b85e7dd9b0764c3d407c35d3a/model_prices_and_context_window.json)（2026-12-19，含 [GPT-6.3 Astra](https://developers.openai.com/api/docs/models/gpt-6.3-astra)）。

首次使用或距上次成功更新满 24 小时，Lite 在后台运行 [`tokscale pricing refresh`](https://github.com/junhoyeo/tokscale/blob/main/docs/offline.md)。Tokscale 会下载 LiteLLM、OpenRouter 和 models.dev 目录。Lite 只启用下载成功且通过校验的 LiteLLM 价表，其他目录下载失败不影响此次更新。LiteLLM 更新失败时继续使用原价表，运行期间 1 小时后重试。日常用量扫描仍以离线方式运行。价表只更新下载时间时不会触发重算。

Codex 和 Antigravity 的用量统计、额度预测共用一套模型别名规则。Lite 优先使用完整型号的报价，再在同一供应商内识别版本写法、发布日期、发布标记和推理档位。例如 `gpt-6.3-astra-xhigh` 可匹配 `gpt-6.3-astra`，`claude-opus-4.6-thinking` 可匹配 `claude-opus-4-6`。也支持 `-control`、`-tiered` 和 `gemini-3.8-flash-n` 这类 Flash 单字母实验后缀。

Antigravity 记录的 `gemini-4-helium` 没有独立报价时，Lite 可使用 [Google 公布的 `gemini-helium`](https://aistudio.google.com/docs/pricing#gemini-helium) 在当前价表中的单价。即使价表移除了 `gemini-4-helium-eap`，已缓存的用量和额度预测仍会随单价更新。

Lite 保留型号、版本和参数规模的区别，例如不会用普通 Codex 的价格估算 Codex Max 或 Spark。别名对应多种报价、没有同型号报价或缺少用到的 Token 单价时，仍标记为缺价。价表或匹配规则更新后会自动重算缓存金额，无需重置预测。

Antigravity 的 `gemini-4-neon-control` 和 `gemini-4-hydrogen-tiered-high` 缺少独立报价时，分别按 [Gemini Neon 和 Hydrogen 的公开基础价](https://aistudio.google.com/docs/pricing) 估算。

从现存的工具日志重算。Codex 的原生日志目录包括 `sessions` 和 `archived_sessions`。Antigravity 读取 CLI、IDE 的会话数据库，包含 `.gemini/antigravity-ide` 和 `.gemini/antigravity-backup` 下的原生 SQLite。打开 Antigravity 后，发起模型请求才会产生当日 Token。旧 `.pb` 来源暂不可读，旧 Token Monitor 归档继续在 Electron 版查看。Lite 使用自己的 `%LOCALAPPDATA%\TokenMonitorLite` 数据目录，提示摘要按需从源记录读取。

额度页按工具和模型显示剩余比例、余额和重置倒计时。各模型的 5 小时和每周额度统一按可用宽度并排或上下排列。悬停或点击某项额度，查看该项的剩余走势和近 14 天每日用量。图表卡片贴在主窗口侧边，与当前额度行对齐。每日用量来自本机观测到的变化，跨日的变化单独显示。Codex 可从近期本地日志补齐观测，其余工具从首次成功读取起积累。历史记录保存在 Lite 数据目录的 `quota-history.sqlite`。

Codex 和 Antigravity 的 5 小时、每周窗口在重置时间下显示预计整窗的 Token 和 API 等值美元。悬停、点击或键盘聚焦圆形 `!`，可看预计剩余、本周期本机已用和估算依据。每周额度开始消耗后，按剩余比例与距重置天数显示日均可用额度。距重置不足 24 小时时，显示重置前可用的百分比。周预算只需额度读数，采样期间也可查看。

启用该工具的用量采集和额度读取后，Lite 启动时取基线，之后随用量变化补采，按额度刷新间隔合并。托盘空闲期间，待补采的额度随用量检查一起处理。首次启动或从旧版升级时，Lite 在后台从近 15 天的可读日志补建每次请求的 Token 分项。单价变化时按缓存分项重算金额，更新额度预测，并重新扫描已缓存的用量周期。额度历史和预测重置时间均保留。

预测按账号、套餐、额度组和窗口分别计算。Lite 将本机请求与实际额度扣减配对。本期有效扣减累计达到 5 个百分点后采用本期数据，此前可使用近 15 天的历史参考。样本不足时仍可查看已用量。

**整窗预测 = 本期已消耗部分 + 预计剩余。** 已消耗部分保留本机记录。实际扣减中未能配对的部分按窗口均值补估，避免重复计算。剩余额度按近 7 天（滚动 168 小时）各模型的 Token 占比推算。例如 1 次大请求用了 80 万 Token，另一个模型 20 次共用了 20 万 Token，两个模型的权重分别为 80% 和 20%。5 小时和每周窗口都可跨自然重置参考之前的用量，切换账号、套餐或手动重置预测后从新基线开始。

各模型的消耗率至少需要 2 个仅使用该模型的扣减区间，合计达到 5 个百分点。Lite 先用更早的数据预估后续扣减，至少比较 3 次且平均误差不高于窗口平均，才使用分模型消耗率。否则按近 7 天同组、同窗口时长的有效扣减与 Token 总量计算平均消耗率。近 7 天计入额度的调用不足 3 次、日志有缺口或没有可靠消耗率时，使用窗口均值。悬停预测旁的 `!` 可查看估算方法、调用数和各模型的 Token 占比。跨设备用量、缓存命中率或任务类型变化仍会影响估算。

Codex 日志明确记录速度档位时，Lite 使用 OpenAI 公布的同模型订阅倍率，例如 GPT-6.2 Astra 和 Sol 的 Fast 为 2 倍、Ultrafast 为 6 倍。未记录档位的请求按自身观测校准。免费自动审批检查计入本机已用 Token，预测容量只统计消耗额度的调用。[OpenAI 订阅额度与速度倍率](https://learn.chatgpt.com/docs/pricing#speed-multipliers) · [Codex 自动审批说明](https://help.openai.com/en/articles/11369540-using-codex-with-your-chatgpt-plan)

Antigravity 按服务返回的模型组分别校准 5 小时与每周额度。同一周期内读数回跳时，将受影响区间的净扣减与整段已记录的请求配对。Google 说明同组模型共享两种窗口，基础额度取决于工作量和可用容量。[Google 模型额度分组](https://antigravity.google/docs/cli/commands/usage) · [Google 基础额度说明](https://antigravity.google/docs/plans)

Codex 和 Antigravity 的整窗和剩余金额均按共享价表的 API 基础价折算。部分模型缺价时，Token 预测仍包含所有消耗额度的请求，金额只统计完整计价的请求，标为「部分估算」。加权时，Lite 用近 7 天完整计价请求的金额小计除以同期计入额度的 Token 总量，再乘以预计剩余 Token。近 7 天的模型组合全部缺价时，金额沿用窗口平均估算。若有效样本全部缺价，显示「暂无估价」。悬停或点击预测旁的 `!` 可查看缺价模型列表。

点击缺价提示后的「刷新单价」，可立即联网更新共享价表，无需等待自动更新或重置预测。刷新期间各窗口共用一次下载。单价变化后，Lite 自动重算预估，已补齐的窗口会隐藏提示和按钮。若最新价表仍缺价，点击处会显示「已刷新，部分模型仍缺价」。下载、校验或保存失败时保留原价表，可再次点击重试。

点击预测旁的「重置」，可让对应工具、模型组的单个窗口重新采样。本周期已用 Token、估价和额度历史均保留。从重置后的首次有效额度读数开始，累计有效扣减达到 5 个百分点即可重新显示预测。重启 Lite 后仍按这个起点计算。

运行中的 Antigravity 提供实时额度和重置时间。Lite 优先读取分组额度，旧版服务可回退到模型额度。套餐名暂时读不到时仍显示有效额度，包括剩余 0% 的窗口。每轮 Codex 在线刷新读取一次登录信息，并行查询 5 小时／每周额度和 Banked Reset，合并后更新面板。常规额度请求失败或响应没有可用窗口时，使用本机日志或上次可用读数。服务只返回一个窗口时，按其时长显示对应额度。用量变化时也可从本机日志更新常规额度。点 Banked Reset 旁的 `i` 查看各次的到期明细。配置 `DEEPSEEK_API_KEY` 或 `DEEPSEEK_KEY` 后可显示 DeepSeek API 余额。

启动、面板定时刷新和托盘空闲检查都会并行查询已启用的额度。从托盘打开主页或额度页时先显示上次结果，只有达到「设置 → AI 工具额度 → 刷新频率」才发起新一轮查询。托盘空闲检查即使没有新日志或已关闭所有用量采集，也会查询额度。在任一视图点右下角「刷新」，或从托盘菜单选「刷新」，也会立即发起同样的查询。Antigravity 向运行中的本机服务请求最新额度，DeepSeek 使用已配置的密钥查询余额。某项查询失败时，保留该项最近的可用读数。

在「设置 → 网络代理」可配置 Lite 自己的代理。支持 HTTP、HTTPS、SOCKS5 和 SOCKS5H，例如 `http://127.0.0.1:7890`。只填主机和端口时按 HTTP 处理。保存后，新发起的 Codex 在线额度、Banked Reset、DeepSeek 余额及 Lite 更新检查和下载使用此代理。需要账号密码的代理可通过 `HTTPS_PROXY` 环境变量配置。

自定义代理使用界面内的绕过列表。逗号分隔域名、IP、CIDR 网段或 `*`。主机可带端口，域名规则包含其子域。网段按目标 IP 字面量匹配，例如 `10.0.0.0/8` 或 `2001:db8::/32`。回环地址和链路本地地址直连，Antigravity 本机 RPC 走直连。代理地址留空并保存后，回环地址和 `NO_PROXY` 匹配的目标直连，其余请求依次使用 `--proxy-server` 启动参数、按协议选择的 `HTTP_PROXY` 或 `HTTPS_PROXY`、`ALL_PROXY` 和 Windows 代理。构建时的 Tokscale 下载读取构建进程的代理环境。

Windows 快捷方式的「目标」可参照下例填写，将路径换成实际安装位置。更改参数后，从托盘退出 Lite，再用该快捷方式启动。

```text
"D:\Program Files\TokenMonitor-Lite\TokenMonitorLite.exe" --proxy-server=http://127.0.0.1:1080
```

启动参数和环境变量均未配置代理时，先读取当前 Windows 用户的代理设置（含 PAC），再回落到 WinHTTP 默认配置。HTTP 代理由 WinHTTP 使用，HTTPS、SOCKS5 或带凭据的代理使用系统 `curl.exe`。`socks5h://` 由代理解析域名。`socks5://` 使用本机 DNS，连接失败且未收到 HTTP 响应时，再用同一代理解析。

价表刷新由 Tokscale 子进程负责，优先使用 Lite 代理设置，其次使用启动参数和环境代理。当前 Tokscale 不支持 SOCKS5。对无凭据的本机回环 SOCKS5 代理，刷新进程会尝试通过同一端口使用 HTTP CONNECT。仅支持 SOCKS5 的端口无法更新价表，Lite 会继续使用本地价格。可在日志里查看 `pricing refresh` 和 `pricing forecast`。

Lite 日志位于 `%LOCALAPPDATA%\TokenMonitorLite\logs\token-monitor-lite.log`。设置了 `TOKEN_MONITOR_LITE_DATA_DIR` 时，日志在该目录的 `logs` 下。日志使用 UTC，启动时接着写。文件超过 10 MiB（10,485,760 字节）后，下次写入前将原文件归档到同目录，例如 `token-monitor-lite-20261121-113104-252763900Z.log`，再写入新的 `token-monitor-lite.log`。

日志记录应用启动、正常退出、用量扫描失败和额度诊断。排查额度时可重新启动 Lite，再打开主页或额度页，点右下角刷新。

- `quota startup` 记录启动采集是否排入计划及工具开关。`codex_quota` 记录 Codex 共用的登录检查，`codex_usage` 和 `banked_reset` 分别记录两项请求的代理来源、HTTP 状态和失败阶段。`trigger=startup`、`trigger=panel`、`trigger=manual`、`trigger=tray_idle` 区分启动、面板自动刷新、手动和托盘空闲查询。
- `quota read` 记录读取来源和结果，包括额度记录时间 `observed_at`、读到时的年龄 `age_ms`、窗口剩余百分比和重置时间。Codex 会记录扫描文件数量和读取错误，Antigravity 会区分未发现端点、RPC 失败和响应缺少有效额度。
- `refresh` 记录面板检查是否命中缓存和等待时间。`quota publish` 记录后端采用的读数时间及是否变新，`panel` 记录面板采用的 Codex 和 Antigravity 读数时间。

Banked Reset 原有的 HTTP 状态、可用次数和缓存来源继续记录。日志仅记录诊断所需字段，省略令牌、账号 ID、代理地址及凭据和原始响应。

Codex 常规额度、Banked Reset 和 DeepSeek 的外网请求各自等待最多约 20 秒，并为 PowerShell 启动单独预留时间。三项可以并行读取，一项超时仍保留其他已返回的额度。

## 设置

- **外观**选择跟随系统、简体中文或 English。语言设置保存在本机，切换后立即应用到详情窗口和托盘。也可调节背景不透明度（65%–100%）、标准／较大／最大三档字号，以及首页会话条数（0–20 条，默认 5 条，设为 0 可隐藏首页会话栏）。
- **采集**选择追踪的工具和托盘空闲最长间隔。打开详情窗口或将鼠标移入托盘图标时立即刷新今日用量，窗口打开或鼠标停留期间，日志变化后约 3–5 秒开始采集。窗口收起且鼠标离开后，默认依次等待 1、3、5、10、20 分钟检查，之后每 20 分钟检查一次。期间的日志写入合并到下次检查，间隔继续递增。日志监看正常且没有变化时跳过用量扫描和用量库写入，仍查询已启用的额度，成功读数写入额度历史。再次打开、悬停或使用托盘菜单刷新会重置间隔。原来的实时设置对应默认 20 分钟上限，已选的 5、15、30 分钟对应各自的托盘上限。点工具名可查看日志目录和今日用量。切换追踪工具会从现存日志重新计算今日和当前周期的统计。
- **AI 工具额度**独立选择读取哪些工具的额度和主页、额度页的刷新频率。点工具名查看接入方式。收起窗口且鼠标离开托盘后，额度查询跟随「托盘空闲最长间隔」。设置保存在本机。
- **网络代理**显示代理来源，可保存代理地址和绕过列表。设置保存在 Lite 数据目录的 `proxy.json`。
- **多设备同步**连接自建 Lite Hub，保存连接、管理离线设备，并查看各设备的同步状态。支持实时或按 10／20／30 分钟上传。
- **关于 Lite**显示当前版本、可用新版、最近检查时间和发布页。自动更新默认开启，便携版在启动后及运行期间每 24 小时检查一次。通过校验的新版会在后台准备好，点击「重启并更新」后才安装。关闭自动更新后可手动检查和下载。

更新需要应用目录可写。Lite 在原目录替换应用、Tokscale 和随包文件，然后重新启动，沿用原有设置和用量数据。首次使用带更新功能的版本时，请从发布页下载并解压完整 ZIP。

## 多设备同步

在 Linux VPS 运行 Lite Hub，再在各台 Windows 的「设置 → 多设备同步」中填入同一个 HTTPS 地址和共享密钥。连接后可以在用量页切换全部设备、本机或指定设备，也可以从「设备」视图查看各台机器的状态和统计。

Hub 同步工具和模型用量、估算费用、活动趋势、近期会话统计与额度读数。逐轮记录、额度历史和预测留在本机。会话标题默认关闭，需 VPS 和发送设备同时授权。离线时仍采集本机用量，恢复连接后上传最新快照。

[Lite Hub 打包、部署与使用](server/README.md)

## 构建

需要 Windows x64、Node.js 22.15+（含 npm）、Rust MSVC 工具链、Windows SDK 与 `tar.exe`。

### 一键打包

双击仓库根目录的 `package-win.cmd`。脚本会检查工具链、准备前端依赖、校验 Tokscale 并构建便携版。生成的 ZIP 位于 `release/`，运行结果会保留在命令窗口里。依赖已安装时，也可以从终端执行 `npm run dist:win`。

### 打包 Hub 源码

双击仓库根目录的 `package-hub.cmd`。脚本用 Git 将当前提交的 Hub 源码打包到 `release/token-monitor-lite-hub.tar.gz`，并在命令窗口显示结果。

### GitHub 发布

同步 `package.json`、`package-lock.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock` 和 `src-tauri/tauri.conf.json` 中的应用版本并提交（可运行根目录的 `bump-version.bat` 一键更新）。推送与版本匹配的 `v` 标签后，Actions 会在 Windows x64 上执行检查和打包，将 `Token-Monitor-Lite-<版本>-win-x64.zip` 和含版本号、ZIP SHA-256 的 `update.json` 上传到对应的 GitHub Release。

```powershell
git tag -a v0.2.2 -m "Token Monitor Lite 0.2.2"
git push origin v0.2.2
```

重新运行可补传缺少的资产。更新清单以该 Release 上的 ZIP 为准。带预发行后缀的版本发布为 Pre-release，Lite 的更新只跟随稳定版。发布后可通过项目 Releases 的 `latest/download/update.json` 匿名读取清单，并核对其中的 SHA-256 与公开 ZIP 一致。

### 开发与验证

会话适配器统一在 `src-tauri/src/detail/provider.rs` 实现 `SessionProvider` 并注册到 `PROVIDERS`。新增工具时，在 `ToolSelection` 和 `tool_for` 中接入扫描来源。适配器用 `prepare` 补全父子关系和标题，`enrich` 填充列表元数据，`read` 只读取单个原生会话并跳过继承历史。可选的 `key` 规范化 ID，`is_review` 标识自动审批。公共层负责追溯主会话、按周期汇总扫描结果、分组展示明细和按响应 ID 去重。

新增 HTTP 调用使用 `scripts/windows-http.ps1` 的 `Invoke-LiteHttpRequest`。它接收目标 URI、方法、请求头和请求体，下载文件时传入 `OutFile` 和 `MaxBytes`。代理选择集中在 `Get-LiteProxy`，各提供方只负责构造请求和解析响应。

在仓库根目录运行。

```powershell
npm ci
npm run check
npm run dev
```

```powershell
npm run build
cargo test --locked --manifest-path src-tauri/Cargo.toml --features custom-protocol
```

测试时可为新进程设置 `TOKEN_MONITOR_LITE_DATA_DIR`（应用数据）与 `TOKEN_MONITOR_LITE_SOURCE_HOME`（工具日志），两者均使用绝对路径。追加 `--open` 可直接打开详情。

用 `node tests/make-fixture.cjs tmp/新的样例目录` 生成三个工具的脱敏样例和期待总数，含跨周期记录和 100 条以上的会话。将输出中的 `home` 设为测试日志目录。

### Tokscale 版本

`scripts/tokscale.json` 锁定发布仓库、标签、源码提交、Windows x64 资产与 SHA-256。当前使用基于 4.23.1 的 Token Monitor 分支构建。`npm run ensure:tokscale` 校验本地 `vendor/tokscale.exe`，需要时下载固定发布的资产。离线准备时，可以提前将对应资产保存到该路径。[固定版本发布页](https://github.com/Javis603/tokscale/releases/tag/token-monitor-44c18b0b)

升级时，将 `version`、`releaseRepo`、`releaseTag`、`commit`、`asset` 和 `sha256` 一起更新为目标构建的数据。用样例核对时区分桶、会话与模型分组，以及 Codex、Antigravity 和 DeepSeek Harness 的统计，再重新打包。Lite 的扫描器调用需要支持 `--bucket-timezone` 和 `--group-by client,workspace,session,model`。
