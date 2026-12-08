# BOARD.md — Baka Launcher 剩余任务

> 基线：`2026-12-09` 夜间长途轮次。P0–P4 已收口；本表只列未完成项。
> 状态口径：`待设计` / `待认领` / `在办` / `待验收` / `BLOCKED(外部)`。完成后从本表删除，回执写进提交信息。
> 事实来源：`DESIGN.md` §5/§9/§10/§11/§12/§16、`README.md`、当前代码审计。

## 0. 基线

- 已交付：实例宿主、eraTW 探测与启动（`RuntimeDriver` 驱动层）、进程/日志/存档命令、内容包安装与诊断、wiki 目录清单、P0 schema v2、P1 Base/Instance + overlay、P2 manifest v2 + BLAKE3、P3 在线安装、P4 基座切换/事务/存档快照、P6-1/P6-2 运行时驱动、P7 壳/详情/任务中心。
- 验证：`cargo test --lib` 102 passed / 6 ignored；`cargo check --all-targets` 零 warning；真实语料冒烟 `smoke_real_eratw_launch` 通过（pid 起停 + 142 条事件）。
- 命令面：`lib.rs` 与 `COMMAND_NAMES` 双向对齐，44 条。
- 当前产品形态：库 / 实例详情（概览·内容包·存档·日志）/ 任务中心三视图；工坊视图待 P5。

## 1. 在办

| 任务 | 当前判据 / 落点 | 状态 |
|---|---|---|
| **P7-1** | 壳与导航已落（库/详情/任务 + 视图状态）；工坊视图随 P5 一起进 | 在办（缺工坊） |
| **P7-2** | 四区已落：装/卸/启停/排序/诊断全走宿主命令 | 待验收（需真实内容包） |
| **P7-3** | 任务中心已落：进度/取消/终态；事件驱动 + 聚焦 reconcile | 待验收 |
| **P7-5** | 存档/日志界面已落：备份/恢复/导入/导出、会话/分页/导出 | 待验收 |
| **P7-6** | 主包 242 KB raw / 77 KB gzip（预算 250/90）；文案导出无差异；焦点可见 | 待验收（冷启动未测） |
| **R-1** | CSP 已从 `null` 改为显式策略 + `devCsp`；capability 仍为默认最小集 | 待验收（需真机跑一遍） |

## 2. P5 创意工坊

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P5-0** | 冻结工坊包格式，消除 `DESIGN.md` 与代码的格式漂移 | 明确 `baka.package.json` + `baka.package.sig` 为唯一外部格式；给出与当前 `pack.json` 的兼容/迁移结论；ERB/CSV/资源/erbc 类型白名单与拒绝码写死 | `DESIGN.md` §10.1、`core/model.rs`、`engine/content/model.rs` | 待设计（P5 阻塞） |
| **P5-1** | Ed25519 + JCS 签名验证与包闸 | 签名覆盖 JCS 规范化清单；篡改一字节拒绝；未知公钥不静默安装；包内 exe/dll/符号链接/`..` 全拒；单测覆盖 | 新增 `engine/workshop/verify.rs`；复用 `engine/archive.rs` | 待认领 |
| **P5-2** | `WorkshopSource` 与签名索引快照 | HTTPS / Git / 本地目录三实现；源公钥添加一次；索引签名校验；源删除可重建；不逐包弹信任框 | 新增 `engine/workshop/source.rs`、`index.rs` | 待认领 |
| **P5-3** | SQLite FTS5 本地索引 | `sources/packages/versions/deps/conflicts/versions_fts` 可重建；懒打开，启动不加载；1 万包搜索 P95 ≤10 ms | 新增 `engine/workshop/db.rs`；依赖选型先报包体/启动影响 | 待认领 |
| **P5-4** | 依赖、冲突、加载顺序与 `content.lock.json` | semver 范围解析；缺依赖/环/冲突/版本不满足在安装前拒绝；锁文件原子写；同一配置可复现 | `core/model.rs::ContentLock`、`engine/content/plan.rs`、resolver | 待认领 |
| **P5-5** | 工坊安装/更新/卸载接入实例 | 解析→签名→锁文件→重建 overlay；更新只写差异；`saves/` 零触碰；用户手改文件记冲突不覆盖；卸载按锁文件重算 | `engine/content/apply.rs`、`manage.rs`、`install.rs` | 待认领 |
| **P5-6** | 工坊命令面 | `launcher_workshop_*`：源列表/添加/删除、搜索、详情、安装、更新；只认 ID，不接受任意落点；长任务返回 `TaskDto` | `host/commands/workshop.rs`、`lib.rs` | 待认领 |

