# BOARD.md — Baka Launcher 剩余任务

> 基线：`2026-12-09` 夜间长途轮次。P0–P4 已收口；本表只列未完成项。
> 状态口径：`待设计` / `待认领` / `在办` / `待验收` / `BLOCKED(外部)`。完成后从本表删除，回执写进提交信息。
> 事实来源：`DESIGN.md` §5/§9/§10/§11/§12/§13/§16、`README.md`、当前代码审计。
>
> **接手点（2026-12-10 下午）**：`T-33` 已按「按行合并」落地；`P6-4` 延后，`R-2` 仍等外部证书/更新密钥。前端验证走 §8 的 `web` 回路（2 s，不编译 Rust）。

## 0. 基线

- 已交付：实例宿主、eraTW 探测与启动（`RuntimeDriver` 驱动层）、进程/日志/存档命令、内容包安装与诊断、wiki 目录清单、P0 schema v2、P1 Base/Instance + overlay、P2 manifest v2 + BLAKE3、P3 在线安装、P4 基座切换/事务/存档快照、P6-1/P6-2 运行时驱动、**P6-3 运行时包验签与安装**、**P6-5 ExternalRuntimeDriver**、P7 壳/详情/任务中心、**X-1 定义驱动**、**X-2 真实包 E2E**、**X-4 并发闸**、**X-5 性能基线**、**P5-0 格式冻结**、**P5-1/P5-2/P5-3/P5-4/P5-5/P5-6 创意工坊**、**P7-4 工坊界面**、**数据根与 WebView2 缓存迁出 AppData**、**T-33 CSV 按行合并**。
- 验证：`cargo test --lib` 169 passed / 9 ignored；`cargo check` 零 warning；真实语料冒烟 `smoke_real_eratw_launch`（runtime=emuera）与 `smoke_real_eratw_content_pack`（16120 文件全链路）双绿（上一轮基线，本轮未重跑）。
- 发布：`pnpm tauri build` 出 NSIS `Baka Launcher_0.1.0_x64-setup.exe` 4.82 MiB。
- 冷启动（`tools/coldstart.ps1`，release，到窗口出现）：热 156 / 170 / 171 ms；构建后首次 668 ms（16.7 MB exe 冷页缓存）。
- 命令面：`lib.rs` 与 `COMMAND_NAMES` 双向对齐，69 条。
- 性能：定点事务后装包 32 ms 快照 + 232 ms 应用 + 41 ms 提交（原 155–220 s），卸包 3 s（原 155 s）；建基座顺手落校验缓存，首次快速校验 45 s → 1.1 s；热校验 1.1 s（≤1.5 s 达标）；5000/16000 文件 overlay 物化全 hardlink（`tools/perf.ps1`）；1 万包内存搜索 <50 ms（单测闸）；实例占用只算独占字节，条目 16155 → 41、读数 604 MB → 1.0 MB（原详情形每开一次扫 3–6 s）。
- 当前产品形态：库 / 实例详情（概览·内容包·存档·日志）/ 工坊（源·搜索·安装）/ 任务中心四视图；玩家可见文案 289 条，主包 247.02 KB raw / 78.64 KB gzip（预算 250/90；详情页三段文案已拆到懒加载 chunk）。
- 日志：解码单源在 Rust（实例声明 → 严格 UTF-8 → GB18030），事件与分页都送文本；面板消费 `baka:launcher-log`，Emuera 这类 stdout 恒空的运行时首屏直接铺 `emuera.log`。
- 导入：本地目录默认带源 `sav/`（复制，不链接），基座始终不含存档。
- 调试：`tools/debug.mjs`（CDP，`web` 回路 2 s 到界面、零 Rust 编译；`serve` 回路才起真壳）+ `src/dev/mock.ts` 浏览器假宿主。见 §8。

## 1. 在办

| 任务 | 当前判据 / 落点 | 状态 |
|---|---|---|
| **P7-2** | 四区真机逐个点过：装/卸/启停/排序/诊断、改名、校验两颗按钮、清空已结束；宿主链路有真实语料 E2E | 完成 |
| **P7-3** | 任务中心：进度/取消/终态/清空已结束；事件驱动 + 10 Hz 合并 + 聚焦 reconcile；真机验过取消与清空 | 完成 |
| **P7-5** | 存档/日志界面：备份/恢复/导入/导出、会话/分页/导出、从源目录取回存档、游戏自己的日志 | 完成 |
| **P7-6** | 主包 247.02 KB raw / 78.64 KB gzip（预算 250/90）；文案导出 289 条无差异；冷启动热 156–171 ms（预算 400 ms） | 完成 |
| **R-1** | capability 只有 `core:default` + 关闭/最小化/最大化/拖动 四条窗口权限；CSP 显式且 `object-src/base-uri/form-action/frame-ancestors` 全锁 | 完成 |

