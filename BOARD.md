# BOARD.md — Baka Launcher 剩余任务

> 基线：`62aa54a`（2026-12-08）。P0–P4 已收口；本表只列未完成项。
> 状态口径：`待设计` / `待认领` / `在办` / `待验收` / `BLOCKED(外部)`。完成后从本表删除，回执写进提交信息。
> 事实来源：`DESIGN.md` §5/§9/§10/§11/§12/§16、`README.md`、当前代码审计。

## 0. 基线

- 已交付：实例宿主、eraTW 探测与启动、进程/日志/存档命令、wiki 目录清单、P0 schema v2、P1 Base/Instance + overlay、P2 manifest v2 + BLAKE3、P3 在线安装、P4 基座切换/事务/存档快照。
- 验证：`cargo test --lib` 100 passed / 6 ignored；`cargo check --all-targets` 与 `cargo clippy --lib` 零 warning。
- 命令面：`lib.rs` 实际注册 43 条，`COMMAND_NAMES` 仍为 37 条，见 `X-3`。
- 当前产品形态：单页实例列表；内容包、存档、日志、工坊、运行时均无完整 UI。

## 1. 在办

| 任务 | 当前判据 / 落点 | 状态 |
|---|---|---|
| 无 | 本表本轮只上报，未认领新任务 | — |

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
| **P6-1** | `RuntimeDriver` / `LaunchSpec` 抽象 | `core` 定义纯数据契约；`process` 只经 driver 组装 program/args/cwd/env；宿主不出现 `if exe` 分支 | `core/runtime.rs`、`engine/process.rs` | 待设计 |
| **P6-2** | EmueraDriver 对齐 | 保持当前 exe/cwd/overlay 行为；预检 exe、`sav/` 可写、config 可读；点击启动应用侧 ≤60 ms；真实语料冒烟通过 | `games/era.rs`、`engine/process.rs` | 待认领 |
| **P6-3** | 运行时注册、签名与安装 | `runtime.json` 含 id/version/kind/入口/参数模板/能力/哈希；Ed25519 校验；`launcher_runtime_*` 列表/探测/安装/移除；缺 JDK 或文件返回 unavailable | 新增 `engine/runtime/{mod,registry,install}.rs`、`host/commands/runtime.rs` | 待认领 |
| **P6-4** | KoteraDriver | 外部前置 `kotera-host.jar`；按模板拼参；`compiled/kotera/<erbcc版本>/<源树哈希>/`；能力位 `nativeMods/sidecarSaves/displayList`；无宿主时确定不可用，不伪造成功 | `engine/runtime/kotera.rs`、`games/` | `BLOCKED(外部: kotera-host)` |
| **P6-5** | ExternalRuntimeDriver | 第三方签名 `runtime.json` 只按模板拼参，不接受任意 shell；来源信任添加一次；注入参数/越界入口拒绝 | `engine/runtime/external.rs` | 待认领 |

## 4. P7 前端

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P7-1** | 应用壳与导航 | 库 / 实例详情 / 工坊 / 任务四个主视图；一个屏幕一个主操作；不堆模态窗；现有单页拆分为路由或视图状态 | `src/App.tsx`、`src/views/**` | 待设计 |
| **P7-2** | 实例详情 | 概览、内容包、存档、日志四区；支持装/卸/启停/排序/诊断；错误一句玩家话 + 一个动作 | `src/views/instance/**` | 待认领 |
| **P7-3** | 任务中心 | 安装、更新、修复、切基座、导入全部有进度/取消/终态；10 Hz 合并；无全局轮询；窗口聚焦 reconcile 一次 | `src/views/tasks/**`、`src/store/tasks.ts` | 待认领 |
| **P7-4** | 工坊界面 | 搜索、筛选、详情、依赖/冲突前置展示、安装/更新；1 万条虚拟列表；空态/失败态可操作 | `src/views/workshop/**` | 待认领（依赖 P5） |
| **P7-5** | 存档与日志界面 | 存档列表/备份/导入/导出/恢复；日志会话/分页/导出；恢复不触碰 overlay；技术详情默认折叠 | `src/views/saves/**`、`src/views/logs/**` | 待认领 |
| **P7-6** | 前端性能、文案与可访问性 | 冷启动到可交互 ≤400 ms（本机 P50）；事件驱动；`pnpm copy:export` 无差异；无硬编码中文；键盘焦点可见 | `src/**`、`src/copy/zh-CN.json` | 待认领 |

## 5. 跨阶段

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **X-1** | `GameDefinition` 与多游戏接入 | 用 `games/<id>.json` 声明 detect/layout/catalog/runtimes/content；eraTW 改为定义驱动；第二个 era 游戏只加定义即可建实例；`baka_era_probe` 的 Tauri 包装移入 `host` | `games/**`、`host/commands/**`、`core/model.rs` | 待设计 |
| **X-2** | 真实 eraTW + Mod 包端到端 | 当前 `eraProfile` 的 `contentRoots` 为空、UI 无包入口；补齐 ERB/CSV 内容根；真实包安装/启用/停用/卸载/启动全通；基座哈希不变；卸载恢复原文件 | `src/App.tsx`、`engine/content/**`、`games/era.rs` | 待认领 |
| **X-3** | 命令面清单同步 | `lib.rs` 43 条与 `COMMAND_NAMES` 37 条对齐；补 `launcher_catalog_install`、`launcher_instance_verify_deep`、`launcher_base_list`、`launcher_base_switch`、`launcher_restore_points`、`launcher_restore_last`；测试双向断言 | `host/commands/mod.rs`、`engine/tests.rs` | 待认领 |
| **X-4** | 任务调度器与并发闸 | 落实 Interactive/UserVisible/Background 三档；网络 4、磁盘写 2、哈希 `cores-1`、解压 1、快照 1；进度 10 Hz；禁止无界 `spawn`；高并发入队有界 | `engine/tasks.rs`、`engine/mod.rs` | 待设计 |
| **X-5** | 性能与真实语料基线 | 当前 commit 复跑清单构建、热校验、overlay 5000/16k、建实例/启动；热校验 ≤1.5 s；记录冷校验与 Defender 读数；冒烟 `BAKA_SMOKE_GAME` 通过；补 `tools/perf.ps1`（当前不存在） | `DESIGN.md` §13、`tools/perf.ps1`、ignored 测试 | 待跑 |
| **X-6** | 文档与契约漂移清零 | `engine/archive.rs` 头部仍提不存在的 `market.rs`；`README`、`DESIGN`、`COMMAND_NAMES` 与实现一致；P5-0 格式结论回写 | `DESIGN.md`、`README.md`、`AGENTS.md` 仅必要处 | 待认领 |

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
