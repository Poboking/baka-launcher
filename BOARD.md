# BOARD.md — Baka Launcher 剩余任务

> 基线：`2026-12-09` 夜间长途轮次。P0–P4 已收口；本表只列未完成项。
> 状态口径：`待设计` / `待认领` / `在办` / `待验收` / `BLOCKED(外部)`。完成后从本表删除，回执写进提交信息。
> 事实来源：`DESIGN.md` §5/§9/§10/§11/§12/§13/§16、`README.md`、当前代码审计。

## 0. 基线

- 已交付：实例宿主、eraTW 探测与启动（`RuntimeDriver` 驱动层）、进程/日志/存档命令、内容包安装与诊断、wiki 目录清单、P0 schema v2、P1 Base/Instance + overlay、P2 manifest v2 + BLAKE3、P3 在线安装、P4 基座切换/事务/存档快照、P6-1/P6-2 运行时驱动、**P6-3 运行时包验签与安装**、**P6-5 ExternalRuntimeDriver**、P7 壳/详情/任务中心、**X-1 定义驱动**、**X-2 真实包 E2E**、**X-4 并发闸**、**X-5 性能基线**、**P5-0 格式冻结**、**P5-1/P5-2/P5-3/P5-4/P5-5/P5-6 创意工坊**、**P7-4 工坊界面**。
- 验证：`cargo test --lib` 155 passed / 8 ignored；`cargo check --all-targets` 零 warning；真实语料冒烟 `smoke_real_eratw_launch`（runtime=emuera）与 `smoke_real_eratw_content_pack`（16120 文件全链路）双绿（上一轮基线，本轮未重跑）。
- 发布：`pnpm tauri build` 出 NSIS `Baka Launcher_0.1.0_x64-setup.exe` 4.48 MiB（工坊签名栈 +0.30 MiB）。
- 冷启动（`tools/coldstart.ps1`，release，到窗口出现）：热 156 / 170 / 171 ms；构建后首次 668 ms（16.7 MB exe 冷页缓存）。
- 命令面：`lib.rs` 与 `COMMAND_NAMES` 双向对齐，69 条。
- 性能：定点事务后装包 32 ms 快照 + 232 ms 应用 + 41 ms 提交（原 155–220 s），卸包 3 s（原 155 s）；建基座顺手落校验缓存，首次快速校验 45 s → 1.1 s；热校验 1.1 s（≤1.5 s 达标）；5000/16000 文件 overlay 物化全 hardlink（`tools/perf.ps1`）；1 万包内存搜索 <50 ms（单测闸）；实例占用只算独占字节，条目 16155 → 41、读数 604 MB → 1.0 MB（原详情形每开一次扫 3–6 s）。
- 当前产品形态：库 / 实例详情（概览·内容包·存档·日志）/ 工坊（源·搜索·安装）/ 任务中心四视图；玩家可见文案 266 条，主包 248.55 KB raw / 78.92 KB gzip（预算 250/90，余量 1.4 KB；详情页三段文案已拆到懒加载 chunk）。

## 1. 在办

| 任务 | 当前判据 / 落点 | 状态 |
|---|---|---|
| **P7-2** | 四区真机逐个点过：装/卸/启停/排序/诊断、改名、校验两颗按钮、清空已结束；宿主链路有真实语料 E2E | 完成 |
| **P7-3** | 任务中心：进度/取消/终态/清空已结束；事件驱动 + 10 Hz 合并 + 聚焦 reconcile；真机验过取消与清空 | 完成 |
| **P7-5** | 存档/日志界面：备份/恢复/导入/导出、会话/分页/导出、从源目录取回存档、游戏自己的日志 | 完成 |
| **P7-6** | 主包 246.30 KB raw / 78.34 KB gzip（预算 250/90）；文案导出 222 条无差异；冷启动热 156–171 ms（预算 400 ms） | 完成 |
| **R-1** | capability 只有 `core:default` + 关闭/最小化/最大化/拖动 四条窗口权限；CSP 显式且 `object-src/base-uri/form-action/frame-ancestors` 全锁 | 完成 |

## 1.1 已知限制（不是待办，是口径）

- 导入本地目录不带存档：`overlay_create_keeps_source_read_only_and_saves_out_of_base` 断言 `!overlay/sav`；要带存档得先改这条口径。
- `shared` 隔离的写入要逐根（`instanceId, rootId`）原生授权，目前没有授权界面，只有 `overlay`/`copy` 能一步到底。
- 工坊安装任务曾在界面长时间显示「排队中」而实际已在跑/已完成；本轮已修 `update_progress` 不同步 `state` 的根因，真机不再复现。
- `duplicate_cancel_discards_copy_and_keeps_base` 在全量并行跑时偶发失败，单跑与紧接的复跑都绿（150/150）；未定位，先记为 flaky，不靠加重试掩盖。
- overlay 里的 `sav/` 在物化时仍是硬链接，靠启动前 `detach_save_roots` 拆开；如果玩家绕过启动器直接双击 overlay 里的 exe，这条保护不生效。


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
| **P6-4** | KoteraDriver | 外部前置 `kotera-host.jar`；按模板拼参；`compiled/kotera/<erbcc版本>/<源树哈希>/`；能力位 `nativeMods/sidecarSaves/displayList`；无宿主时确定不可用，不伪造成功 | `engine/runtime/kotera.rs`、`games/` | `BLOCKED(外部: kotera-host)` |

## 4. P7 前端

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **P7-4** | 工坊界面 | 源列表/添加/移除/同步、搜索、包行（版本·kind·已装·可更新·依赖·冲突）、安装/卸载；空态/无索引/无实例三态分开；真机验证同步后包行渲染 | `src/views/WorkshopView.tsx` | 完成（安装按钮在零实例时禁用） |

## 5. 跨阶段

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **X-6** | 文档与契约漂移清零 | `archive.rs` 头部已清；`DESIGN` 命令条数 / `RuntimeDriver` / `GameDefinition` §11 / §12 并发闸已对齐；**遗留**：日志解码口径（见 X-7） | `DESIGN.md`、`README.md` | 在办 |
| **X-7** | 日志解码口径裁定 | `DESIGN.md` §12 与 `AGENTS.md` §3 要求「Rust 侧解码 + 60 KB 文本页」，实现与既有测试是「base64 原始字节 + TS 解码」。两条口径不能同时成立；改动会触碰既有测试，需先裁定 | `engine/logs.rs`、`engine/tests.rs`、`src/lib/format.ts` | 待设计（需裁定） |

## 6. 发布

| ID | 任务 | 验收判据 | 主要落点 | 状态 |
|---|---|---|---|---|
| **R-2** | 打包、代码签名与更新器 | NSIS 干净机安装/启动/卸载；启动器自身代码签名；更新器公钥固定、拒绝不安全传输；版本/通道明确 | `tauri.conf.json`、CI/打包脚本 | `BLOCKED(外部: 证书/更新密钥)` |
| **R-3** | 发布门 | 已验证：`cargo check --all-targets` 零 warning；`cargo test --lib` 146/8；真实语料双冒烟；`pnpm build` 1.9 s；`pnpm tauri build` 出 NSIS 4.48 MiB；冷启动热 156–171 ms | `README.md`、发布脚本 | 完成（干净机安装留给 R-2） |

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
- 工坊只收游戏内容：PE 家族、脚本宿主、快捷方式、JAR 一律在包闸拒；运行时包只走 `launcher/runtime/*` 的签名链路。