## 1.1 已知限制（不是待办，是口径）

- `shared` 隔离的写入要逐根（`instanceId, rootId`）原生授权，目前没有授权界面，只有 `overlay`/`copy` 能一步到底。
- 工坊安装任务曾在界面长时间显示「排队中」而实际已在跑/已完成；本轮已修 `update_progress` 不同步 `state` 的根因，真机不再复现。
- 老实例（新导入口径之前建的）`sav/` 仍是基座硬链接，靠启动前 `detach_save_roots` 拆开；绕过启动器直接双击 overlay 里的 exe 时这条保护不生效。新导入的存档一律是独立副本。


## 2. P5 创意工坊

已全部落地，表内不再保留空行；实现口径见 `DESIGN.md` §10.1–§10.3。

| ID | 结论 |
|---|---|
| **P5-1** | `engine/workshop/verify.rs` + `engine/signed.rs`：Ed25519 验签、清单自检、载荷类型闸、条目数/字节上限。4 条单测 |
| **P5-2** | `source.rs` / `index.rs`：源表原子写；`dir` 与 `https` 两实现，`git` 明确拒绝；索引签名覆盖字节原样且签名者必须等于源 id；缓存先签名后索引 |
| **P5-3** | **以内存搜索替代 SQLite**（裁定见 §7）：`search.rs` 前缀/包含/标签/描述打分，1 万条 <50 ms；无 bundled 依赖、无 DB 生命周期 |
| **P5-4** | `resolve.rs`：`Version`/`VersionReq`（`* 精确 ^ ~ 比较链 逗号合取`）、DFS 回溯高版本优先、环/冲突/缺依赖前置拒；`content.lock.json` 原子写 |
| **P5-5** | `install.rs`：预检在返回 `TaskDto` 之前做完，任务内只搬字节；取包→哈希→验签→清单对账→`content::{plan,apply}`→合并锁 |
| **P5-6** | `host/commands/workshop.rs` 9 条命令，只认 ID；`sync` 是唯一联网读命令，网络在 async 段 |


## 3. P6 运行时

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P6-4** | KoteraDriver | 外部前置 `kotera-host.jar`；按模板拼参；`compiled/kotera/<erbcc版本>/<源树哈希>/`；能力位 `nativeMods/sidecarSaves/displayList`；无宿主时确定不可用，不伪造成功 | `engine/runtime/kotera.rs`、`games/` | `DEFERRED(用户裁定: 延后)` |

## 4. P7 前端

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P7-4** | 工坊界面 | 源列表/添加/移除/同步、搜索、包行（版本·kind·已装·可更新·依赖·冲突）、安装/卸载；空态/无索引/无实例三态分开；真机验证同步后包行渲染 | `src/views/WorkshopView.tsx` | 完成（安装按钮在零实例时禁用） |

## 5. 跨阶段

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|

## 6. 发布

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **R-2** | 打包、代码签名与更新器 | NSIS 干净机安装/启动/卸载；启动器自身代码签名（自签名开发证书，仅本地验证）；更新器公钥固定、拒绝不安全传输；版本/通道明确 | `tauri.conf.json`、CI/打包脚本 | `BLOCKED(干净机安装)` — updater 已接入，2026-12-11 真机 0.1.0→0.1.1 升级闭环通过（exe FileVersion 0.1.1、旧进程退出、注册表 DisplayVersion 0.1.1） |
| **R-3** | 发布门 | 已验证：`cargo check --all-targets` 零 warning；`cargo test --lib` 169/9；真实语料双冒烟；`pnpm build` 2 s；`pnpm tauri build` 出 NSIS 4.82 MiB；冷启动热 156–171 ms | `README.md`、发布脚本 | 完成（干净机安装留给 R-2） |

> 2026-12-10 裁决：不申请 CA 证书，不新建密钥私仓；本地开发证书与更新密钥已备，加密归档已生成，待拷离线介质。

## 7. 已裁定，不再作为任务