## 3. P6 运行时

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P6-3** | 运行时注册、签名与安装 | `runtime.json` 含 id/version/kind/入口/参数模板/能力/哈希；Ed25519 校验；`launcher_runtime_*` 列表/探测/安装/移除；缺 JDK 或文件返回 unavailable | 新增 `engine/runtime/{registry,install}.rs`、`host/commands/runtime.rs` | 待认领 |
| **P6-4** | KoteraDriver | 外部前置 `kotera-host.jar`；按模板拼参；`compiled/kotera/<erbcc版本>/<源树哈希>/`；能力位 `nativeMods/sidecarSaves/displayList`；无宿主时确定不可用，不伪造成功 | `engine/runtime/kotera.rs`、`games/` | `BLOCKED(外部: kotera-host)` |
| **P6-5** | ExternalRuntimeDriver | 第三方签名 `runtime.json` 只按模板拼参，不接受任意 shell；来源信任添加一次；注入参数/越界入口拒绝 | `engine/runtime/external.rs` | 待认领 |

## 4. P7 前端

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P7-4** | 工坊界面 | 搜索、筛选、详情、依赖/冲突前置展示、安装/更新；1 万条虚拟列表；空态/失败态可操作 | `src/views/workshop/**` | 待认领（依赖 P5） |

## 5. 跨阶段

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **X-1** | `GameDefinition` 与多游戏接入 | 用 `games/<id>.json` 声明 detect/layout/catalog/runtimes/content；eraTW 改为定义驱动；第二个 era 游戏只加定义即可建实例。（`baka_era_probe` 的 Tauri 包装已移入 `host::commands::launcher_game_probe`） | `games/**`、`host/commands/**`、`core/model.rs` | 待设计 |
| **X-2** | 真实 eraTW + Mod 包端到端 | `eraProfile` 已补 ERB/CSV 内容根、UI 已有装/卸入口；仍缺真实包端到端（安装→启用→停用→卸载→启动，基座哈希不变） | `src/lib/era.ts`、`engine/content/**` | 待验收（需真实包） |
| **X-4** | 任务调度器与并发闸 | 落实 Interactive/UserVisible/Background 三档；网络 4、磁盘写 2、哈希 `cores-1`、解压 1、快照 1；进度 10 Hz；禁止无界 `spawn`；高并发入队有界 | `engine/tasks.rs`、`engine/mod.rs` | 待设计 |
| **X-5** | 性能与真实语料基线 | 当前 commit 复跑清单构建、热校验、overlay 5000/16k、建实例/启动；热校验 ≤1.5 s；记录冷校验与 Defender 读数；补 `tools/perf.ps1`（当前不存在） | `DESIGN.md` §13、`tools/perf.ps1`、ignored 测试 | 待跑 |
| **X-6** | 文档与契约漂移清零 | `archive.rs` 头部已清；`DESIGN` 命令条数/`RuntimeDriver` 已对齐；**遗留**：日志解码口径（见 X-7） | `DESIGN.md`、`README.md` | 在办 |
| **X-7** | 日志解码口径裁定 | `DESIGN.md` §12 与 `AGENTS.md` §3 要求「Rust 侧解码 + 60 KB 文本页」，实现与既有测试是「base64 原始字节 + TS 解码」。两条口径不能同时成立；改动会触碰既有测试，需先裁定 | `engine/logs.rs`、`engine/tests.rs`、`src/lib/format.ts` | 待设计（需裁定） |

## 6. 发布

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **R-1** | Tauri 安全配置收紧 | `csp` 从 `null` 改为显式策略；capability 最小权限；远程 URL 不允许；`localhost` 开发下事件监听正常 | `tauri.conf.json`、`capabilities/default.json` | 待认领 |
| **R-2** | 打包、代码签名与更新器 | NSIS 干净机安装/启动/卸载；启动器自身代码签名；更新器公钥固定、拒绝不安全传输；版本/通道明确 | `tauri.conf.json`、CI/打包脚本 | `BLOCKED(外部: 证书/更新密钥)` |
| **R-3** | 发布门 | 干净 Windows 10/11 跑 `pnpm build`、`cargo test --lib`、`pnpm tauri build`、真实语料冒烟、人工验收点；产物可安装 | `README.md`、发布脚本 | 待认领 |

## 7. 已裁定，不再作为任务

- 不做 OS 容器、VHDX、Windows Sandbox、ProjFS 作为运行前提。
- 不做每实例全量复制；仅跨卷硬链接失败时回退复制。
- 不做启动全量扫盘/全量校验；热校验信任 `size + mtime`，深度校验才全量读盘。
- 不做并行解压；不做无签名工坊直装；不在启动器里重写 ERB 解释器。
- 300 ms 同步建实例不是目标；命令立即返回 `TaskDto`，物化在后台任务。
- 1.5 s 是热校验目标，不是冷校验目标；冷校验受 Defender 与 16k 文件打开成本约束。