- 不做 OS 容器、VHDX、Windows Sandbox、ProjFS 作为运行前提。
- 不做每实例全量复制；仅跨卷硬链接失败时回退复制。
- 不做启动全量扫盘/全量校验；热校验信任 `size + mtime`，深度校验才全量读盘。
- 不做并行解压；不做无签名工坊直装；不在启动器里重写 ERB 解释器。
- 300 ms 同步建实例不是目标；命令立即返回 `TaskDto`，物化在后台任务。
- 1.5 s 是热校验目标，不是冷校验目标；冷校验受 Defender 与 16k 文件打开成本约束。
- 后台面只有 UserVisible / Background 两档；启动/停止走同步命令，不进闸。
- 工作簿包格式冻结：对外 `baka.package.json` + `baka.package.sig`，内部暂存仍用 `pack.json`。
- 运行时包签名覆盖 `runtime.json` 原始字节，不做 JCS 规范化（`files[].sha256` 已锁包内字节；规范化只增跨语言 bug 面）。
- 第三方运行时的参数只走清单模板四个占位符，永不进 shell；缺 JDK 只报 `unavailable`，不代装。
- 工坊索引不引 SQLite：万级条目载进内存全扫即亚毫秒，缓存可删可重建；bundled SQLite 只换来几 MB 包体和一条 DB 生命周期。
- 工坊 git 源走本机 `git` 子进程（浅克隆），不引 libgit2：缺 git 只报"本机没有可用的 Git"，不代装；只收 `https://` 地址。索引仍走同一套验签（`git.rs` 只做运输）。
- 陈旧索引守卫按 7 天、只对远端源（`https`/`git`）生效，判据是缓存索引文件的 mtime，不是 `sources.json` 的 `lastSyncAt`；本地 `dir` 源不设上限。
- 自更新允许一次非用户触发的联网（2026-12-11 裁定）：首帧后 90 s 静默查一次、24 小时最多一次、失败静默、只点红点不下载。冷启动可交互仍是零网络。
- 不做同键下载合并（single_flight）：进程内两个下载点都在安装闸（上限 1）里，结构上不可能并发；残余的"同机两个启动器"属于单实例守卫，不归下载层。
- 工坊只收游戏内容：PE 家族、脚本宿主、快捷方式、JAR 一律在包闸拒；运行时包只走 `launcher/runtime/*` 的签名链路。
- 日志解码只在 Rust 做一套（`decode_text`），TS 侧不再保留 base64 + TextDecoder 的第二实现；会话文件仍写原始字节，导出诊断包不丢信息。
- 本地目录导入默认带源 `sav/`，但只复制不硬链接；工坊安装不采纳包内存档。
- 无边框窗口 + 自绘标题栏（2026-12-11 裁定）：`decorations:false`，标题栏/窗口按钮由 UI 画，动作与状态各一条命令；代价是没有 Win11 悬停"贴靠布局"浮层，保留不可见 resize 边框与 DWM 圆角/投影。
- 默认主题是冰蓝 `ice`（2026-12-11 裁定）：色值按应用图标取样，灰白 `light` 删除，只留冰蓝 / 深墨 / 午夜三套；`system` 映射到 ice/dark，窗口 `theme` 不再写死。
- 进度条照上游的追数律逐帧推进（2026-12-11 裁定）：`p += dt * clamp((goal-p)*3, 0.12, 0.9)`，宽度写 DOM 不进 state；数字每 5% 弹一下；装完在行右端放一枚小星，失败不放。斜纹改走合成层（2026-12-12）：条纹铺在 `::after` 上 `translateX`，不动 `background-position`。
- 背景是一张纸（2026-12-12 裁定）：网点 + 顶部透气 + 四周墨边 + 右上排线，全是静态 CSS 渐变；暗底压到亮底三分之一（9% → 3.5%），否则深色主题整片像磨砂屏。集中线与漂移雾光评估后未采用。
- 滚动只发生在舞台里（2026-12-12 修复）：`.body` / `.stage` 显式 `min-height: 0`；不写就会在内容超屏时让整页长滚动条，顶栏（拖动柄）与图标栏跟着滚走。
- 舞台滚动位置按路由记忆（2026-12-12）：返回原位、新详情从顶部开；滚动超过 4px 时顶栏压一条 3px 墨线硬投影。
- 界面语法是漫画，不是"色差分层"（2026-12-11 裁定，同日第二次修订）：实体描墨线（`--color-ink`，1.5/2px）、纸片压零模糊硬投影（`--shadow-hard`）；模糊阴影、径向辉光、毛玻璃三样连 token 一起删——它们和墨线纸片互相拆台（实测卡片像贴纸、装饰像别的游戏）。暗底墨线翻成 44% 粉笔线；选中态一律"涂黑"；进度条是 10px 高带墨框的斜纹条（`--stripe: 6px`）。
- Sakuga 特效整层只搬内核，形只留樱瓣与バカ（2026-12-11 裁定，同日第二次修订）：冲击帧、气场环、魔法阵全部删除——冲击帧太突兀，魔法阵是西式神秘学符号、铺满半屏抢注意力。拟声字是片假名 **バカ**（`copy.fx.start`，不带感叹号），纸色字身 + 粗墨边 + 墨色硬投影，摆在按钮左边留白。静息态零像素、零 rAF。
- 定位是东方社区的一份子（2026-12-11 裁定）：`copy.meta.tone` 改成"简洁、清楚、不摆架子"，`app.tagline` = 「东方 era 系启动器」；趣味只在用户动作那一拍（按下启动、装完），页面静息态仍是零动画，不做整站皮肤。
- 动效语汇整包复用 kojo-editor（2026-12-11 裁定）：节奏/缓动/按压/逐行入场/主题揭示逐值搬，落 `src/design/motion.css`；不重画一套"差不多"的曲线，也不做整站皮肤与常驻动效。
- 主题轮换按"看得见的主题"算下一格（2026-12-11 裁定）：`system` 在亮色系统下解析成 ice 时，下一格是 dark 而不是同色的 ice；与 system 视觉等价的那一档不再能单独选中。切换用 View Transition 圆形揭示，揭示层不吃指针。
- 品牌图标取代 Kojo 字标：rail 顶部、空态占位、README 头部、托盘共用一套 `source.png` 派生的图标，不再用"ば"字当品牌记号。
- 调试分两条回路：`web`（vite + 无头 Edge + 假宿主，不编译 Rust）是前端验收的默认入口；只有真 IPC、窗口行为、打包产物才回 `serve`（真壳 + CDP）。
- vite 不监视 `src-tauri/`、`dist/`、`copy/`、`.baka-debug/`：`target/` 的几十万个产物会让 chokidar 建索引十几秒，期间 dev server 已 listen 但请求全部不回包（曾长期被误判成 WebView2 渲染器卡死）。

## 7.1 P8 网盘来源与登录（2026-12-16 立项，方案见 `DESIGN.md` §20）

| ID | 任务 | 验收判据 / 落点 | 状态 |
|---|---|---|---|
| **P8-1** | `core/source.rs` 来源契约（Resolve + Materialize） | 已落 `core/source.rs`：`SourceRef/RemoteEntry/ResolvedLink`、`schemaVersion`、`#key` 脱敏、稳定错误码（12 个新增 `LAUNCHER_NETDISK_*` / `LAUNCHER_SOURCE_*` + 文案）；单测覆盖路径逃逸/未来 schema/脱敏 | 已完成 |
| **P8-2** | 清单 v10：网盘来源字段 | 已落 `CatalogEntryDto.sources`（`serde(default)`）与 `gameId`，`CATALOG_REVISION` 9→10；entry_of 接受纯 sources 条目；v10 往返 + 旧缓存夹具测试通过 | 已完成 |
| **P8-3** | Rust 免登录 provider：蓝奏云 | 已落 `engine/source/lanzou.rs`：分享页 → 签名 → `ajaxfile`/`ajaxm` → `dom/file/url` → 跟重定向出直链+请求头；`download_with_headers` 全程带 Referer/UA/Cookie；fixture 测 + 真实链接（`wwaxl.lanzouc.com/ia62a4fl9qwd` pwd `fwn9`）ignored 冒烟通过 | 已完成 |
| **P8-4** | 外接 YunX 伴随进程契约 | Rust 侧协议/进程管理已落 `engine/source/sidecar.rs` + `yunx.rs`（`hello/status/connect/resolve/direct/cleanup`、JSONL、Job Object、握手版本闸、错误码映射、状态归一；伴随进程透传代理环境变量）；独立仓库 `Poboking/baka-yunx-bridge`（AGPL-3.0）已 fork 并落 `--baka-rpc`（`rpc/BakaRpcProtocol.kt`、`BakaRpcService.kt`、`BakaRpcLogin.kt`、`BakaRpcServer.kt`、`Main.kt` 入口改道 stdout），`compileKotlin` 通过；主包未内置 | 已完成（真机登录窗/解析待验） |
| **P8-5** | 安装链路接入 | 安装 worker 支持 `sources[]`（按 `into` 分组、组内备选顺序回退）、Resolve/Materialize 写入事务暂存、复用下载/校验/overlay/回滚；命令仍只认 entryId；失败不产半实例 | 已完成 |
| **P8-6** | 设置页网盘卡与错误面 | 设置页新增「网盘」卡（蓝奏免登录可用、5 个登录网盘状态 + 唯一动作、缺失助手安装入口），文案全进 `zh-CN.json`（`pnpm copy:export` 640 条） | 已完成 |
| **P8-7** | 许可证门 | 主仓库不含 AGPL 源码；MEGA 助手为 MIT（`tools/mega-helper/LICENSE` 保留上游版权与来源）；YunX 独立仓库 `Poboking/baka-yunx-bridge`（AGPL-3.0）；伴随进程不随主包分发 | 已完成 |
| **P8-8** | MEGA 助手 `baka-mega-helper` | 已落 `tools/mega-helper/`（纯 Go 标准库，MIT 归属保留）：`hello/list/fetch/cancel`、10 Hz 进度、509→`SOURCE_QUOTA_EXCEEDED`、`#key` 脱敏；真实 MEGA 大文件 `fetch` 434,544,284 字节 MAC 校验通过；签名包安装复用运行时验签并通过真机全链 | 已完成 |
| **P8-9** | EraUma / EraElectron 接入 | `games/erauma.json` + `erauma.rs`（5.1.0 钉版、两套入口、`--user-data-dir` 在 `compiled/` 隔离、关 `update-game`、预建 `game/sav`）+ 7z AES 解压 + 在线 EraUma 3.304 条目（游戏包 + 资源包）+ 官方签名运行时包（内置 Ed25519 公钥，GitHub Release `runtime-era-electron-5.1.0`，安装流水线自动补齐并登记驱动）；真机冒烟 `smoke_real_erauma_install_and_launch` 全绿 | 已完成 |

## 8. 调试（下个会话从这里开始）

**先读这段再动手，别走 `tauri build --debug` 的老路。**

| 回路 | 命令 | 代价 | 什么时候用 |
|---|---|---|---|
| web | `node tools/debug.mjs web` | ~2 s，不碰 Rust | 前端 99% 的验收：布局、文案、交互、状态、日志渲染 |
| serve | `node tools/debug.mjs serve` | Rust 增量编译 | 真 IPC、窗口显示时机、打包产物、宿主命令面 |
| 收尾 | `node tools/debug.mjs stop` | — | 默认连 vite 一起收（`--keep-vite` 才留） |

子命令：`eval "<js>"` / `wait "<js>" --timeout ms` / `click <sel>` / `type "<文本>"` / `key <enter|escape|tab>` / `shot <out.png> [--full]` / `dom [--testid]` / `invoke <命令> [JSON]` / `console` / `nav <url>` / `reload` / `status` / `log [n]`。

- 会话状态在 `.baka-debug/session.json`（`BAKA_DEBUG_SESSION` 可改），日志 `.baka-debug/dev.log`、`.baka-debug/vite.log`，Edge 画像 `.baka-debug/edge`，WebView2 画像 `.baka-debug/wv2`。`.baka-debug/` 已进 `.gitignore`。
- 无头是硬要求：一律 `spawn({ detached: true, windowsHide: true })`，不弹控制台。`detached` 不开会被调用方 shell 收尾连带 kill（现象：exe 在跑、端口没人听、白屏）。
- 就绪判定必须是「HTTP 200 + `index.html` 形状 + `#root` 有子节点」，不是「端口在听」。判据错了后面所有自动化都是白跑。
- `1420` 常被别的项目占用（本仓库 `strictPort`）。`serve` 用 `--vite-port 1421` 并生成 `.baka-debug/tauri.dev.json` 覆盖 `build.devUrl` / `beforeDevCommand` / `devCsp`（CSP 里的 1420 必须同步换，否则 HMR 的 ws 被拦、热更静默失效）。
- 每个调试会话用独立 `cacheDir`（`.baka-debug/vite-cache`，配置由 `tools/debug.mjs` 生成）。共用 `node_modules/.vite` 时，多实例抢 deps 缓存会一起卡死。
- 两个 CDP 客户端坑，改这段代码前先读：① Node 侧 WebSocket 收到的是二进制帧，不转文本时 `JSON.parse` 静默失败、所有请求"超时"；② `Runtime.evaluate` 的 `awaitPromise` 参数在本机 Edge/WebView2 上会挂死，且 `returnByValue` 会把 promise 序列化成 `{}` 判不出 subtype —— 必须"先不带 returnByValue 取 RemoteObject → 判 subtype → `Runtime.awaitPromise`"。
- 假宿主 `src/dev/mock.ts`：覆盖 `instance_list/instance_get/instance_usage/process_list/task_list/log_*/saves_*/content_*/workshop_*/game_define/app_info`；未覆盖的返回 `null` 并 `console.warn`（"哪块界面还依赖宿主"当场暴露）。注入点在 `src/main.tsx` 的 `boot()`，条件 `import.meta.env.DEV && ?mock=1`，生产构建被摇掉（主包 248.37 KB raw 已含此改动）。
