# Baka Launcher · 施工设计 v2.0

> 2026-12-07 · 取代 v1.1；本文件是施工唯一依据，旧版 §7 workspace 拆分、Node 26/Vite 8 基线不再执行。
> 一句话：**把 wiki 的链接变成可启动、可校验、可回滚的本地实例；首发 eraTW，接口按工坊、多游戏、Kotera 的最终形态定死。**

---

## 0. 阶段与原则

首发只交付 `eraTW + Emuera + 官方 wiki 索引`。但以下四件事从第一天就按最终形态建模，后期只加适配器：

1. 创意工坊（内容包、依赖、签名、索引）。
2. 更多 era 游戏（GameDefinition 数据驱动）。
3. 向原版 eraTW 注入 Mod（分层 overlay + 事务回滚）。
4. Kotera 或其他 era 运行时（RuntimeDriver 注册表）。

原则：**接口与数据模型一次定死，实现分阶段；不为未验证的规模写代码，但不再改边界。** 每个持久化对象带 `schemaVersion`，迁移代码与字段同时落地。

---

## 1. 产品边界

| 做 | 不做 |
|---|---|
| 索引公开 release 链接，安装到本地 | 托管、镜像、二次分发游戏本体 |
| Base / Instance 分层隔离与回滚 | OS 级容器、VHDX、Hyper-V 沙箱 |
| 启动、进程树、日志、可玩判据 | 账号体系、社区动态、内嵌浏览器 |
| 官方索引 + 签名内容包 | 无签名包静默直装 |
| 存档时间线与游戏文件回滚 | 把回滚存档和回滚游戏文件混成一个动作 |
| 多运行时：Emuera / Kotera / 第三方 | 在启动器里重写 ERB 解释器 |

产品铁律：自动化必须能证明自己修好了；证明不了，就给一条确定指引。玩家不承担信任裁决，凡是启动器能兜底的都不弹窗。

---

## 2. 核心决策

| 决策 | 选择 | 理由 |
|---|---|---|
| 壳 | Tauri 2 + React 19 | 迭代速度；性能靠预算与事件驱动，不靠换原生 |
| Rust 结构 | 单 crate，`core/engine/host/platform` 目录边界 | 编译快；不为好看拆 workspace |
| 实例模型 | `BaseInstall`（只读）+ `Instance`（可启动配置） | 支持多 Mod 配置、回滚、工坊，不改 UI 路由 |
| 隔离 | 目录级分层，硬链接优先 | 主流启动器做法；OS 容器成本高一个数量级 |
| 内部哈希 | BLAKE3 | 大目录树快一个量级 |
| 外部校验 | SHA-1（wiki 提供时） | 只用于下载包来源核对 |
| 清单 | `postcard` 二进制 | 万级文件毫秒解析 |
| 工坊索引 | 签名 JSON 快照 + 内存表 | 万级条目全扫亚毫秒；缓存可删可重建，不背 DB 生命周期 |
| 包签名 | Ed25519 + JCS 规范化 JSON | 来源认证不能后补 |
| 运行时 | RuntimeDriver + `runtime.json` | Emuera 只是其中一种 |
| Kotera | JDK 17 `jlink` + `kotera-host.jar` | 玩家不装 Java；erbc 预编译 mmap |
| 下载 | reqwest + rustls；单流优先，Range 自适应 | 不为了并行而并行 |
| 网盘来源 | 免登录解析 Rust 原生；登录型外接 YunX 伴随进程（AGPL，独立仓库） | 免登录不背 JRE；登录型不重复造逆向；主仓库保持 GPL-3.0 |
| 观测 | `BAKA_PERF` 启动分段 + 既有 `blog!` 通道（无 tracing 依赖） | 每阶段有数，性能不回退靠读数 |

---

## 3. 领域模型与不变量

```
GameDefinition 1 ── n BaseInstall
BaseInstall    1 ── n Instance
Instance       1 ── 1 RuntimeRef
Instance       1 ── 1 ContentLock
Instance       1 ── n Session
Instance       1 ── n Snapshot
Instance       1 ── n Transaction
```

- `GameDefinition`：游戏事实（探测、布局、目录源、兼容运行时），数据驱动。
- `BaseInstall`：不可变游戏文件 + 清单 + 身份；来源可以是托管安装或外部导入。
- `Instance`：玩家看到的“实例”，实际是**可启动配置**；持有 `baseId`、overlay、saves、runtime、content lock。
- `Session`：一次进程运行。
- `Snapshot`：存档快照。
- `Transaction`：overlay 变更事务，用于回滚。

不变量（测试钉住）：

1. `baseId` 的内容不可变；任何写操作只能落 `overlay/`、`saves/`、`compiled/`、`logs/`。
2. 覆盖基座硬链接前必须先 unlink，再写新文件；禁止在硬链接上原地写。
3. 回滚游戏文件不得触碰 `saves/`；回滚存档不得触碰 `overlay/`。
4. 每条自动修复必须声明 `requires`、`reversible`、验证方式；验证失败自动回滚。
5. 每个持久化 JSON 必带 `schemaVersion`，迁移幂等。
6. 命令面不接受任意目标路径；写域外只走原生对话框 + 同命令写盘。

---

## 4. 存储布局与 schema

```
data/
  games/<gameId>/<baseId>/
    base.json
    manifest.bin
    files/...
  instances/<instanceId>/
    instance.json
    content.lock.json
    overlay/                 # 实际运行根
    saves/
    compiled/<runtimeId>/<compiler>/<sourceHash>/
    launch.json
    logs/
    snapshots/
    transactions/<txn>/      # journal.json + instance.json + snapshot/{overlay,content,game}
  packages/<blake3>.zip
  workshop/index.db
  runtimes/<runtimeId>/<version>/
  catalog/
  tmp/
```

两棵根：配置根 `%APPDATA%\<bundle>\launcher\` 只放 `storage.json`、`window.json` 这类 KB 级状态；上面的 `data/` 是数据根。首次启动选系统盘之外剩余空间最大的固定盘下的 `BakaLauncher`，不把实例写进 Roaming；旧布局原地采纳，由玩家显式迁移（`storage-migration.json` 台账，失败可回滚）。`storage.json` 损坏时 fail-closed，不静默退回系统盘。迁移是后台任务（10 Hz 进度、不可取消、成功后重启），库页盘点 15 s 缓存并在清理/迁移后立即失效。WebView2 的 profile/cache 也按数据根落在 `webview/`，不再写 `%LOCALAPPDATA%`；旧缓存目录启动时清掉。

`instance.json`（schemaVersion=2）：

```json
{
  "schemaVersion": 2,
  "id": "inst_xxx",
  "baseId": "base_xxx",
  "name": "eraTW",
  "runtime": { "id": "emuera", "version": "lazyloading-v3", "channel": "bundled" },
  "overlayMode": "hardlink",
  "savePolicy": "overlay",
  "content": { "packages": [], "loadOrder": [] },
  "executable": {
    "relativePath": "Emuera_LazyLoadingV3.0_x64.exe",
    "args": [], "env": {}, "windowMode": "auto"
  },
  "createdAt": "...",
  "updatedAt": "..."
}
```

`base.json`：

```json
{
  "schemaVersion": 2,
  "id": "base_xxx",
  "gameId": "eratw",
  "version": "4.980-260326",
  "root": "games/eratw/base_xxx/files",
  "identity": "blake3:...",
  "source": { "kind": "wiki", "url": "..." },
  "createdAt": "..."
}
```

`manifest.bin` 用 postcard 编码，逻辑结构：

```json
{
  "schema": 2,
  "algo": "blake3",
  "tree": "...",
  "files": [{ "path": "ERB/foo.ERB", "size": 1234, "hash": "..." }]
}
```

`content.lock.json`：`packages[{id,version,hash}] + loadOrder + resolvedAt`，保证同一配置可复现。

---

## 5. 分层与模块

```
src-tauri/src/
  core/        # 纯领域：model、manifest、hash、catalog 解析、schema、迁移
  engine/      # I/O：下载、安装、overlay、启动、校验、快照、任务
    fetch/     # 传输门面：File → download.rs（HTTP）；Repo → gix（git）；上层不再认识传输细节
    content/   # 内容包：model / state / plan / apply / manage
    workshop/  # 工坊：源 / 索引验签 / 解析 / 安装 / 更新检查（运输走 engine::fetch）
  host/        # Tauri commands、state、events，只做适配
    commands/  # catalog / instance / process / content / saves
  platform/    # Job Object、长路径、卷检测、硬链接、窗口探测
  games/       # 内置 GameDefinition 与可选 adapter
```

依赖只允许 `UI → host → engine → core`；`core` 不 import `tauri`、`rfd`、`windows-sys`。`engine` 不持有 `AppHandle`，事件经 `EmitFn` 回调由 `host` 注入；Tauri 异步运行时仅作为调度器留在 `tasks`。命令名与 IPC 形状保持稳定，当前 69 条。

命令面新增但保持粒度：

- `launcher_base_*`：导入、版本列表、删除。
- `launcher_instance_*`：保持现有 36 条语义，新增 `baseId`。
- `launcher_content_*`：包安装、卸载、诊断。
- `launcher_workshop_*`：源、索引、搜索、包详情。
- `launcher_runtime_*`：探测、准备、版本。
- `launcher_catalog_*`：已有。

---

## 6. 身份、清单与哈希

- 外部下载包：SHA-1 校验（wiki 有则校验）；无 SHA-1 时记录来源但不承诺。
- 内部身份：BLAKE3 逐文件 + 排序路径树哈希。
- 安装时边解压边算哈希，写完即入清单；不为建清单二次读盘。
- 导入目录：哈希走 8 线程池，目录枚举与硬链接走 24 线程批量池；进度事件 10 Hz；中断保留已完成分片。
- 启动只校验 exe：先比 `size + mtime`，变了才重算 4 MB 哈希；不扫全树。
- 完整校验惰性：用户手动、崩溃后、或距上次 >7 天的空闲低优先级扫描。
- 校验两段式：先比 `size`，再对 `size + mtime` 变了的文件读哈希；未变文件直接复用通过记录。
- 校验热缓存落 `launcher/cache/verify-cache/{gameId}/{baseId}.bin`，清单 identity 变化即整份作废；不写基座目录。
- **快速校验不抗篡改**：同尺寸且刻意保留 mtime 的原地改写会命中缓存。需要强保证时走深度校验（全量 BLAKE3，约 16 s/603 MB/16k 文件，Defender 开启），不能把快速校验说成完整校验。
- 用户手改文件（当前哈希 ≠ 清单哈希）不覆盖，记 Finding。
- **清单来源**（2026-12-15）：era 宇宙 wiki 三个世界观分页 + gitgud 主群组与三个补充群组（按"根层有引擎"筛）+ GitHub 整合仓（`GITHUB_GAMES`，判据同为"根层有引擎 + ERB/CSV 齐全"，不看仓库描述）。分支名非 ASCII 时 codeload 地址做百分号编码，`version` 仍显示可读原文。
- **条目健康标签**（2026-12-15）：`flags: ["dead"]`，判据只有一条确定的——下载返回 404/410（`LAUNCHER_SOURCE_GONE`）。台账落 `launcher/catalog/dead.json`（`entryId → { reason, at }`），装载时叠加到清单上而不是写进缓存：清单缓存会被整页替换，失效是玩家侧观测到的事实，刷新不该抹掉它。界面据此封死「开始安装」并给一句原因；断网/限流/超时**不**记账，一次抖动不该永久污名化一个条目。
- **清单快照与内置种子**（2026-12-18）：上游抓取移到 `catalog-snapshot` 定时任务，产物发布到 R2 `catalog/`（`latest.json` 指针 + `v1/snapshots/` 不可变快照 + `catalog.v1.json` 直读回退），`latest.json` 最后推、内容 `contentHash` 未变则跳过整轮上传。客户端 `load_for_ui` 复用口上模式：新鲜缓存 → 过期缓存先回旧表 → 无缓存用 `src-tauri/data/catalog-seed.v1.json` 兜底，后台按指针 sha256 比对、未变则只刷新 `cachedAt`；返回视图带 `origin`（bundled/cache/remote）与 `stale`，`baka:catalog` 驱动界面静默换表。操作面 `page()` 在无缓存时同样回退种子；开发版仍现场取 HEAD。

---

## 7. 安装流水线

```
resolve → fetch → verify → stage(extract) → flatten → probe → manifest → commit
```

- 全程写 `launcher/install/<taskId>/`，与最终目录同卷；基座提交后由 overlay 任务整个删除。
- 下载：**按源能力自适应分段**，段数 = 总长 / 2 MiB（夹在 1..=6），≥4 MiB 才拆；段各自落 `<name>.part.s<i>`，拼装后才叫 `.part`。
  依据（2026-12-15 实测，大陆直连）：`cdn.erag.eu.org` 91.7 MB 单流 134 KB/s；`gitgud.io` 的 `eratw-sub-modding` 归档 94 MB 单流 79 KB/s，1/2/4/6 条连接 **79/151/346/434 KB/s**，近乎线性——瓶颈在**每条连接**上，段小一点就能多开一条。同站 `eratohoK` 归档 89 MB 单流却有 8 MB/s（生成链路快，且不认 Range），所以段数与收益只能按响应现场判断，不能按域名预设。
  只在源声明 `Accept-Ranges: bytes` 或已拿到 206 时拆段；源忽略 Range（`codeload.github.com` 是 chunked 且不认 Range、`gitgud` 部分归档同样回 200）退回单流，并把这件事记进 `.part.json`，之后不再试探。
- 断点：`.part.json`（schema 2：ETag/Last-Modified/总长/段表）；**每段落盘长度就是该段的真实进度**，不预分配、不写空洞——进程被杀只会少算、不会多算。源变化或 206 起点不符则从头重下；拼装前逐段核对长度，长度不符直接失败，不拼一个"差不多"的包。
- 超时口径：只约束建连（15 s）与两次读之间的停顿（45 s），**不设整请求总时限**——91.7 MB 在 134 KB/s 下要 11 分钟，总时限一到就会把一个正在推进的下载掐掉。
- 解压：游戏发行包普遍带 `dir/` 条目，由安装器自己的逃逸闸 + 条目数/深度/解压字节硬上限解包；内容包仍走 `archive_guard` 的严格文件条目契约。
- 剥单层包装；剔 `__MACOSX`、`.DS_Store`；根层与一层包装内探测 `Emuera*.exe`，优先 x64 / LazyLoading。
- 崩溃恢复：启动 GC 清理 `install/`、`files.staging`、`.overlay.staging` 中超过 24h 的暂存（`gc.rs`），不弹窗。
- 失败：不产生半个实例；取消清理暂存，下载/校验失败保留暂存供续传与诊断（`.bad` 隔离）。

### 7.1 安装渠道（稳定版 / 开发版）

条目可以带一条 **开发通道**（`CatalogEntry.dev`）：仓库 + 开发分支 + 清单刷新时看到的 HEAD。
**只有真的另开了一条开发分支的仓才登记**（今天是蛇版 `eratw-sub-modding` 的 `develop`）；
已经按分支 HEAD 出包的条目不给这个开关——那会是一个点了没区别的假选择。

- `channel = dev` 时，`resolve_channel` **在装的那一刻**重取开发分支 HEAD，把代码包钉到那颗 commit。
  清单有 6 小时 TTL，而开发分支按天在动；沿用清单里的旧 commit 等于让玩家「抢先体验」到早上的版本。
- 只重钉**代码包**（`parts` 里 `into` 为空的那一件）。素材按代码分支的 `resources.lock`
  钉 `repo + commit`：清单刷新读 `main` 的锁，`channel = dev` 装配时现场读 `develop` 的锁，
  只替换 `into == "resources"` 的全量素材包；轻量 BGI 仓不在锁里，不重钉。锁读不到或格式
  不合法时沿用清单里已钉好的素材版本并记日志，绝不按已删分支拼地址；清单刷新时锁也读不到
  才退回 `resources-clean` 分支 HEAD。
- 取不到 HEAD：退回清单里记着的那颗 commit（它一定存在）；连那颗都没有就报错，**绝不静默装成稳定版**。
- 渠道与 commit 落两处：`origin.json.channel`（决定「检查更新」比哪条分支）、`base.json.source.{channel,sha}`
  （决定「切换版本」里能不能认出抢先体验版）。开发版实例的更新判定比**开发分支 HEAD**，不比稳定包指纹。
- 隔离与回滚沿用 §8：开发版是一个独立基座，切回稳定版就是一次普通的基座切换，`saves/` 不动。

### 7.2 仓库更新汇报

把上游提交历史整理成玩家能读的一页（`engine::changelog`）。每个仓的日志写法不同，所以**来源逐仓登记**：

- `SOURCES` 是唯一入口（今天只有蛇版两个变体 → `develop`）；没登记的条目没有汇报入口，不给空页。
- 取 GitLab commit 列表（40 条），按 Conventional Commits 类型分组：新增 / 修复 / 调整 / 其他；
  `docs/chore/build/test` 折成一行计数，不占列表。
- 缓存只缓存**分支快照**（15 分钟），「已装 commit」不落缓存：它因人而异。
- 「落后几条」只在同渠道内算：开发版比提交序；发布版钉的是 `main`，跨分支报数字就是在编数，
  界面改成「下面是开发分支上比它更新的改动」。
- 每个 failure 都是可处置的：面板内一句人话 + 一个「重新拉取」，不占用全局错误面。
- 面板口径（2026-12-15 打磨）：首屏给骨架而不是一行"正在读取"；重拉时**保留上一页**、只在工具条上说"正在更新"（把已有内容清空等于让玩家以为刚才看的丢了）；落后数 >0 时默认只看"新增段"，全部提交要自己点开——40 条里 38 条是旧的，一起铺出来就是把 2 条真信息埋掉；分组标题滚动时贴顶；每条可点开上游提交页。

---

## 8. 实例隔离与回滚（逻辑容器，不做 OS 容器）

### 8.1 分层

- `BaseInstall`：只读，版本化。
- `Instance.overlay/`：完整运行根；基座文件硬链接进来，Mod 覆盖与用户改动只在这里。
- `Instance.saves/`：独立存档。
- `compiled/`：Kotera erbc 缓存；`logs/`、`snapshots/`、`transactions/`。

Emuera 的 `emuera.config` 只认 exe 同目录，所以隔离必须是完整根目录，不能只重定向 `sav/`。

### 8.2 overlay 物化

1. 新建空 `overlay.staging/`。
2. 基座每个文件 `CreateHardLinkW`；跨卷失败回退 `CopyFileEx`。
3. 按 `content.lock.json` 加载顺序覆盖：目标存在且是硬链接 → 先 unlink，再写包内文件。
4. 写 lockfile，`overlay.staging` 原子换成 `overlay/`。
5. 存档根不参与内容替换；`savePolicy=overlay` 时切基座会把旧根里的存档目录原样搬进新暂存，再换根。
6. 从本地目录导入默认带源目录的 `sav/`（`includeSaves`，缺省 true）：**复制**进 `overlay/sav/`，绝不硬链接——`sav/` 是 Emuera 唯一原地覆盖写的目录（§1.4）。基座始终不含存档；工坊安装不采纳包内存档。
7. 本地目录导入基座时的源树排除是**刻意口径**（`base::skipped_relative`）：任意深度的 `logs/tmp/staging/backups/.git/.svn` 目录段、任意 `.log` 文件、符号链接/设备文件不进不可变基座；存档根由 `skip_roots` 排除后经第 6 条复制回 overlay。被排除的都是运行时产物，游戏在可写 overlay 中重建（如 Emuera 的 `emuera.log`）；若游戏把必需数据放进 `.log` 或上述目录名，需在游戏适配器侧显式处理，不放宽全局规则。

建实例 IPC 目标 ≤300 ms：命令只落 `state=preparing` 并返回任务，基座导入与硬链接在后台任务完成。后台物化同卷 16k 文件约 6–7 s（24 线程，Defender 开启）；跨卷按数据量回退复制。启动不复制。

### 8.3 回滚

- **基座版本**：更新生成新 `baseId`，旧基座保留最近 3 份；实例切 `baseId` 即回滚版本。
- **overlay 事务**：装/卸 Mod、切基座前建 `transactions/<txn>/`，备份将被覆盖的文件；失败原子恢复。
- **存档快照**：启动前快照 `sav/` + `emuera.config`；恢复该备份时同步回退配置；失败只警告，不阻断启动。
- **保留**：最近 3 基座、10 次事务、10 份存档快照 + 每日 7 份。
- UI 两个动作分开：“切换版本”“恢复上次正常状态”；不出现 overlay/事务等词。

实现口径（P4）：

- 事务快照用**硬链接写时复制**，不复制 600 MB 游戏根：`transactions/<txn>/snapshot/{overlay,content,game}/`；跨卷才回退复制。
- 快照**排除存档根**。恢复前先把当前存档挪到 `transactions/<txn>/save-keep/`，恢复完再放回；回滚内容不覆盖玩家存档。
- 基座切换先建 `.overlay.staging`，重放已启用的内容包，再把旧 overlay 的存档根搬进 staging，最后原子换根；任一环节失败回到旧 overlay。
- “恢复上次正常状态”是一叠恢复点：每次恢复把该事务标成 `restored`，再点一次继续退到更早一个恢复点。
- `transactions/<txn>/state=active|restoring` 在启动时收口；收不干净只记日志，不阻断启动。

### 8.4 不做的隔离

| 方案 | 成本 | 结论 |
|---|---|---|
| OS 容器 / Windows Sandbox | 秒级启动、数百 MB–数 GB、常需管理员/Hyper-V | 不做 |
| 每实例 VHDX | 挂载/驱动/权限，杀软兼容差 | 不做 |
| ProjFS 虚拟覆盖 | 需启用 Windows 可选组件，实现复杂 | 未来评估，不进首发 |
| 每实例完整复制 | 91 MB/实例，可接受但浪费 | 仅跨卷回退时使用 |

---

## 9. 启动与运行时

```rust
struct RuntimeRef { id: String, version: String, channel: String } // core::model

trait RuntimeDriver {                       // core::runtime，纯数据契约
    fn id(&self) -> &str;                   // 第三方运行时带自己的 id，不能是 &'static
    fn capabilities(&self) -> RuntimeCapabilities;
    fn probe(&self, ctx: &PrepareContext) -> Vec<ProbeIssue>;
    fn prepare(&self, ctx: &PrepareContext) -> Result<LaunchSpec, PrepareError>;
}
```

`LaunchSpec` 是纯数据：program、args、cwd、env、窗口模式、Job Object 策略。宿主不认识具体游戏。

**起进程不在驱动里**：挂起创建、Job Object、恢复线程都是平台事实，归 `engine::process`；驱动只回答"跑什么"。
注册表在 `engine::runtime`（id → 驱动），由组合根 `lib.rs → games::register_drivers()` 登记；`engine` 不 import `games`。
未声明运行时的实例走直启驱动（`DirectExecutableDriver`，cwd = 运行根）；声明了但注册表没有该 id ⇒ `LAUNCHER_RUNTIME_MISSING`，不猜不降级。

### 9.1 EmueraDriver

- exe 来自 `instance.executable.relativePath`，cwd = `overlay/`。
- 预检：exe 存在、`sav/` 可写、config 可读。
- 不扫全树、不联网；点击启动应用侧 ≤60 ms。
- 可玩判据：进程存活 ≥8 s + 可见窗口 + 日志无致命模式 + 存档可写。

### 9.2 KoteraDriver

Kotera 是纯 JVM 的 `core-vm + render + mod-api`，需要 JDK 17+；ERB 构建期编译成 `.erbc`，运行时 mmap 零解析。当前仓库的成品壳是 Android 的 eratw-pocket，**桌面宿主 `kotera-host` 是外部前置**。

- 运行时分发：`jlink` 裁剪 JRE + `kotera-host.jar`，按平台签名、哈希固定。
- 启动参数模板：

```text
java -jar kotera-host.jar --game <baseRoot> --profile <overlay> \
  --mods <content.lock.json> --erbc-cache <compiledDir> --window
```

- 编译缓存：`compiled/kotera/<erbcc版本>/<源树哈希>/`；装包/更新时后台编译，启动只 mmap。
- 能力位：`nativeMods`、`sidecarSaves`、`displayList`。
- 备选模式 `KoteraDisplayList`：headless 引擎输出 `RT2SCREENS/1`，启动器 WebView 渲染；接口先留，不进首发。

### 9.3 ExternalRuntimeDriver

第三方运行时提供签名的 `runtime.json`：id、版本、kind、入口、参数模板、能力、哈希。启动器只按模板拼参数，不接受任意 shell；未签名运行时必须由玩家添加一次来源信任。

```jsonc
// ZIP 根：runtime.json + runtime.sig（Ed25519 十六进制签名）+ files[].path 列出的载荷
{
  "schemaVersion": 1, "id": "kotera", "version": "0.4.2", "kind": "jar", // jar | exe
  "entry": "kotera-host.jar",
  "args": ["-jar", "{entry}", "--game", "{gameRoot}", "--runtime", "{runtimeDir}"],
  "capabilities": { "nativeMods": true, "sidecarSaves": true, "displayList": true },
  "files": [{ "path": "kotera-host.jar", "sha256": "…64 hex…", "size": 3145728 }],
  "requires": { "jdk": "17" }
}
```

**签名覆盖 `runtime.json` 的字节原样**，不做 JCS 规范化：跨语言 canonicalization 是 bug 温床，而 `files[].sha256` 已经把包内每个字节锁死，清单本身再规范化属于重复保险。改一个空格即验签失败。

| 约束 | 值 / 行为 |
|---|---|
| 占位符 | 只有 `{entry}` `{gameRoot}` `{runtimeDir}` `{instanceId}`；清单里出现其它占位符，安装期即拒 |
| 路径 | `files[].path` 必须相对、无 `..`、无重复；`entry` 必须在这份 files 里 |
| 限额 | ≤4096 条目、单文件 ≤256 MB、解压总量 ≤512 MB（`LAUNCHER_ARCHIVE_LIMIT`） |
| 落点 | `launcher/runtime/<id>/<version>/`（含 `runtime.json`/`runtime.sig`/`install.json`）；公钥表 `launcher/runtime/trust.json` |
| 原子性 | 先写 `.staging-<id>-<version>` 再整目录 rename；失败清暂存；同版本重装等价探测，不产生第二份 |
| 运行 | `program` = 运行时目录 + `entry`（逃逸即拒），`cwd` 恒为游戏根，`kill_tree_on_close`，不经过 shell |
| JDK | 只看 `JAVA_HOME/bin/java.exe` 与 PATH，**不 spawn**；`kind=jar` 且缺 java ⇒ `runtime-jdk-missing` 不可用 |
| 命令 | `launcher_runtime_list` / `_probe` / `_install` / `_remove` / `_keys` / `_add_key`；全走 `block()` |
| 错误码 | 不新增：`LAUNCHER_TRUST_REQUIRED`（无公钥/验签失败）、`LAUNCHER_ARCHIVE_INVALID`、`LAUNCHER_ARCHIVE_LIMIT`、`LAUNCHER_PATH_ESCAPE`、`LAUNCHER_SCHEMA_UNSUPPORTED`、`LAUNCHER_RUNTIME_MISSING` |

`lib.rs` 在 `recover_interrupted` 之后调 `package::register_installed(&host.layout)`：能读到清单的安装才登记进注册表，坏安装跳过并留一行日志，不阻断启动。

---

## 10. 内容与创意工坊

### 10.1 包格式

ZIP + 根 `baka.package.json` + `baka.package.sig`（Ed25519，签名覆盖 JCS 规范化 JSON）：

```json
{
  "schema": 1,
  "id": "author.package",
  "version": "1.2.0",
  "game": { "id": "eratw", "range": ">=4.980" },
  "runtime": { "kinds": ["emuera", "kotera"], "range": ">=0.4" },
  "dependencies": [{ "id": "author.base", "range": "^1.0" }],
  "conflicts": ["author.old"],
  "loadOrder": 100,
  "files": [{ "path": "ERB/foo.ERB", "size": 1234, "hash": "..." }],
  "kotera": { "patch": "patch/foo.erbc", "modId": "foo" }
}
```

- 仅允许声明过的内容类型：ERB、CSV、资源、erbc 补丁；拒绝 exe/dll。
- 路径必须相对、无 `..`、无符号链接；沿用 `engine::archive` 闸门。
- 依赖用 semver；冲突在安装前解析，不把问题留到启动。

**P5-0 冻结：两种清单，各自权威**

| 清单 | 位置 | 权威范围 |
|---|---|---|
| `baka.package.json` + `baka.package.sig` | 发行包（工坊分发、站外分享）ZIP 根 | **对外契约**，字段与上面示例一致；`files[].path` 是相对游戏根的路径（含 `ERB/` 前缀） |
| `pack.json` | 安装暂存（`engine/content/model.rs`，`schemaVersion: 1`） | **宿主内部**，`files[]` 用 `rootId + path` 指向实例已声明的内容根；随宿主演进，不承诺对外稳定 |

- 迁移结论（已落地）：预检阶段按序找 `pack.json` / `baka.package.json`（两个都在 ⇒ 拒，不猜）；外部清单在暂存里**字节原样**落成内部 `pack.json`，`apply` 之后整条链路只认识一个名字。`baka.package.sig` 不进落盘面，也不算"多余条目"。
- 拒绝码沿用既有契约（不新增）：`LAUNCHER_TRUST_REQUIRED`（无签名/验签失败/未知公钥）、`LAUNCHER_ARCHIVE_INVALID`（清单病态、哈希不符、载荷类型违规）、`LAUNCHER_ARCHIVE_LIMIT`、`LAUNCHER_PATH_ESCAPE`、`LAUNCHER_PLUGIN_DEPENDENCY`（缺依赖/版本不满足/冲突）。
- 载荷类型闸（`engine/workshop/verify.rs::FORBIDDEN_EXT`）：PE 家族（exe/dll/sys/com/scr/cpl/msi…）、脚本宿主（bat/cmd/ps1/vbs/js/wsf/hta）、快捷方式（lnk/url）、以及 jar。工坊装的是游戏内容，运行时包走 `launcher/runtime/*` 的签名链路，不从工坊进。

### 10.2 索引与来源

- **一个源 = 一个信任锚**：`{ id, name, kind, location, publicKey }` 存在 `launcher/workshop/sources.json`（原子写）。公钥添加一次，之后这个源的索引与包都自动校验，不逐包弹信任框。
- 源类型：`dir`（`<dir>/index.json` + `<dir>/index.sig`，离线自建源的标准形态）、`https`（`<url>` 与 `<url>.sig`）、`git`（`https://…git`，浅克隆到 `cache/<source>/git/` 再读同一对文件）。三种源之后共用同一条验签链路，换传输层不放宽任何一条：索引字节原样验签、签名者必须等于源 id。取数分派只有一处：`engine/workshop/index.rs::snapshot`——前台同步（`launcher_workshop_sync`）与后台更新检查（`updates_check::refresh_source`）共用这条链路，不再各自 match 源类型。
- **运输层 `engine::fetch`**（与 `engine::download` 同级）：`FetchSpec::File` → `http` 适配器（复用 `engine/download.rs` 的分段 / 续传 / SHA-1），`FetchSpec::Repo` → `git`（内置 **gix**，不要求本机装 git、不调 `git` 子进程、不引 libgit2）。三条不变量：写落点由调用方给（只写 `dest`，不拼布局路径，不认识工坊/实例）；不验签（信任判定归调用方 `index::accept`）；阻塞函数（必须在阻塞上下文调用）。`core::fetch::HttpsRepo` 是仓库地址闸（只认 `https://`，拒空白/控制字符/`-` 开头），工坊源校验与传输层共用。全仓只有 `engine/fetch/git.rs` 一个文件 `use gix`，gix 类型不出该模块。
- git 源实现口径（`engine/fetch/git.rs`）：gix 特性裁剪为 `blocking-network-client + blocking-http-transport-reqwest + max-performance + worktree-mutation + sha1`（`rust-version = 1.95`）；`open::Options::isolated()` 不读本机 git 配置/环境变量（`insteadOf`、credential helper、`core.sshCommand` 进不来），凭据一律回 `None`（需要认证直接失败，绝不弹提示）；HTTP 传输的 reqwest 客户端走 `engine::http::with_system_proxy_blocking`，与下载器同一套代理解析（环境 → 系统手动代理 → PAC/WPAD → 直连），传输选项每次连接显式下发，不依赖 git 配置。同步策略（可证明的自愈）：缓存没有 `.git` 或 `origin` 不是目标地址（源被改过 / 上次克隆死在半路）→ 清空缓存后 `depth=1` 浅克隆；`origin` 一致 → `depth=1` 增量 fetch + 把当前分支移到远端 HEAD + 整树重建工作区（先清空工作区再检出，等价 `reset --hard`）；增量半路失败（非取消）自动清空重克隆一次，仍失败才报错。每次同步 180 s 上限、可取消（50 ms 观察线程置 `interrupt` 交给 gix）；同一 `dest` 并发同步串行化（等待，不失败）。
- 索引 `index.json`：`{ schemaVersion, source, generatedAt, packages[] }`；每条包只带装它需要的东西（id/version/kind/gameId/downloadUrl/sha256/size/loadOrder/requires/conflicts）。签名覆盖索引字节原样；验签通过后必须 `index.source == 源 id`（跨源替换直接拒）。
- 缓存：`launcher/workshop/cache/<source>/{index.json,index.sig}`，先写签名再写索引（避免"新索引 + 旧签名"错配）。启动不读，进工坊视图才懒加载；源删掉缓存一起清。
- **陈旧索引守卫**：远端源（`https` / `git`）的缓存索引文件 mtime 就是"上一次成功同步"，超过 7 天即视为过期——工坊在装包前置直接拒（`LAUNCHER_WORKSHOP_INDEX_STALE`，可重试），界面在列表上方先说一句"已 N 天没有同步成功"。本地 `dir` 源没有"同步"这回事，不设上限。判据用缓存 mtime 而不是 `sources.json` 的 `lastSyncAt`：同步失败时两者都停在原地，但只有盘上那份是安装真正读的东西。
- **不引 SQLite**：索引最多万级条目，载进内存做子串匹配；单测在 1 万条上全扫 <50 ms（实测亚毫秒）。bundled SQLite 会给安装包多背几 MB，还多一条打开/迁移/损坏恢复的生命周期，而缓存本来就可以删了重建。搜索排序：名字前缀 > 名字包含 > 标签 > 描述，同分按 id，保证同一 query 两次结果一致。

### 10.3 安装到实例

判定顺序（`engine/workshop/install.rs`）：源已登记 → 索引已同步 → **索引未过期** → 包的游戏 id 与实例一致 → 解析（`^ ~ 比较链`、缺依赖/环/冲突/版本不满足）→ **全部在返回 `TaskDto` 之前**。任务一建出来就只剩搬字节：

1. 取包：`launcher/workshop/cache/downloads/<source>/<id>-<version>.zip`；已缓存且哈希对得上即复用。
2. 文件哈希对索引（`sha256`）→ 包闸验签 → 清单 id@version 与锁条目一致。
3. 交给 `engine::content::{plan, apply}`（解包 / 冲突 / ownership / 回滚一条都不复制）。
4. 合并 `instances/{id}/content.lock.json`：同 id 覆盖，其余原样保留，按 `loadOrder` 排序。

锁文件是"装了什么"的唯一真相（`schemaVersion: 3`）：每条带 `sourceId` 与 `signer`，所以事后能回答"这个包从哪来、谁签的"；`indexGeneratedAt` 记下这一次解析用的是哪版索引，事后能回答"它当时算不算新"（不参与判定，只做记录）。v1/v2 锁照读不误（缺的字段是空串 / `None`），只有"比我新"的锁会被 `LAUNCHER_SCHEMA_UNSUPPORTED` 拒。实例详情里从工坊装的包因此能标出来源，手装的包不编来源。

不做的：不替玩家"顺手升级"别的包（更新只动玩家点的那一个）；`saves/` 永不触碰；Kotera 原生 Mod 不物化，补丁容器交给运行时（P6-4 `BLOCKED(外部)`）。

- 卸载按 lockfile 重算目标态，不做逐文件删除。

### 10.4 CSV 追加型内容的合并

- 游戏定义的内容根可声明 `"mergeMode": "csv-rows"`（eraTW 的 `csv/` 根已声明）；包内目标是 `.csv` 时不再走整文件冲突决议。
- 语义：基础文件行 + 所有启用包的贡献，按 `loadOrder`/包 id 稳定排序追加；重复的物理行只保留一次。保留基础文件的 UTF-8 BOM 与换行风格。
- 基线只拍一次：`backups/merge-base/{rootId}/{path}`；之后每个包的 `payload/` 保存自己的原始贡献，`ownership.merge = true` 且 `sha256` 是贡献哈希，不是合成文件哈希。
- 卸载、停用、启用、基座切换重建都从「基线 + 当前启用贡献」重算，因此不要求按安装逆序操作，也不会把一个包的行当成另一个包的基线。
- 这是行级合并，不做 CSV 字段解析、不按主键替换；同一个 CSV 需要改既有行时仍应发普通覆盖包，不能靠追加实现。

---

## 11. 多游戏：GameDefinition

`games/eratw.json`（编译期 `include_str!` 嵌入，启动零 IO）：

```json
{
  "schemaVersion": 1,
  "id": "eratw",
  "name": "eraTW",
  "executable": {
    "prefix": "emuera",
    "suffix": ".exe",
    "idPrefix": "eratw",
    "known": [
      { "id": "eratw-lazyloading-x64", "file": "Emuera_LazyLoadingV3.0_x64.exe", "arch": "x64", "recommended": true }
    ]
  },
  "layout": {
    "saveRoots": [{ "id": "saves", "relativePath": "sav", "format": "emuera" }],
    "contentRoots": [{ "id": "erb", "relativePath": "ERB", "accepts": ["script", "mod", "patch", "data", "resource", "plugin"] }]
  },
  "runtime": { "default": "emuera", "drivers": ["emuera"] },
  "catalog": { "entryId": "eratw" }
}
```

三条硬约束（`games/definition.rs::validate`）：

1. 根路径必须相对、无 `..`、无盘符；根 id 与候选 id 形状受限。
2. `contentRoots[].accepts` 只能是 `KNOWN_PACK_KINDS` 里的类型，未知类型定义直接不成立。
3. `runtime.default` 必须在 `drivers` 里；驱动的实现仍在 `games/<id>/`，定义只说"要哪个"。

新增游戏 = 新增一份定义（+ 只有特殊启动参数/存档格式时才写驱动）；宿主、UI 一律通过 `launcher_game_define` 取布局，不认识任何具体游戏。

### 11.1 启动文件识别与通用引擎（2026-12-15 修正）

**识别按取证，不按命名。** 候选顺序三档：定义里的 `known[]`（人工核过的档位）→ 根层 `emuera*`/`Emuera*`（命名惯例）→ **内容取证**（PE 有 CLR 头 + 文件内 `Emuera` 标记 ≥8 次，实测真引擎 31~274 次、作者的 .NET 外壳个位数）。取证实现分两层：PE 事实在 `platform/pe.rs`（不认识游戏），"哪些算引擎"在 `games/era.rs`。安装器通过 `engine::execprobe` 注册点问结果——`engine` 不 import `games`。

`known[].file` 只要求"根层 + 该扩展名"，不再强制 `emuera*` 前缀：引擎被作者改名（`eraQueenA+.exe`、`EraSQN.exe`）是常态，强制前缀会让这类游戏连定义都写不进去。

**通用兜底引擎 = 随包内置的通用 Emuera**（`Emuera1824+v24`，.NET Framework 4.x / x86 / 744 KB，`include_bytes!` 进二进制，落 `runtime/emuera-v24/` 后硬链接进游戏根，全程零网络）。绝不从任何具体游戏的仓库（尤其蛇版 `eratw-sub-modding` 的 main）拉引擎：那是某个分支的魔改，只适用于那个分支的游戏。`inject` 先问"包里已经有引擎吗"，有就原样回报，不覆盖、不新增；但自带引擎在当前机器上不可用时（CLR v1/v2 而本机未启用 .NET Framework 3.5、框架依赖的 .NET 6+ 缺共享运行时、PE 架构与宿主不符）视为不可用（`eraQueenA+.exe` 这类旧引擎直接拉会被 CLR 拒掉，玩家只看到 crashed），安装期与启动兜底都改用内置 Emuera，原 exe 原样保留。

运行时预检按**二进制世代**分流，不按文件名：CLR `v1`/`v2` → 查 .NET Framework 3.5（`NDP\v3.5\Install`，Win10/11 是默认未启用的可选功能）；CLR `v4` → 查 .NET Framework 4.x（`NDP\v4\Full\Install` / `Release`）；原生且导入 `hostfxr.dll`（或同目录有 `runtimeconfig.json` 且带标记）→ 读 `<stem>.runtimeconfig.json` 按框架名、版本下限与 `rollForward` 核对 `dotnet/shared`（`includedFrameworks` 自包含直接放行；读不到配置才退回「有共享框架目录」粗判）；PE `Machine` 与宿主架构不符 → `LAUNCHER_PLATFORM_UNSUPPORTED`。`engine::process::spawn` 对所有 Process 形态统一复跑这道闸；第三方 jar 运行时由 `java.exe -jar` 拉起并静态校验 JDK 下限。进程跑在 Job Object 里、退出即回收整棵进程树，系统自己的 3.5 安装提示也会随进程一起消失——不能把系统弹窗当兜底：缺 3.5 的 v1/v2 引擎与缺共享运行时的 core apphost 都在启动前就用内置引擎替换（overlay 只写 `overlay/`），无法替换时在拉起前返回 `LAUNCHER_DOTNET_MISSING`，不让它变成 `crashed`。UI 状态表含 `crashed → 异常退出`，退出原因兼容宿主 `crash`/`clean`，崩溃时的退出码解释直接显示在实例页。

---

## 12. 并发、IPC、UI

- 任务调度器（`engine/sched.rs`）：优先级只有 UserVisible / Background 两档——启动、停止是同步命令，压根不排队，进闸只会更慢。
- 闸门按**资源**开：磁盘写 2（复制实例 / 物化 overlay / 切基座）、安装 1（下载 + 解压 + 物化一条龙）。网络、哈希、快照暂不单开闸：网络只有单次目录抓取，哈希与目录遍历共用 `core::parallel` 的池（宽度按核数封顶），快照在启动路径上同步完成——加空闸只是占位。
- **分段下载是进程内唯一的多连接网络路径**：并发就是段数本身，段数封顶 6（`download::MAX_SEGMENTS`）；因为一次只有一个下载在跑（安装闸 1），所以不为网络另开闸。哪天真要做多部件并行，必须先把这条上限收成"每源并发"再放行，否则 2 部件 × 6 段会 12 条连接砸同一台公益源站。
- 闸外排队上限 32；超限直接拒绝并落 `failed`（`TASK_BUSY`），不悄悄排到几百条。
- **不做同键下载合并（single_flight）**：进程内两个下载点（目录安装、工坊安装）都在安装闸里，上限 1，结构上不可能并发；再加一层"按 url 合并"只会在唯一一条路径上多一个共享状态。真正残余的并发是"同一台机开了两个启动器"，那是单实例守卫的活，不是下载层的活。
- **单实例判重可带作用域后缀**（2026-12-14 判定）：默认仍是全机一份——`Local\dev.poboking.baka.single-instance` 互斥体 + `Local\dev.poboking.baka.activate` 自动复位事件，第二实例只发一次激活通知就静默退出，退出点在建窗口之前（不碰任何持久化，不弹框）。同机要跑多份彼此独立的数据根（并行验收、排障、自动化）时，`BAKA_SINGLE_INSTANCE_SCOPE` 给两个内核对象各加一个 `.{scope}` 后缀，后缀只收 ASCII 字母数字与 `-`/`_`（≤32 字符）——内核对象名是直接拼出来的，不能让任意字符进来；未设置时行为与之前逐字一致。互斥体建不出来（极端权限/资源问题）按首实例放行，单实例保护自己不许把启动器堵死。配套 `BAKA_RESTART=1`：`app.restart()` 拉起的子进程不能因为旧实例还没释放互斥体就被判成第二实例静默退出（迁移成功却表现为"应用消失"），该标记下轮询等旧实例释放，上限 10 s，超时回退为第二实例而不是无限挂起。
- 高优先级先过闸：低优先级只在没有更急的人排队时才进。
- 进度 10 Hz 合并（`update_progress` 里做，检查点再密也只发 100 ms 一次）；取消在块边界生效。
- IPC 单次 ≤256 KB；实例列表只回摘要；日志页 64 KB/流（`MAX_PAGE_BYTES`，查询值 clamp 到该上限；两流按 GBK→UTF-8 最坏 1.5 倍合计 192 KB，`log_page_stays_within_ipc_budget` 守住）。Rust 侧单源解码：实例声明编码 → 严格 UTF-8 → GB18030 回退；尾部页切点对齐多字节字符边界（页首残片替换占位，不整页回退），坏字节替换符，不做 base64 放大。
- 事件驱动，不做 1.5 s 全局轮询；窗口聚焦时 reconcile 一次。
- React 三个外部 store：library/process/task；selector 订阅；进度只重渲染任务条与对应卡片。
- 实例 >60 才虚拟列表；卡片固定尺寸 + `content-visibility: auto`；封面懒加载。
- 路由级 `React.lazy`；主包 ≤250 KB raw / ≤90 KB gzip。
- **主题只认语义 token**（2026-12-11 裁定）：默认 `ice`（冰蓝，色值按应用图标取样，`--color-background` 是 `#e9f1fd`），另有 `dark`（深墨 + 落樱）与 `midnight`（午夜 + 月蓝）。组件只写 `var(--color-*)`，新增主题只补 `src/design/tokens.css` 的 L3 加 `themes.ts` 的 id；`system` 按 `prefers-color-scheme` 映射到 ice/dark，因此窗口不再写死 `theme: Dark`（写死会让系统偏好永远报暗）。旧的 `light`（灰白 + 落樱）已被 ice 取代：亮色只需要一套，两套亮色只会让人纠结。
- **动效语汇复用 kojo-editor**（2026-12-11 裁定）：节奏、缓动、按压、逐行入场、主题揭示五件套逐值搬自 `Poboking/kojo-editor` 的 `packages/app/src/{tokens,motion-visual,motion-layout,motion-surface,motion-exit}.css`，落在 `src/design/motion.css` 与 L1 动效族（`--dur-press:70ms`、`--ease-spring`、`--ease-standard`、`--stagger:45ms`、`--press-dy:1px`、`--anim-spin/sweep/breathe`）。三条纪律：只吃 token、只动 opacity/transform、不做整站皮肤与常驻动效。`prefers-reduced-motion` 下揭示与带 delay 的逐行入场连 `animation-name` 一起关掉——只压 duration 会让行在 delay 里一直空着，比不做更糟。
- **主题切换走 View Transition 的圆形揭示**（2026-12-11 裁定）：圆心取被点元素中心、半径到最远角，`::view-transition` 置 `pointer-events:none`（否则那 300 ms 里点什么都打空，连点第二下等于"没反应"）。轮换按**看得见的主题**算下一格：`system` 在亮色系统下解析成 ice，按表 +1 仍是同色，玩家会以为没生效而再点一次——这正是"连点两次"的真因，与 React 事件无关。
- **进度条逐帧追数**（2026-12-11 裁定）：三条条（库行 / 任务中心 / 更新面板）的宽度不再交给 `transition: width`，改由 `effects/chase.ts` 照上游 `progress` 内核 `p += dt * clamp((goal-p)*3, 0.12, 0.9)` 逐帧写进 DOM——10 Hz 的进度事件不会"啪"地拍上去，也不进 state（否则整行每帧重渲染）。数字每跨 5% 弹一下（重挂载 `.task-percent` + `baka-tick`）。装完（任务消失且最后 ≥95%）在行右端放一枚收尾小星；半途失败/取消不放，那会让"没装成"看起来像成功。**斜纹走合成层**（2026-12-12）：条纹铺在 `.task-bar::after` 上做 `translateX`，不再动 `background-position`——后者每帧重绘整条像素。`::after` 左右各扩一个条纹周期、位移也只走一个周期，配合 `overflow:hidden` 后任何一帧都铺满，且不在右边缘留一条不动的浅色带。
- **滚动只发生在舞台里**（2026-12-12 修复）：`.body` / `.stage` 必须显式 `min-height: 0`。grid 子项的 `min-height` 默认是 `auto`，内容一超屏就会把 `.body` 按内容顶高、让整个窗口长出页面滚动条——顶栏（`decorations:false` 之后它就是拖动柄）和图标栏会跟着滚走。窄屏与实例多时才撞上，所以长期没被发现。
- **舞台滚动位置按路由各记一份**（2026-12-12）：库页滚到一半点进详情，返回时回到原处；新开的详情从顶部开始。记忆点在**切换那一刻**读（`navigate` 把 `scrollTop` 存进 Map），恢复用 `useLayoutEffect` + 一记 rAF 补设（懒载视图首帧只有 fallback，高度不足时 `scrollTop` 会被浏览器夹回 0）。舞台滚动超过 4px 时 `.shell` 加 `is-scrolled`，顶栏压出一条 3px 墨线硬投影——"内容从标题栏底下穿过"这件事必须看得见；滚动事件先过 ref 短路，只在跨阈值那次进 React。
- **界面语法是漫画，不是"色差分层"**（2026-12-11 裁定，同日第二次修订）：全站只有一种光影语法——实体描墨线（`--color-ink`，线宽 `--stroke` 1.5px / `--stroke-strong` 2px），纸片压硬投影（`--shadow-hard`，`0 var(--lift) 0 var(--color-ink)`，零模糊）。**模糊阴影、径向辉光、毛玻璃三样已全删**（`--shadow-1/2`、`--color-glow-1/2` 连 token 一起删）：它们属于通用后台的"色差分层"语言，和墨线纸片放在一起会互相拆台——实测卡片像贴纸、装饰像别的游戏的 UI。层级靠"纸叠在纸上"（投影 3px、浮层 6px），不靠光。`--color-ink` 在亮底就是正文用的那种墨；暗底翻成半透明粉笔线（近黑线在深底上直接消失，卡片会塌回平涂），实测 44%：再高每张卡片底下的硬投影会亮成一排白杠，抢走正文的注意力。选中态一律"涂黑"（accent 底 + `--color-on-accent` + 墨线 + 硬投影），侧栏、分段开关、进度条同一句语法。进度条是 10px 高、带墨框的斜纹条（`--stripe: 6px`，12px 时在 10px 高的条里看不见斜纹）。**纸片语法只给"面"，不给"点"**（2026-12-12 裁定）：卡片、主按钮这类能承载内容的面，才描墨线压硬投影；图标按钮这类 36px 的点只给填充色——试过给侧栏选中格上"2px 墨线 + 3px 硬投影"，那圈 5px 的黑占边长七分之一，在 64px 宽的窄栏里比"当前在第几页"这条信息响得多，读作一块被黑框套住的按钮。中间还试过给硬投影加 1px spread 来救圆角（偏移小于半径时投影会在圆弧切点折成直角），圆角是圆了，但那圈黑还在，问题不在圆角。飞书式的"每一个元素都要有边框"是把边框当识别工具，这里的识别工具是颜色本身。
- **背景是一张纸，不是一块色板**（2026-12-12 裁定）：`.body` 铺三层——顶部一段由纸白渐回底色的透气、6px 一周期的漫画网点、四周一圈极淡墨边；`.body::after` 再铺一层 48° 排线，从右上角渗出来往左下淡掉。全部是 CSS 渐变：零图片、零 canvas、零动画、零合成层，一次光栅化之后滚动不再碰主线程。三样都极淡（网点和排线 7–9%），因为它们的职责是"让平涂有色温方向"，不是"让背景有存在感"。**暗底必须单独压到三分之一**（9% → 3.5%）：同一个值在浅底是纸的颗粒，在深底就是一屏白噪点，实测卡片反而更脏。`.stage` 要抬到排线之上且自身透明——卡片不透明，会把线压在自己底下，所以这层始终读作纸面纹理，而不是盖在 UI 上的图层。评估过但没采用的两种：从画面下沿放射的集中线（漫画语言最重的一版，但在极淡值下像印刷底纹）、34s 来回漂移的雾光（背景确实"活"了，但会破"静息态零动画"这条线）。
- **系统组件一律换成自家画的**（2026-12-12 裁定）：浏览器/系统给的四样全部接管。① `title` 属性 → `data-tip`，由 `TooltipLayer` 用事件委托画一个 fixed 的纸片（单一节点、320ms 延迟、不受 `overflow:hidden` 裁切）——系统气泡的字体、留白、投影、时机全由系统决定，深色主题里就是一块浅灰方块，一眼看出不是这里的东西。② 右键 → 全局 `preventDefault`，只在 `input/textarea` 里弹自家菜单（剪切/复制/粘贴/全选）。**没有输入框的地方右键什么都不弹**：这套界面没有任何"右键才有"的动作，弹空菜单比不弹更吵；而输入框里不给，等于把粘贴能力一起删了（玩家装游戏第一件事就是粘链接）。菜单项一律走 `execCommand`，它对受控 input 的行为和浏览器自己输入一致，React 能正常收到 `input` 事件；手改 `value` 再派事件会和 React 的 value tracker 打架，框里会显示旧值。③ `<select>` → `Pick`：原生展开的是一张 Windows 列表，白底系统高亮色。④ 焦点环、滚动条、选中色本来就在自家 token 里（`:focus-visible` 用 `--color-focus-ring`，滚动条是自绘伪元素，`::selection` 用 `--color-accent-soft`）。**只剩两个例外，且都是能力不是样式**：文件/目录选择对话框（宿主 `rfd`，自己画一个文件浏览器不划算）与输入法候选框（系统 IME，接管等于破坏中文输入）。
- **Sakuga 特效层只搬内核，形只留樱瓣与バカ**（2026-12-11 裁定，同日第二次修订）：`src/effects/sakuga.ts` 移植 `Poboking/sakuga-vfx`（上游 `finktheartist/sakuga-vfx`，MIT）的 `Spring` 与一记整屏 canvas。**冲击帧、气场环、魔法阵全部删除**：冲击帧太突兀（启动键一天按十几次）；魔法阵是西式神秘学符号，不属于东方 Project 的语汇，且铺满半屏抢注意力。形只剩两个：`petal`（樱瓣，上沿带缺口、深浅两色各一层）与 `word`（拟声字）。三条实现纪律：① 樱瓣从按钮**上沿**冒、带 `pad` 与 `spread`，不从中心冒——中心起就是一团粉色糊在「启动」二字上；② 拟声字是 **バカ**（`copy.fx.start`，片假名，不带感叹号）：纸色字身 + 粗墨边 + 墨色硬投影，位置在按钮**左边的留白**，绝不压按钮上的字；③ 上游三律照抄：两色加一根描边、离场靠缩/变细不靠淡出、静息态零像素（没东西在动就停 rAF 并摘掉画布）。调色走 `--fx-*`（`--fx-petal`/`--fx-petal-deep` 的樱色**不跟主题反相**，它是这个社区的颜色），值必须是能直接喂 canvas 的纯色（`color-mix()` 对 canvas 无效）。效果只装饰：删掉调用，启动与换主题的行为一字不变。
- **定位是东方社区的一份子，不是厂商公告**（2026-12-11 裁定）：`copy.meta.tone` 从"官方、正式"改为"简洁、清楚、不摆架子"，`app.tagline` 为「东方 era 系启动器」。趣味只准出现在**用户动作那一拍**（按下启动、装完收尾），静息态仍是零动画、零装饰；不做整站皮肤、不做常驻粒子、不做毛玻璃堆叠。这条只放开"动作反馈可以俏皮"，不放开"页面可以吵"。
- 启动窗口 `visible:false`，双 rAF 后调宿主命令 `launcher_window_ready` show，Rust 1 s 兜底；show 不走 `@tauri-apps/api/window`（那 16 KB 不值得进主包）；先读磁盘缓存，不等网络。
- **无边框窗口 + 自绘标题栏**（2026-12-11 裁定）：`decorations:false`，标题栏与窗口按钮全部由 UI 画。动作只有 `launcher_window_action`（`minimize|toggle_maximize|close|toggle_fullscreen`），状态只有 `launcher_window_state`，前端仍不引 `@tauri-apps/api/window`；命令返回**目标形态**而非回读（Win32 异步生效），UI 靠 `resize` 去抖 120 ms 校正。`close` 走 `window.close()`，复用"有游戏在跑先问"的 `CloseRequested` 拦截。拖动/双击最大化靠 `data-tauri-drag-region`（HTCAPTION）。已知代价：没有 Win11 悬停"贴靠布局"浮层（Aero Snap 拖边、Win+方向仍在）；不可见 resize 边框保留（`GetWindowRect` 比 client 大 16×9），DWM 圆角与投影保留。
- **返回键长在内容列上，不外挂到留白**（2026-12-15 修复）：详情页的返回键曾经靠 `margin-left: -34px` 挂到"标题左边缘"这条竖线左侧的留白里，为的是让标题始终对齐卡片列。可那条留白只有 28px（`--space-14`），装不下 26px 的键加 8px 间距：窗口窄于 1332 时按键整颗压到图标栏上，紧贴它的焦点环还跨过栏的 1px 边线。竖向对齐在几何上只有两种解——标题离开内容列，或控件离开那条竖线；选后者：返回键变成可点的「‹ 库」，左边缘与标题、卡片同列，标题的右移读作"返回 + 标题"这一行而不是对不齐。配套纪律：按钮一律 `white-space: nowrap`——flex 里中文的 `min-content` 只有一个汉字，`刷新` 这类两字按钮能被压成两行、撑破 30px 的 `compact` 高度。

---

## 13. 性能预算

| 场景 | 上限 |
|---|---|
| 冷启动可交互 | 墙钟受 WebView2 原生初始化支配（w48 实测 spawn→可交互中位 2.47 s，窗口 build 约 1.30 s，Rust bootstrap 约 60 ms）；预算只约束自有代码段：Rust bootstrap（入口→窗口 build 前）≤100 ms、渲染器侧（timeOrigin→首帧握手）≤700 ms，WebView2 原生初始化与系统合成只报墙钟；不联网、不扫盘 |
| 实例库首屏 | JS 启动后 120 ms；200 实例 60 fps |
| 点击启动 → CreateProcess 调用 | 应用侧 60 ms；Windows 280–375 ms 单列 |
| 安装 91 MB | 100 Mbps ≤12 s；1 Gbps ≤5 s；CPU 侧 ≤1.2 s |
| 建实例 IPC 返回 | ≤300 ms（落 `preparing` + 任务）；后台 16k 硬链接约 6–7 s |
| 切基座版本（重建 overlay） | 后台任务；16k 硬链接约 6–7 s |
| 应用 1000 文件 Mod | ≤500 ms（只写差异） |
| 校验 1 GB | 热 ≤1.5 s（603 MB/16k 实测 1.2 s）；冷为全量读盘，Defender 开启约 16 s |
| 工坊搜索 1 万包 | ≤10 ms |
| 前端包体 | 首屏 JS 合计 ≤320 KB（gzip ≤90 KB）；单 chunk ≤230 KB；`vendor-react` 只在换 React 版本时变 |
| Kotera 冷启动 | ≤1.5 s；热 ≤1 s |
| 常驻内存 | ≤200 MB；空闲 CPU <0.5% |

- **自更新只查不装**（2026-12-11 裁定）：首帧之后 90 s 静默查一次、24 小时最多一次、失败静默；查到新版本只点一颗红点，下载与安装仍要玩家点。冷启动路径本身依旧零网络——"不联网"约束的是到窗口可交互的启动段，不是启动之后永远不碰网。安装阶段安装包以 `/S /UPDATE /R` 拉起：`/R` 是 Tauri NSIS 模板（`.onInstSuccess`）重启应用的唯一开关，缺了它表现为「启动器关了再没起来」（2026-12-23 修复）。安装前先按元数据卡体积（256 MiB）再读入，keyring 验签通过后再卡 PE 头；台账 `file` 只允许单段文件名。续传锚点走 `update-state.json` 的 `schemaVersion=3`（`downloadVersion`）。**不做启动器版本回滚**（2026-12-23 裁定）：更新面板只有安装，归档台账只服务未装完的续传与安装前复验。
- **更新清单地址走自有内容 CDN**（2026-12-21 裁定，取代同日上午的 gh-proxy 前缀方案）：`latest.json` 的 `windows-x86_64.url` 由 `scripts/publish-manifest.mjs` 统一改写成 `https://eratw-android.asia/updates/packages/<安装包文件名>`（Worker `baka-content` → R2 `baka-content` 的 `packages/`，支持 Range 断点续传）；安装包由 `scripts/publish-launcher-asset.mjs` 上传（CI 在注入清单前执行，secret `CATALOG_PUBLISH_TOKEN`）。理由：0.1.12–0.1.15 没有下载镜像候选代码（直连 github 不通即 `LAUNCHER_INTERNAL · 下载失败`），清单必须自带可用地址；GitHub 直连境内不可达，公共镜像 gh-proxy.com 被重度使用后限流（实测 6 并发分段停滞、206 却 0 字节）、ghfast.top DNS 失败，只有自有域名稳定（实测无代理 495 KB/s、经 Clash 2.7 MB/s）。0.1.17+ 的 `download_candidates` 仍会把 `gh-proxy.com/<github 地址>` 形式的清单 URL 剥回直连+镜像候选，作历史兼容。
- **工坊 git 源（gix）**：live 冒烟（`live_git_transport_clones_then_refreshes`，`#[ignore]`，2026-12-20，走 Clash 7890）——`octocat/Hello-World.git` 首次浅克隆 + 第二次增量同步 + 换仓到 `git-fixtures/basic.git` 重建，三步合计 8.0 s。包体增量未单独称重（未跑 release 构建对比），只记：gix 与下载器共用同一份 reqwest 0.13.5（`cargo tree` 确认无第二份 HTTP 栈）。

测量：`BAKA_PERF=1` 启动分段（Rust `[perf] rust` 与前端 `[perf] fe` 行经既有 stderr 输出，`tools/perf-startup.mjs` 采集墙钟与 IPC）；criterion 基准；`tools/perf.ps1` 冷启动 20 次取 P50/P95。预算不设 CI 门禁，按发布前读数验收。

包体口径（`pnpm build` 2026-12-11 晚，单主包曾压到 249.79 / 250 KB 贴顶）：按校验和可分性拆，不按目录拆。`vendor-react` 217.89 KB（gzip 67.61）、主包 30.65 KB（gzip 11.54）、`vendor-tauri` 4.61、`vendor` 3.61、`tone`/`format` 合计 0.92，首屏 JS 合计 **257.7 KB / gzip 83.2 KB**，剩余量给业务代码而不是给 React。判据是"改一行业务代码不能让 React 那份缓存失效"，不是"总数越小越好"——总量受框架本身支配，压总量只能靠少写功能。

本机实测（2026-12-08，Windows/Defender 开启，D: NVMe 603 MB / 16120 文件；哈希池 8 线程、批量池 24 线程）：

- 清单构建 12.6–15.2 s；冷校验 13–16 s；同进程热缓存校验 **1.2 s**。
- overlay 物化 5000 文件 **2.45 s**；16k 约 6–7 s（`CreateHardLinkW` 约 0.4–0.5 ms/文件，Defender 实时扫描主导）。
- 结论：目录级并行遍历把 16k 热校验压到 1.2 s，达到 1.5 s 目标；逐文件硬链接无法在不改文件系统语义的前提下做到 300 ms，建实例/切基座必须以“IPC 立即返回 + 后台任务 + 进度”交付。冷校验是 Defender 对 16k 次文件打开的扫描成本，全量读盘不可压缩到 3 s。

复跑（2026-12-09 01:37，commit `94019f8`，`tools/perf.ps1` release，同机同语料）：

- 清单构建 17.1 s；冷校验 17.4 s；进程内热校验 **1.37 s**（≤1.5 s 达标）。
- overlay 物化 5000 文件 4.38 s / 16000 文件 11.75 s，全部 hardlink，零回退复制。
- 抖动来源是 Defender 实时扫描（首跑与二跑同一基准可差 2–3 倍），因此读数只比同一次运行内的相对值，不与历史绝对秒数比。debug 档读数仅用于快速对照，不作验收。

---

## 14. 安全与信任

- 官方索引与运行时签名密钥内置；第三方源添加一次公钥，之后自动校验。
- 包内拒绝可执行文件；ZIP 路径/体积/文件数闸门复用 `engine::archive`。
- 运行时二进制哈希固定；`runtime.json` 入口必须落在运行时目录内。
- 启动器自身代码签名；更新器公钥固定，禁用不安全传输。
- 玩家不做逐文件信任裁决；实例创建与启动时由宿主自动登记 exe 哈希，变化时后台重算并记录。

---

## 15. 从 v1 迁移

当前代码是单 crate + `core/engine/host/platform/games` 五层 + 44 条命令 + JSON registry；不回退、不重写。

1. `schemaVersion=2`：新增 `baseId`、`runtime`、`content`、`overlayMode`；老 `instance.json` 迁移为 `legacy`。
2. `legacy` 实例继续原地启动；首次装 Mod/更新时自动建立 Base + overlay，迁移存档并保留原目录。
3. 信任记录：旧 SHA-256 可读；下次启动升级为 BLAKE3，兼容期内双读。
4. 清单：老实例无 manifest，首次校验/更新后台补建；启动不阻塞。
5. 命令名不变；`launcher_instance_*` 的 id 仍为 `instanceId`，内部多一个 `baseId`。
6. catalog 现有 JSON 缓存保留；新 schema 加 `schemaVersion`，读旧写新。

---

## 16. 施工顺序与验收

| 阶段 | 产出 | 验收 |
|---|---|---|
| P0 | 本文件、schema v2、`core` 目录、迁移骨架 | `cargo test` 全绿；schema 快照测试通过 |
| P1 | Base/Instance 拆分 + overlay 物化 | 新建实例原目录零写入；覆盖文件前 unlink；建实例 IPC ≤300 ms 返回后台任务 |
| P2 | manifest v2 + BLAKE3 + 校验 | 603 MB/16k 热校验 ≤1.5 s；删 3 个文件能定位；用户改文件不被覆盖 |
| P3 | 安装流水线（HTTP） | 91 MB 一键装完；中断续传；失败无半实例；哈希不符隔离 |
| P4 | 回滚（基座版本 + overlay 事务 + 存档快照） | 装 Mod 后回滚原状；切基座 Mod/存档不丢；存档回滚不动 overlay |
| P5 | 工坊包格式 + 签名索引 + 本地源 | 1 万包搜索 ≤10 ms；依赖/冲突预检；签名校验 |
| P6 | RuntimeDriver + Emuera 驱动；Kotera 接口 | Emuera 真机启动；Kotera 缺宿主时给出确定状态 |
| P7 | UI：库 / 实例详情 / 工坊 / 任务 | 冷启动 ≤400 ms；无全局轮询；文案全部走表 |

P0 现在就能开工；P1/P2 是地基，P3 之后才接 UI 大改。

---

## 17. 外部前置与风险

- **Kotera 桌面宿主**：需要 Kotera 仓补 `kotera-host`（JavaFX/Swing 或 Compose），暴露上述参数；启动器不内嵌 JVM。没有宿主时 Kotera 运行时标记 unavailable，不伪造成功。
- **Kotera 版本/字节码兼容**：`erbcc` 版本与 `core-vm` 版本绑定；编译缓存键必须含编译器版本，旧产物不允许配新引擎。
- **工坊服务端未定**：客户端先按签名静态索引实现；以后换 API 只换 `WorkshopSource`，不动包格式与 UI 模型。
- **杀软/Defender**：exe 首启扫描是外部成本，应用侧预算单列；不自动加白名单。
- **跨卷硬链接失败**：回退复制并记录 `overlayMode=copy`，不阻断安装。

---

## 18. 不做清单

- 不做 OS 容器、VHDX、Windows Sandbox。
- 不做每实例全量复制（跨卷回退除外）。
- 不做启动全量校验。
- 不做并行解压。
- 不做无签名工坊直装。
- 不做中心化服务端耦合。
- 不在启动器里重写 ERB 解释器。
- 不把回滚存档做成回滚游戏文件的副作用。


---

## 19. 多平台与运行时宿主契约

### 19.1 目标形态

- **桌面三平台**：启动器自带进程托管，运行时可以是 `jar` / `exe` / 外部 runtime 包。
- **移动端与其它平台**：运行时由外部项目交付（eratw-Android 的多平台运行时）。启动器不移植引擎，只把"链接 → 实例 → 可校验 → 可回滚"这段能力搬过去。
- 判定口径：**能不能起进程**由宿主能力位回答；**有没有引擎**由运行时交付物回答。两者都不猜。

### 19.2 唯一分叉点

`RuntimeDriver::plan()` 返回 `RuntimePlan`：

| 形态 | 载荷 | 宿主做的事 |
|---|---|---|
| `Process` | `LaunchSpec { program, args, cwd, env, window_mode, kill_tree_on_close }` | 挂起创建 → Job 接管 → 恢复线程 → 日志泵 |
| `InProcess` | `InProcessSpec { data_root, library, symbol, args }` | 加载库、给画面面、转发输入、收事件 |

- `plan()` 的缺省实现把 `prepare()` 包成 `Process`，既有驱动零改动。
- 进程形态的驱动实现 `prepare()`；进程内形态的驱动实现 `plan()`；同一个运行时可以两者都实现（桌面起进程、移动端内嵌）。
- `engine::process` 的 match 是**全仓唯一**形态分叉点。任何"再判断一次平台/运行时"的写法都是越界。
- 进程内形态在本机没有承载器时**明确拒绝**（`LAUNCHER_PLATFORM_UNSUPPORTED`），不拿 shell 起 `.so` 兜底。

### 19.3 运行时包

- 宿主形态**由 `kind` 派生**，不新增字段、不升 schema：`jar` / `exe` → 进程；`lib` / `framework` → 进程内。
- 老包零迁移；旧启动器读到未知 `kind` 直接拒装（fail-closed），不会把库当 exe 起。
- `capabilities` 容器级 `serde(default)`：旧清单只写四个位也能读，新增能力位不把已装运行时判成坏包。
- 进程内包的"能不能启动"与"能不能安装"分开：能装、能校验、能回滚，本机缺承载器时 `available=false` 并给一句人话。

### 19.4 平台层边界

- 平台差异只有两个合法出口：**能力位**（`platform::caps::PlatformCaps`）与**函数**（`platform::{process,fs,job,shell}`）。
- `core` / `engine` 生产路径不允许出现 `#[cfg(windows)]`；测试文件与 `cfg(all(windows, test))` 的测试再导出除外。
- 两套能力位不许混用：`PlatformCaps` 答"本机能不能"，`RuntimeCapabilities` 答"运行时能做什么"。UI 只读位，不读平台名。
- 平台差异一旦为假，必须走"确定的不可用"（一句人话 + 一个动作），不做别名、不做自动降级猜测。

### 19.5 编译产物（非 Emuera 运行时的公共路径）

实测：eraTW 真实语料 6903 文件 / 287 MB，`erbcc` 产物 `program.erbc` 383.5 MB + `.meta` 59.8 MB + `.stmt.idx` 7.8 MB ≈ **451 MB，是源码的 1.6 倍**。

- 编译归运行时（谁编译谁负责），宿主只管目录归属、缓存与回收。
- 缓存键**必须**含编译器版本与**文件级**内容哈希；整树哈希会让"装一个内容包"失效全部 451 MB。
- `compiled/` 单列存储类目，共享缓存按引用计数 GC；实例占用不许把它算成每实例独占字节。
- 没有编译器交付物之前不写编译 worker：假 worker 只能在三个月后变成返工。

**数据目录租约**（`engine/lease.rs`，`<config>/.metadata-use.lock`）：共享缓存 GC 与 `storage::clean` 都会删别的任务正在写的东西，所以删除侧必须先证明"此刻没人用"。
- 写数据目录的后台任务（安装、切基座、复制实例、复制、修复、重建 overlay）全程持**共享**锁；清理与迁移必须持**独占**锁，抢不到就返回 `LAUNCHER_TASK_BUSY`，不排队、不猜。
- 锁文件放配置根而不是数据根：数据根会被迁移换掉，锁的地址必须稳定，否则迁移前后两个进程锁的不是同一个文件。
- 共享侧建不出锁文件（只读盘、权限、网络盘）时**降级为无锁并继续**；独占侧不降级。租约是安全网，不该变成新的启动失败源。
- 判据（"一小时内的目录不动"）只挡得住慢路径，挡不住"清理和安装同一秒被点"，两者互补，不互相替代。

### 19.6 需要外部运行时交付的四件事

1. **交付物形态**：C ABI 动态库或平台包入口，稳定导出 `prepare / pump / input / stop` 四个入口。
2. **事件线格式**：日志、屏幕、状态回执给结构化事件流，不让宿主解析文本日志。
3. **编译归属**：`erbcc` 是否随运行时交付；不交付则明确"发布侧预编译"还是"宿主侧调度"。
4. **存档写集合**：每回合/退出声明写过的路径；拿不到就退化成整目录快照。

这四条决定 `InProcessSpec` 与 `RuntimeCapabilities` 的最终形状；先定接口，再等实现。

### 19.7 不做的

- 不在启动器里重写 ERB 解释器（沿用 §18）。
- 不为了"能跑"把 exe 塞进移动端可写目录：API 29+ 禁止在应用主目录 `execve`，这是系统约束，没有技术手段绕过。
- 不追求"一套界面三端"：桌面 Tauri、移动端原生壳各自排版；共用的是命令面、DTO、错误码与文案表。

---

## 20. 网盘来源与登录（P8）

> 2026-12-16 裁定：era 资源大量在网盘里，启动器把「分享链接 → 本地实例」接进安装流水线。
> 免登录解析用 Rust 原生实现（只取 Java 方案的免登录部分，不引 JRE）；需登录的网盘外接独立伴随进程（YunX，AGPL-3.0）。
> 不托管、不镜像、不二次分发游戏本体；主仓库保持 GPL-3.0，随时可剥离伴随进程。

### 20.1 边界与决定

| 项 | 决定 | 理由 |
|---|---|---|
| 免登录网盘 | Rust 原生 `engine/netdisk/`（首个 `lanzou`） | 不需要账号；以 MIT 的 `netdisk-fast-download` 为**行为参考**，不复制源码、不带 Java 运行时 |
| 需登录网盘 | 外接伴随进程 `YunX-Desktop` fork（独立进程 + stdio IPC） | 夸克 / UC / 123 / 百度 / 阿里等大文件必须登录；不重复造逆向维护；主仓库不背 Kotlin/CEF/JVM |
| 登录与凭据 | 伴随进程自己开官方登录页、自己加密存凭据；启动器不接触 cookie/token | 启动器不内嵌浏览器、不做账号体系；只传分享链接、条目 ID、直链与请求头 |
| 许可边界 | 主仓库 GPL-3.0 不变；AGPL 代码只在独立伴随进程仓库/二进制 | 进程间保持 arm's-length（stdio 协议，无链接、无源码合并），属聚合而非衍生 |
| 不做的 | 把 Java 解析服务当随包组件；主包内嵌浏览器；网盘当对象存储镜像；启动器自建长期解析服务 | 体积（171.5 MB / 7 s / 271 MB RSS）与条款/稳定性风险都不成立 |

### 20.2 契约 `core/netdisk.rs`

```rust
pub struct NetdiskSource {              // 清单条目上的网盘来源
    pub provider: ProviderId,           // lanzou | quark | uc | pan123 | baidu | aliyun | ...
    pub share_url: String,
    pub passcode: Option<String>,
    pub parts: Vec<NetdiskPart>,        // 多卷/多文件，按序处理
}

pub struct NetdiskPart { pub name: String, pub size: Option<u64>, pub sha1: Option<String> }

pub enum ProviderAccess { Anon, Login } // 是否免登录

pub struct RemoteEntry { pub entry_id: String, pub name: String, pub size: Option<u64>, pub is_dir: bool }
pub struct ResolvedLink { pub url: String, pub headers: Vec<(String, String)>, pub expires_at_ms: Option<u64> }
```

- 持久化对象带 `schemaVersion`；`NetdiskSource` 挂在清单条目 `sources[]` 下，随清单信封版本演进。
- `NetdiskError` 用稳定 code，不把上游报文直接丢给界面：
  `NETDISK_UNSUPPORTED` / `NETDISK_AUTH_REQUIRED` / `NETDISK_SHARE_EXPIRED` / `NETDISK_RATE_LIMITED` / `NETDISK_PARSE_FAILED` / `NETDISK_SIDECAR_UNAVAILABLE` / `NETDISK_SIDECAR_VERSION`。
- 解析只产出「直链 + 必需的请求头」；**下载、续传、校验、安装全部复用现有流水线**，不另起第二条下载状态机。

### 20.3 Rust 免登录 provider

- 首个落地蓝奏云：`engine/source/lanzou.rs`。实测链路（2026-12-15）：解析 → 直链 HEAD 200 / `Accept-Ranges: bytes` → Range 206 → 4 连接 7.57 MiB/s → 分段拼装与整文件 SHA-1 一致。
- 蓝奏解析口径与下载器 `LanzouApi` 对齐（2027-01-03）：域名族 `lanzou*` / `lan[zs]o[ux]` / `lanzn` 与 `com/net/org/cn` 后缀；同源 iframe、`dataObjects`/`ajaxdata` 无密码协议、`acw_sc__v2` 校验与节点「验证并下载」；探测与直链请求带 `down_ip=1` Cookie。
- 解析器只做 HTTP 请求 + 页面/JSON 解析；用现有 `reqwest` + `rustls` + `serde_json` + `scraper`，不新增依赖。
- 失败即返回上述稳定 code + 一条玩家指引（重试 / 换源 / 打开原链接）；不伪装成功。
- 免登录 provider 不保存任何凭据；遇到必须登录的网盘不偷偷降级到灰色路径，按 `NETDISK_AUTH_REQUIRED` 交给伴随进程或原链接。

### 20.4 外接伴随进程（YunX）

- 上游：`tidain/YunX-Desktop`（官方 Windows 桌面端，Kotlin Compose + CEF，AGPL-3.0；2026-12-13 仍在提交；`v1.3.4` 安装包 215 MB / 便携包 220 MB；**当前没有 CLI / headless / IPC**）。
- 形态：在**独立仓库**维护 fork（例如 `baka-yunx-bridge`），只新增 `--baka-rpc` 入口：不显示主界面，只保留登录窗口与解析/下载链路；解析、登录、凭据加密复用上游；fork 以 AGPL-3.0 公开源码。
- 分发：不随主包分发；签名助手包发布在 `Poboking/baka-yunx-bridge` 的 Release（固定地址 `https://github.com/Poboking/baka-yunx-bridge/releases/download/helper-yunx-1.3.4/yunx-1.3.4.zip`，`yunx-1.3.4.zip` 220,979,058 字节 / 解压约 256 MB（238 个条目，其中 236 个清单文件），**自带 jlink JRE 17 与启动器，不依赖系统 JDK/JRE**），用到时由启动器内置地址下载、按运行时同套验签后装到 `launcher/helpers/yunx/1.3.4/`；玩家不选文件、不选目录。下载走分段并发（助手包显式开到 12 段 + 断点续传，大包单连接限速时更稳）。
- IPC：**stdio JSON Lines，不监听端口**；由启动器用 Job Object 管进程树；协议 `v1`，首行握手：

```jsonc
{"v":1,"op":"hello"}                  → {"ok":true,"v":1,"caps":["quark","uc","pan123","baidu","aliyun"],"build":"…"}
```

| op | 入参 | 出参 |
|---|---|---|
| `status` | — | 各网盘登录态：已连接 / 已过期 / 未连接 |
| `connect` | `provider` | 弹出官方登录页，成功后返回；凭据由伴随进程加密保存 |
| `resolve` | `shareUrl`, `passcode` | `entries[]`（entryId / name / size / isDir） |
| `direct` | `entryId` 或 `fileId` | `url`、`headers`、`expiresAt` |
| `cleanup` | 任务 / 转存 id | 删除转存产生的临时目录（仅需要转存的网盘） |

- 版本协商：`v` 不匹配、握手超时、进程退出 → 一律确定不可用（`NETDISK_SIDECAR_*`），给一句指引，不猜、不重试到卡死。
- 日志脱敏：`Authorization` / cookie / token 不进入启动器日志与诊断包。
- 分发：**不随主安装包**；首次需要登录型网盘时检测或引导安装（展示 AGPL 许可证与源码链接，固定哈希）；仅在用户动作后按需拉起，空闲退出，不增加冷启动时间。

### 20.4.1 无 JDK 运行与助手完整性（2026-12-19 加固）

- **真实运行时依赖**：`yunx-1.3.4.zip` 内含 `YunX-Desktop.exe`（x64 .NET Framework 4 小启动器，Windows 10/11 自带）、`runtime/`（jlink 裁剪 JRE 17.0.21.1：`bin/server/jvm.dll`、`bin/java.dll`、`modules` 与 `msvcp140/vcruntime140/vcruntime140_1/ucrtbase` 等 VC++ 运行库）、`app/desktop.jar` 等；启动器进程内按自带路径 `LoadLibrary(runtime\bin\server\jvm.dll)`，**不查询 PATH、不调用系统 java.exe、不需要 JAVA_HOME 或系统 JDK/JRE**。MEGA 助手是纯 Go 标准库静态 exe（约 7 MB），随主包内置且不碰 Java。只有安装 YunX 时才下载 221 MB 包，MEGA 开箱即用不被连累。
- **安装校验**：`helpers.rs::install_helper` 先 `verify_archive` 验签，再在同一份 ZIP 解压时按已验签清单逐条核大小与 SHA-256（防验签后换包），把 `runtime.json` + `runtime.sig` 一并落盘；提交前跑 `valid_yunx_install`（入口与 `jvm.dll` 的 PE 架构一致且可在本机运行、10 个必需运行时文件非空、`runtime/release` 含 `JAVA_VERSION` 与 `java.base`、`app/YunX-Desktop.cfg` 有 `app.mainclass=`、`desktop.jar` 为 ZIP）。进程级安装闸串行提交；清理崩溃残留 `.staging-*` / `.old-*`；换入前备份旧目录、失败还原；成功写入 `installed.json` 后才清旧版本目录。下载失败保留分段以便续传；下载完成但安装失败会保留已验签 ZIP，重试不重下。
- **状态自检与自愈**：`helper_program` 不再只看入口非空/`MZ`。带签名清单的安装：重验 `runtime.json` 签名 → 全量文件存在且大小一致 → 关键载荷（入口、`jvm.dll`、`java.dll`、CRT DLL、`modules`、`release`、cfg、`desktop.jar`，约 48 MB）重算 SHA-256 → 运行时结构自检；清单在场但签名/内容损坏时 fail-closed 判 `missing`，门控直接重新下载安装，不误报 ready。早期无清单的 1.3.4 安装按结构自检兼容，JRE 被删/截断/换错架构同样掉 `missing` 触发重装修复；更旧版本仍报 `outdated` 给更新入口。
- **启动防劫持**：`SidecarClient::spawn_with_proxy` 只接受绝对路径（相对名会被 `CreateProcess` 按 PATH 搜索），`Command::new(program).env_clear().envs(白名单 + 代理)` 不传 `PATH` / `JAVA_HOME` / `JAVA_TOOL_OPTIONS` / `_JAVA_OPTIONS` / `JDK_JAVA_OPTIONS`；YunX 的 `--baka-rpc` 进程始终加载包内 JVM。Windows 空格/中文路径由 Rust `Command` 与 .NET 启动器自行处理。
- **常驻、静默与退出（2026-12-19）**：常驻助手懒启动（首次状态/登录/解析才拉起），启动器启动与助手安装完成后都不预热；启动参数只有 `--baka-rpc`，助手 1.3.6 起该标志即无界面入口——stub 不初始化 WinForms、不画「正在准备运行环境」闪屏、错误只写 stderr（1.3.5 及更早会为 RPC 模式画闪屏并滞留 45 s，官方表要求 1.3.7，旧版按 `outdated` 走更新）。取消/清理超时只放弃等待、不杀共享进程（迟到响应按 `id` 丢弃）；取消时 cleanup 请求不等待响应直接排进协议流，由助手忙完后顺序执行，不省掉云端临时目录清理。待清理的云端临时目录登记即落盘（只存 provider + dirFid，凭证清理时从账号仓库现取），清理尝试返回才从队列移除，进程被硬杀也不丢清理义务，下次 cleanup / 退出时继续清。助手 1.3.7 起 RPC 读 stdin 与执行分离：stdin EOF（宿主退出）立即取消在途的非 cleanup 请求（挂着登录窗的 connect 被取消并关窗），已排队的 cleanup 仍按序跑完，退出前有限时间再冲一次持久清理队列；启动器把活跃助手的进程控制句柄单独登记（弱引用），升级助手与启动器退出时都不等常驻槽锁——在 `spawn_gate` 写锁上等在途的「CreateProcess → 挂进 Job → 登记」走完后直接关 stdin 优雅收尾，宽限 3 s 后由 Job Object 兜底，不因登录窗或长解析阻塞退出，也不留孤儿窗口。
- **门控与文案**：无 JDK 机器上点击需 YunX 的来源仍按「缺失/过旧 → 安装 → 自动续跑」流程；界面只写「约 221 MB，内置运行环境，一键下载并安装。」，不出现请安装 JDK/Java 的甩锅提示；直链与蓝奏不触发助手窗。
- **验证**：真实包远端与本地 SHA-256 一致并已被现有官方信任锚验签；单元测试覆盖损坏 JRE/错架构/坏清单 fail-closed、旧版 `outdated`、伴随进程环境白名单、磁盘满错误映射；真实 release 壳在 PATH 无 java、无效 `JAVA_HOME`、污染 `JAVA_TOOL_OPTIONS` 的环境下走通首次下载安装、双入口并发触发、清单损坏 fail-closed、复用本地签名包重装、崩溃残留清理与重启恢复，并实测 YunX 进程加载包内 `runtime\bin\server\jvm.dll`、MEGA 助手仍可用。

### 20.5 清单与安装链路

- `CatalogEntryDto` 增 `sources: Vec<CatalogSource>`（`#[serde(default)]`），`CATALOG_REVISION` 从 9 升到 10；旧缓存缺字段按空处理，不丢已有条目。
- 安装：选条目来源 → 免登录走 Rust provider / 登录型走伴随进程 `resolve` + `direct`（需转存则先转存，完成后 `cleanup`）→ 现有 `engine/download.rs` → SHA-1/BLAKE3 校验 → `resolve → … → commit`；全程只认 entryId，不接受任意路径。
- 更新与回滚：走同一条链路，复用 overlay 事务、Base 只读与存档快照；任何网盘失败不产生半实例，可重试或回退到原链接。
- 源选择顺序：用户已连接且可用的登录型源优先；免登录源次之；原公开直链兜底。

### 20.6 UI 与文案

- 设置页「网盘」卡：免登录源无需操作；登录型网盘显示状态（已连接 / 已过期 / 未连接）与唯一动作（连接 / 重新连接 / 安装云析助手）。
- 错误面：一句玩家话 + 一个动作；界面不出现 cookie、sidecar、协议、provider 等内部词。
- 全部新增文案进 `src/copy/zh-CN.json`，并可被 `pnpm copy:export` 导出。

### 20.7 验收与测试门

- 清单 v9→v10 迁移测试：缺 `sources` 默认空、旧缓存条目不丢。
- provider fixture 测试：固定页面/JSON 夹具解析出稳定直链与错误码；路径/ID 不接受任意值。
- 伴随进程协议测试：握手版本不符、未知 op、超时、进程退出归类、错误码映射。
- 真实链路冒烟：蓝奏免登录一条真实包走完 `下载 → SHA-1 → 安装`；YunX 已登录态下一条夸克/123 真实链接走通 `resolve → direct → 下载`；无伴随进程时返回确定不可用。
- 许可证门：主仓库 `src/`、`src-tauri/` 不含 AGPL 源码；fork 仓库 `LICENSE` 为 AGPL-3.0 且有源码发布流程。

---

## 21. 来源获取与 MEGA / EraUma（P8 扩展，2026-12-16 裁定）

> 免登录网盘用 Resolve（出直链，交给 `download.rs`）；MEGA 这类加密分片协议用 Materialize（助手进程解密后直接写进事务暂存）。
> 两种获取方式收敛到同一条 `暂存 → 哈希 → overlay → commit`，不出现第二条下载状态机。

### 21.1 来源契约 `core/source.rs`

在 §20 的网盘契约上扩成统一来源模型；`host` / UI 只认条目 id 与来源 id，不认识具体 provider 名：

| 获取模式 | 驱动职责 | 适用 | 产出 |
|---|---|---|---|
| **Resolve** | `list(ref)` 列条目、`direct(ref, entryId)` 出直链+请求头 | 免登录网盘（蓝奏）、登录型伴随进程（YunX） | 交给现有 `engine/download.rs` |
| **Materialize** | `fetch(ref, entryId, dest)` 直接解密落盘并回报进度 | MEGA、以后其它无法给出 HTTP 直链的协议 | `transactions/…/staging/` 下的本地文件 |

- 清单 `sources[]` 用 `kind` 区分 `http` / `netdisk` / `mega`；`ref` 视为不透明来源数据（`ProviderId` + 字符串），不把密钥解析进 `core`。
- 现有 `download.rs`、校验、事务、取消、Job Object 杀进程树、10 Hz 进度合并**全部复用**。
- 失败码沿用 §20.2 并追加：`SOURCE_HELPER_UNAVAILABLE` / `SOURCE_HELPER_VERSION` / `SOURCE_LINK_INVALID` / `SOURCE_QUOTA_EXCEEDED` / `SOURCE_NETWORK`；哈希不符仍走既有归档/清单错误码。
- 链接中的 `#key`、cookie、token 不进入日志、错误 DTO 与诊断包；日志只留 host + id。

### 21.2 MEGA 助手 `baka-mega-helper`

- **实现**：独立 Go 小助手（`tools/mega-helper/`，纯标准库，约 8.2 MB 单文件）。原选的 `t3rm1n4l/go-mega` 不支持公开链接（`GetPublicFile` 为空），改用 MIT 许可的公开链接实现思路（加密/属性/分块 MAC 参考 `mustafaberatdemirci/siphon`，LICENSE 随源码保留）；不选 rclone（50 MB+ 太重）与 MEGAcmd（自有条款/偏账号）。
- **实测（2026-12-16）**：真实 MEGA 文件链接 `list` 解析出 `erauma-res-20261016.zip`（434,544,284 字节）；真实 EraUma 文件夹链接列出 3 个文件（含 `erauma-with-engine-3.304-win-x64.7z`）；`#key` 脱敏与 509 配额码有单测。
- **形态**：与 YunX 同一套 stdio JSON Lines 协议（§20.4），`kinds: ["mega"]`；不监听端口；**随主安装包内置**（MIT；编译期嵌入，首次使用时落盘到 `launcher/helpers/mega/0.1.0/`），不联网下载、不弹安装框；MEGA 源开箱可用。
- **操作**：

| op | 入参 | 出参 |
|---|---|---|
| `hello` | — | `{v, kinds, build}` |
| `list` | `ref`（MEGA 文件或文件夹链接） | `entries[]`（entryId / name / size / isDir） |
| `fetch` | `ref`, `entryId`, `dest`（启动器指定的暂存路径） | 10 Hz `progress` 事件；结束 `{ok, size}` |
| `cancel` | `id` | 终止当前 fetch；启动器侧同时 Job Object 兜底杀进程树 |

- 约束：助手只写入启动器给的 `dest`；失败/超时/版本不符返回稳定码，不猜、不自动重试到卡死；MEGA 509 配额映射为 `SOURCE_QUOTA_EXCEEDED`（一句玩家话 + 重试/换源）。
- 许可证：MIT；未来若收益明显可把实现收进仓库，无 GPL/AGPL 传染。

### 21.3 EraUma / EraElectron 接入

事实（2026-12-16 实拆核对）：[EraUma](https://gitgud.io/umaera/erauma)（愛若駑馬，GPL-2.0，最新 3.304 / 2026-11-29）不是传统 ERB/Emuera；引擎是 [EraElectron](https://gitgud.io/umaera/engine/era-electron)（Electron + JavaScript，GPL-2.0，最新 5.2.0 / 2026-12-01）。官方 Release 链接全部是 MEGA 文件夹/文件，且**引擎与游戏版本强耦合**（3.304 说明适配 4.8.5 及以上）。**官方 EraUma 3.304 PC 绿色版内置 EraElectron 5.1.0（Electron 45.0.0）**，因此钉版采用实测随包版本 **5.1.0**，5.2.0 未验证不自动采用。

- **引擎 = 运行时**：新增 `EraElectronDriver`（进程形态，走 `RuntimeDriver::Process`）；引擎签名包发布在官方 Release `runtime-era-electron-5.1.0`（`https://github.com/Poboking/baka-launcher/releases/download/runtime-era-electron-5.1.0/era-electron-5.1.0.zip`），落 `launcher/runtime/era-electron/5.1.0/`；验签用内置官方 Ed25519 公钥（`baka-launcher-official`，私钥只在仓库外），`files[].sha256` 锁载荷；可执行名 `era-electron.exe`；清单 `RuntimeRef` 钉 **5.1.0**。
- **在线获取**：`runtime::package::install_official()` 只按固定表拼 Release 地址（不接受外部 URL），已装直接探测返回，`executableFromRuntime` 的游戏在安装流水线末尾自动补齐并经 `GameCatalog::register_runtime_drivers` 当场登记专用驱动，无需重启宿主。
- **启动方式（源码核实 2026-12-16，4.8.5 与 master 5.2.0 一致）**：
  - 引擎**不解析任何命令行参数/目录**（`src/background.js` 无 `process.argv`）；游戏目录顺序是 `cwd/game`（存在）→ `electron-store` 的 `last` → `cwd/game`；窗口一加载，preload 自动发 `engineCommand.start()` 开始载入（`src/preload.js` L11）。
  - 因此驱动只需 **`cwd = 实例根` 且实例根下有 `game/` 目录**（官方 README 支持的布局），不需要改引擎、不需要写 `electron-store`；缺目录时引擎只显示“路径不正确”。
  - 入口有两套，驱动都放行：官方 3.304 的是 `game/ere/main.js` + `game/ere/era-electron.js` + `game/csv/`；bundle 模式是 `game/` 下 `static.json` + `era.bundle.js` + `main.bundle.js`。仅认 bundle 会拒掉官方发行包。
- **游戏 = 内容**：新增 `GameDefinition`（`erauma` 或通用 `era-electron`）：
  - `contentRoots`：`game/csv`、`game/ere`、`game/res`（资源包可选，独立来源）；安装 Base 时用 `game/` 前缀包装，实例运行根仍是 `overlay/`；
  - `saveRoots`：`game/sav`（见下）；
  - `runtime`：`era-electron`；
  - 官方分发分包：游戏包 + 资源包 + 引擎包，均通过同一 MEGA 来源获取；更新只换游戏/资源，不碰 saves。
- **存档与可写面（真机验证 2026-12-16）**：
  - 存档在 `<gameRoot>/sav/save<N>.sav` 与 `<gameRoot>/sav/global.sav`（JSON，可选 gzip；`src/era/model/era-api.js` L310、L376、L848-881），**不进 Electron `userData`** → 按 `game/sav` 做 `saveRoots`，可复用现有存档快照/回滚；驱动 `prepare` 在实例写域里预建 `game/sav`（官方包不带该目录）。
  - **`<gameRoot>/ere.config.json` 每次载入都会 `writeFileSync` 原地重写**；overlay 物化对嵌套 `*.config.json` 用复制而非硬链接，真机冒烟确认只写在 overlay、基座无此文件。
  - Electron 的 `userData` 用驱动生成的 `--user-data-dir=<实例>/compiled/era-electron-userdata` 隔离（真机 5.1.0 接受该参数并写入 `config.json`/`logs`），首次启动预写 `{"update-game":false,"update-engine":false}`，引擎载入后仍保留这两项 false。
  - 官方 7z 游戏包为 AES 加密、公开口令 `era`，写在 `games/erauma.json` 的 `install.archivePassword`；`engine/install.rs` 按文件头识别 ZIP/7z，7z 走 `sevenz-rust`（AES）+同一套路径/条目/字节/取消闸，失败清目录。
- **许可证边界**：EraUma/EraElectron 为 GPL-2.0，我们只做索引 + 启动独立可执行文件（聚合），不合并代码、不 public fork（尊重作者 README 请求）；主仓库仍 GPL-3.0。
- **验收**：`GameDefinition::validate` 通过；引擎版本约束不满足时确定不可用；MEGA 获取后哈希与清单一致；真实安装后能启动 EraUma 且存档目录落在实例隔离区内；无助手/MEGA 配额超限时给确定指引。已由 `#[ignore]` 真机冒烟 `smoke_real_erauma_install_and_launch` 跑通（真实 MEGA 游戏/资源 + GitHub Release 运行时；7z 解密、资源合入 `game/res`、官方运行时验签安装、真引擎启动、`ere.config.json` 不写穿基座、`update-game=false`、`game/sav` 在 overlay）。

### 21.4 测试门（追加）

- 来源契约：`sources[]` v9→v10 迁移、kind 分支、`ref` 不被解释为路径、错误码映射。
- MEGA 助手协议：握手版本不符、未知 op、超时/退出归类、取消杀进程、`dest` 限制在暂存目录。
- 真实冒烟（`#[ignore]`）：一个可用 MEGA 小文件 `list → fetch → 哈希一致`；EraUma 全链（引擎 + 游戏包 + 资源包）安装并启动。
- 许可证门：主仓库不含 AGPL/GPL-2.0 源码；助手仓库 LICENSE=MIT；EraUma/EraElectron 只以外部来源出现。

---

## 22. 口上资源标签与评价（P9，2026-12-17 裁定）

> **决策**：不做邮箱/账号登录；用本地随机匿名身份 + 共享聚合。标签按类目独立词表，评价/推荐语走“先本地、后投稿、审核后公开”。读侧继续走缓存快照，不做逐条实时查库。
> **云资源（2026-12-18 拆分后）**：独立 Worker `baka-launcher-content`（`cloud/baka-content/`，路由 `/updates/catalog/*`、`/updates/kojo/*`、`/kojo/feedback*`），独立 R2 桶 `baka-content` 与既有免费 D1 `baka-kojo-feedback`（绑定 `KOJO_DB`），Cron `*/15 * * * *` 归本 Worker；不再复用 eratw-android 的 Worker / 桶 / KV。清单发布走 `PUT /updates/catalog/*` Bearer（`KOJO_ADMIN_TOKEN`，GitHub secret `CATALOG_PUBLISH_TOKEN`）或新桶 S3 凭据，默认桶 `baka-content`；同一域名 `eratw-android.asia` 内按更具体路径路由拆分，不新增域名或付费服务。
> **范围外（v1 不做）**：账号、邮箱、跨设备同步、图片/附件、评价回复/点赞、自动探测网盘链接是否有效、按评价自动下架资源。

### 22.1 不变量

1. **匿名可用**：不登录也能打标签、写评价；服务端不存邮箱、IP、UA、设备号。身份只是随机 `installId`，丢失不可找回（见 22.8）。
2. **服务端词表唯一权威**：客户端只能渲染`feedback-schema.v1.json`里当前类目的标签；未知 `tagId` 一律丢弃并拒绝，不在 UI 代码里硬编码分类规则。
3. **标签是众包信号，不是裁决**：标签计数不能直接删除/隐藏资源或阻断打开链接；“已失效”达到阈值只显示“疑似失效”提示。
4. **评价先审后发**：`pending` 不进入公开快照；编辑已公开评价必须退回 `pending`，旧正文立即从公开快照摘掉。
5. **读侧零实时查库**：客户端只读 R2 上的聚合快照 + 本地缓存/本地待同步覆盖层；D1 只服务写入、审核与快照构建。
6. **目录链路解耦**：反馈不阻塞口上目录读取；反馈接口失败时，目录继续可用，本地标签/草稿继续保留。
7. **仅蛇版 eraTW**：口上目录与反馈只对蛇版 eraTW（`origin.json` 的 `entryId` 以 `eratw-snake-` 开头）开放；其它 era 游戏与蛇版共用 `eratw` 游戏定义，不看 `game_id`，界面整块不显示口上资源。

### 22.2 稳定 ID 与标签词表

#### 目标键

| 目标 | `targetKey` | 说明 |
|---|---|---|
| 资源 | `kojo:<threadId>` / `patch:<threadId>` | 沿用目录 `resources[].id` |
| 链接 | `link:<resourceId>:<linkId>` | **v1 需先给目录链接补稳定 `linkId`** |

- `linkId = "l" + sha256(规范化 URL).slice(0, 12)`：由 `export_catalog.py` 导出时写入，随目录快照发布并同步到 `src-tauri/data/kojo-catalog.v1.json` 的内置种子；客户端不自行计算，避免不同语言 URL 规范化不一致。
- URL 规范化只做：去首尾空白、统一 `https://`/小写 host；**不删除 query**（`?pwd=` 是提取码的一部分），不猜 provider 跳转前后的别名。URL 改变视为新链接，旧票自然失效，不做跨 URL 迁移。
- 词表与快照里的 `targetKey` 都是纯数据；Rust/JS 不接受自由拼接的目标路径到磁盘或 URL，命令只接收 `resourceId`、`linkId`、`tagIds`、`body`。

#### 词表文件与初始示例

- 位置：`eratw-kojo-links` 生成 `dist/feedback-schema.v1.json`（随目录一起发布到 R2 与仓根），启动器内置一份种子到 `src-tauri/data/feedback-schema.v1.json`。
- 顶层带 `schemaVersion: 1`、`vocabVersion`、`categories`、`targets`。服务端与客户端都按版本校验；旧客户端忽略未知类目/未知字段，不崩。
- **`id` 永不复用**：改文案只改 `label`；下线用 `retired: true`，后续快照不再返回该标签，历史票可保留在 D1 但不展示。

| 类目/目标 | 初始标签示例 | 选择方式 |
|---|---|---|
| `kojo`（口上） | 纯爱、NTR、后宫、日常、剧情、玩法扩展、其他（按社区反馈再扩） | 多选，按 `group` 分组展示 |
| `patch`（ERB 补丁） | 推荐、好用、稳定、BUG多、兼容性好（按需扩） | 多选 |
| `link`（网盘链接） | 有效、已失效 | **单选**；同一用户切换时覆盖旧状态 |

- 词表项字段建议：`{ id, label, group, mode: "single" | "multi", retired?: true }`；同一 `group` 内若有互斥语义，服务端校验并在 UI 用单选框样式，避免“稳定+Bug多”同时点亮造成误导（`patch` 质量组可配置 `mode: "single"`，或拆成质量/观感两个组）。
- 客户端缺失/损坏词表时：只展示本地已选标签并禁用新增选择，不展示无定义的裸 `tagId`。

### 22.3 本地身份、本地存储与离线队列

存储落在数据根的 `koujou/`（不是可被清理的 `cache/`），全部经 `engine::store::write_json` 原子替换：

| 文件 | 内容 | `schemaVersion` |
|---|---|---:|
| `koujou/identity.json` | `installId`（32 字节随机数的 64 位小写十六进制）、`createdAt` | 1 |
| `koujou/feedback-local.json` | 本机已选标签（按 `targetKey`）、本机评价（id、targetKey、body、状态、时间）、待提交队列 outbox | 1 |
| `koujou/feedback-cache.json` | 最近一次远端聚合快照 + `cachedAt` + `vocabVersion` | 1 |

- `installId` 仅本机生成一次，**不进日志、不进诊断包、不导出**；网络只提交到固定 HTTPS 端点。服务端存 `userKey = HMAC-SHA256(KOJO_ID_SALT, installId)`，D1 不存原始 `installId`。
- **标签同步用整组覆盖语义**：`PUT /kojo/feedback/tags` 携带该目标当前完整 `tagIds`；服务端读取该用户该目标旧集合算差量，只删旧有、只增新有，并同步更新 `tag_counts`。请求幂等；客户端对同一 `targetKey` 串行发送，失败进 outbox 退避重试。
- **评价同步用客户端 UUID + 幂等约束**：`id` 由客户端生成（UUID v4），服务端 `id` 主键 + `client_event_id` 唯一；重试同 id 返回同结果，不重复插行。`body` 原样提交、服务端校验/规范化；不吞掉原文，只在展示时按纯文本渲染。
- **合并优先级**：本地 outbox/已选标签/待审评价 > 远端聚合快照。远端快照不包含自己的待审评价，UI 在详情里用“本机待审核”状态展示；审核通过并刷新快照后再收敛。
- 离线启动：不用任何网络也能读写本机标签、写评价草稿、查看上次缓存的公开评价；恢复网络后按 outbox 顺序补发，指数退避（1 s→2 s→…上限 5 min）+ 随机抖动，收到 429 按 `Retry-After` 等待，最多保留 N 次后标失败但保留草稿供重试。
- **不做身份导出/恢复**：退出、清数据或重装后获得新的 `installId`，无法再编辑/删除旧评价；这是不做账号的明确代价，不承诺找回。若未来加可选登录，再把旧 `installId` 绑定到账号做迁移。

### 22.4 云端结构：D1 + 现有 Worker + R2

复用 `eratw-android/tools/report-endpoint` 的 Worker 与 `UPDATES` R2 绑定；新增 D1 绑定 `KOJO_DB`、固定 secret `KOJO_ID_SALT`、`KOJO_ADMIN_TOKEN`（不进仓库、不下发客户端）。**不要使用现有 `REPORTS` KV 存反馈**（KV 免费档每天 1,000 写 / 1,000 list，且正在承载错误报告与漏斗）。

#### D1 表（建议最小集）

```sql
-- 用户对某目标的标签选择；只存 HMAC 后的匿名键
CREATE TABLE tag_votes (
  user_key TEXT NOT NULL,
  target_key TEXT NOT NULL,
  tag_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (user_key, target_key, tag_id)
);

-- 聚合计数：随差量同一批更新，避免快照构建全表扫描 tag_votes
CREATE TABLE tag_counts (
  target_key TEXT NOT NULL,
  tag_id TEXT NOT NULL,
  n INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (target_key, tag_id)
);

CREATE TABLE reviews (
  id TEXT PRIMARY KEY,
  user_key TEXT NOT NULL,
  target_key TEXT NOT NULL,
  body TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','published','hidden','deleted')),
  client_event_id TEXT NOT NULL UNIQUE,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  moderation_note TEXT
);
CREATE INDEX idx_reviews_target_published ON reviews(target_key, status, created_at DESC);
CREATE INDEX idx_reviews_status_updated ON reviews(status, updated_at DESC);

CREATE TABLE review_reports (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  review_id TEXT NOT NULL,
  reporter_key TEXT NOT NULL,
  reason TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(review_id, reporter_key)
);

CREATE TABLE rate_limits (
  user_key TEXT PRIMARY KEY,
  window_day TEXT NOT NULL,
  day_count INTEGER NOT NULL DEFAULT 0,
  last_action_at INTEGER NOT NULL
);

CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
```

- 标签写入：`SELECT tag_id FROM tag_votes WHERE user_key=? AND target_key=?` → 算差量 → 同一 `db.batch` 里删/增 `tag_votes` + 对 `tag_counts` 做 `INSERT ... ON CONFLICT DO UPDATE SET n=n+1` / `n=n-1`（`n <= 0` 删除或保留 0）；不要用“读出计数再写回”的非原子方式，会并发丢失计数。
- `tag_counts` 与投票偶发不一致时，用人工/低频对账脚本 `GROUP BY` 重算；不要每次请求全量重算。
- 评价写入只插 `pending`；审核通过用管理员接口把 `status` 改 `published`，并刷新快照；编辑刚改回 `pending`，删除置 `deleted`（内容按需清空，保留审计 id 与时间；用户要求彻底删除时清 `body`）。
- `rate_limits` 只按 `userKey + UTC 日` 限流，不落 IP；需要 IP 级防护时交给 Cloudflare 边缘/WAF/Turnstile，禁止把 IP 写进 D1。
- D1 免费额度：每天 500 万行读、10 万行写、总存储 5 GB、单库 500 MB、最多 10 库；本项目估算万级用户也只有几十 MB。**任何全表扫描/缺索引都会把行读放大**，提交前用 `EXPLAIN QUERY PLAN` 检查 `idx_reviews_target_published` 命中。

#### 快照与发布

- 公开快照对象：`kojo/feedback.v1.json`（R2 key，`httpMetadata.contentType = application/json; charset=utf-8`），单文件、无指针层，节省一次请求；客户端校验 `schemaVersion`、长度上限后使用。
- 建议格式：

```json
{
  "schemaVersion": 1,
  "vocabVersion": 3,
  "generatedAt": "2026-12-17T12:00:00Z",
  "targets": {
    "kojo:9876351692": {
      "tags": [{ "id": "pure_love", "n": 12 }, { "id": "ntr", "n": 3 }],
      "reviewTotal": 8,
      "reviews": [{ "id": "uuid", "body": "纯文本", "createdAt": 1790000000000 }]
    },
    "link:kojo:9876351692:l9f2a1c3d4e5f": {
      "tags": [{ "id": "valid", "n": 5 }, { "id": "dead", "n": 1 }]
    }
  }
}
```

- 构建由 Worker Cron 触发（`scheduled` handler，建议 15 分钟一次；免费账号最多 5 个 Cron Trigger），失败保留上一版 R2 对象，绝不覆盖成半份。写入前做长度硬上限（`MAX_FEEDBACK_BYTES = 512 * 1024`）：当前 47 个资源、每目标最多 5 条最新已公开评价、正文最多 300 个 Unicode 码位，理论总量稳定低于上限；超限时构建失败告警，不静默截断评价。
- **Worker 免费档单次 CPU 只有 10 ms**：聚合尽量交给 D1 SQL（`GROUP BY`、`LIMIT`），Worker 只做拼装 + `JSON.stringify` + 1 次 R2 PUT。上线前在真实数据量下测 Cron CPU；若接近 10 ms，先把 Cron 降频（30 分钟）或把构建挪到 GitHub Actions（用 D1 HTTP API 导出），不硬扛超时。
- **R2 行读预算**：快照构建只读 `tag_counts`（≤47×标签数，几百行）与每目标 `LIMIT 5` 的已公开评价（走索引）；不要每次全量扫 `tag_votes`/`reviews`。上线后看 D1 行读曲线，超过免费日额度 70% 就降频/改为增量物化表。
- 客户端读取：`launcher_koujou_feedback_load` 由引擎拉固定地址 `https://eratw-android.asia/updates/kojo/feedback.v1.json`，本地缓存 TTL 12 小时；只在库页口上面板真正展开/进入详情时懒加载，不随应用启动联网；同一进程内 single-flight 防抖，失败保留旧缓存 + 本地状态。**失败事件不得触发重读**（避免过期缓存 + 失败回调形成无限刷新循环，沿用现有 `baka:koujou` 的修复原则）。
- 请求预算：现有目录刷新 2 次请求/12h；反馈快照按需 +1 次/12h，最坏约 6 次/天/日活用户（目录两次 + 反馈两次），免费 100,000 次/天仍可承载约 16k–33k 日活（取决于目录/反馈实际刷新次数）。监控 Workers 日请求超过 70% 时，再评估把反馈合入目录快照（双快照合并为单快照，保持 2 次请求/刷新），不在 P9 第一版改造目录发布链路。

### 22.5 Worker 接口契约

公开写接口挂在 `/kojo/feedback/...`，由独立 Worker `baka-launcher-content` 承接（2026-12-18 拆分后不再经过 `eratw-report-endpoint` 的 `REPORT_TOKEN` 校验），也不复用 `REPORT_TOKEN`；读快照走 `/updates/kojo/feedback.v1.json`（同 Worker 的 `handleContent`，背后为 `baka-content` 桶）。所有接口 `Content-Type: application/json; charset=utf-8`，请求体上限 4 KB，错误返回稳定 `code` + 玩家话，细节只进日志且不含正文/`installId`。

| 方法/路径 | 入参（JSON） | 行为 |
|---|---|---|
| `PUT /kojo/feedback/tags` | `{schemaVersion, installId, targetKey, tagIds[]}` | 校验目标存在、词表类目匹配、标签未退役、数量 ≤16；HMAC 取 `userKey`；差量更新投票与计数；幂等 |
| `POST /kojo/feedback/reviews` | `{schemaVersion, id, clientEventId, installId, targetKey, body}` | 校验长度/控制字符/无 URL；按 `id`/`clientEventId` 幂等插入 `pending` |
| `POST /kojo/feedback/reviews/:id/edit` | `{schemaVersion, installId, body}` | 仅作者本人；改正文并强制回到 `pending`，旧公开副本不再进入后续快照 |
| `POST /kojo/feedback/reviews/:id/delete` | `{schemaVersion, installId}` | 仅作者本人；置 `deleted`、清空 `body`（或按策略保留审计空壳） |
| `POST /kojo/feedback/reviews/:id/report` | `{schemaVersion, installId, reason}` | 记录举报，限频；达到阈值置 `hidden`/进入人工队列（阈值可配，不自动永封） |
| `GET /kojo/feedback/admin/pending` | Header `Authorization: Bearer <KOJO_ADMIN_TOKEN>` | 列出待审评价（管理脚本用，不暴露给启动器 UI） |
| `POST /kojo/feedback/admin/reviews/:id/status` | Header 同上，`{status, note?}` | 审核通过/隐藏/恢复；置脏标记，下一次 Cron 刷新快照 |
| `GET /updates/kojo/feedback.v1.json` | 无（既有 R2 直读） | 客户端读公开聚合快照；缺失/损坏时客户端退回本地缓存与本地状态 |

- 目标存在性校验：启动器提交的 `targetKey` 必须属于当前公开目录/词表允许的资源或链接；服务端缓存 R2 `kojo/kojo-catalog.v1.json` 的 targetKey 集合（isolate 内 10 分钟），写入时拒绝目录外 target；目录不可读时放行并由全局预算兜底；快照构建时再按目录与词表过滤一次（双保险）。
- 限频：同一 `userKey` 标签写入建议 ≤30 次/分钟、评价提交 ≤5 次/天；标签/评价写入都经过 `rate_limits` 计数（每次 1 行写）；超限 429 + `Retry-After`。限频是防误触/脚本，不是强安全边界；恶意流量靠 Cloudflare WAF/Turnstile 或临时关闭写入口。
- 全局写预算（2026-12-24）：`installId` 由客户端生成，换身份即可绕开 `userKey` 限频，故所有写请求额外过 `kojo_guard_windows` 的全局分钟（120）与全局日（5000）两层；超限分别 429 / 503。预算检查先读后判，超限路径不产生 D1 写；熔断后 isolate 内 30 秒直接短路。阈值可用 Worker 变量 `KOJO_WRITE_GLOBAL_PER_MINUTE` / `KOJO_WRITE_GLOBAL_PER_DAY` 覆盖。**不按 IP 计数**（见 22.6 隐私边界）。
- 写入行数有界：标签写入只重算"当前有票"的计数行（`tag_id NOT IN (SELECT ... FROM tag_votes)`），不再按词表规模删除/重插；单次写 ≈ 1（限频）+N（票 ≤16）+K（有票标签）。
- 定期清理（Cron，失败不阻断快照）：`tag_rate_windows` / `kojo_guard_windows` 保留 24 小时、`rate_limits` 保留 7 天；词表 `vocabVersion` 变化时按 `meta.tag_vocab_version` 只扫一次，删除 `tag_votes` / `tag_counts` 中已下线标签的残留。
- 关闭开关：Worker 变量 `KOJO_FEEDBACK_ENABLED` 或 `meta` 里的 `enabled=false` 时写接口返回 503、快照可继续返回旧数据或 `enabled:false`，客户端只读本地/隐藏投稿入口；保留运维止血能力。
- **部署风险**：`worker.js` 同时承载 Android 更新、错误上报、玩家统计与市场发布；新增路由必须补 `worker.test.mjs` 并在部署前跑全套既有测试。不得改动 `handleUpdates` 对 `player/`、`active/`、`market/` 的拒收逻辑，也不得改动 `/updates/` 的 Range/CORS 行为。

### 22.6 审核、反滥用与隐私

- **评价先审后发**：默认无自动化文本审核也能上线（或先接简单规则：拒绝 URL、超长、控制字符、重复刷屏）；审核通过前只有作者本机可见；管理员通过受令牌保护的脚本/接口批量处理；保留举报入口。
- **标签即时生效**：只允许白名单标签，重复点击幂等；同一用户对链接“有效/已失效”单选覆盖；不同用户计数累加。最低样本阈值（如 ≥3 人且“已失效”占比 ≥70%）才展示“疑似失效”，原始计数始终显示为参考，不直接隐藏链接。
- **正文安全**：服务端只做 `trim`、CRLF→LF、拒绝 NUL/控制字符与超过 300 码位/1800 字节；文档渲染用 React 文本节点，**禁止 `dangerouslySetInnerHTML`**；不允许 HTML/Markdown 链接自动跳转，检测到 `http://`/`https://`/常见网盘域名时直接 400 并提示删去链接（防止广告/钓鱼）。
- **匿名 ID 的边界**：不存邮箱/IP/UA；随机 `installId` 不是实名身份，不能阻止刷票，只能提高批量成本；客户端本地身份可被复制，故不把标签结果当安全结论；服务端按 `userKey` 限频，必要时加 Turnstile/Cloudflare 边缘限流。
- **隐私文案与路径**：评价框下方只放一句官方极简提示（如“公开展示，请勿填写个人信息。”）并进 `src/copy/zh-CN.library.json`；提供本机删除自己的评价、举报他人评价；管理端可彻底清空违规正文；日志、错误 DTO 不含 `body`/`installId`。
- **缓存延迟**：审核通过/下架后，快照最多等下一轮 Cron（≤15 分钟），客户端本地缓存最多 12 小时；UI 不承诺“秒级全网消失”。紧急内容通过 `enabled:false` 或发版再加客户端强刷；本地已缓存的旧文本无法立即从离线副本抹掉，需在文案与流程上接受这一边界。

### 22.7 Rust / 前端落点与命令面

新增模块 `src-tauri/src/engine/koujou_feedback.rs`（或并入 `engine/koujou.rs` 的独立子模块），严格保持 `UI → host → engine → core`：

- 路径：`LauncherLayout::koujou_data_dir()`、`koujou_identity_file()`、`koujou_feedback_local_file()`、`koujou_feedback_cache_file()`；写入全部 staging/原子替换，读损坏文件按空状态处理并保留坏文件 `*.corrupt` 便于排查，不崩。
- 引擎职责：匿名 ID 生成/读取；本地文件 schema 校验与读写；固定 URL（不接收外部 URL）；`reqwest` 4/10 s 超时、响应体 ≤512 KB、拒收非 https；聚合快照解析/词表匹配；本地+远端合并；outbox 退避重试；事件 `baka:koujou-feedback`（成功才通知 UI 重读，失败只报告状态）。
- 命令面（加入 `host/commands/mod.rs` 的 `COMMAND_NAMES` 与 `lib.rs` 的 `invoke_handler`，同步跑 `command_surface_never_takes_a_target_path`）：
  - `launcher_koujou_feedback_load(instance_id, force?)`：返回快照 + 本地覆盖层（含本机标签、待审评价、缓存时间、词表）。
  - `launcher_koujou_feedback_set_tags(instance_id, target_key, tag_ids)`：校验后先写本地并排队，返回本地状态；不因网络失败阻塞点击。
  - `launcher_koujou_feedback_submit_review(instance_id, target_key, body, client_review_id?)`：先落本地草稿/队列，后台提交，返回本地评价 ID/状态。
  - `launcher_koujou_feedback_edit_review(instance_id, review_id, body)`、`launcher_koujou_feedback_delete_review(instance_id, review_id)`、`launcher_koujou_feedback_report_review(instance_id, review_id, reason)`（可选 v1 先做删除与举报）。
  - 命令只接收实例 ID、目录中的资源/链接标识、词表 tag id 与文本，不接受 URL/落点/任意 JSON 文件路径。
- 前端 `KoujouPanel.tsx`：
  - 资源卡片保持现有固定滚动区/下滑加载/折叠/详情；卡片底部只读展示 Top 3 标签计数（来自合并后快照），点击卡片进入详情才有编辑入口，避免卡片过密。
  - 详情弹窗：按当前类目渲染标签组（单选/多选、计数、本机选中态），链接行渲染“有效/已失效”与“疑似失效”提示；下方“评价”区显示已公开评价（最多展示快照中的 5 条 + 总数）、本机待审核/失败状态、输入框（最多 300 字、纯文本、字数提示）、提交按钮；编辑/删除自己的评价前需确认（或 inline 操作），文案全部进 `zh-CN.library.json` 并通过 `pnpm copy:export` 与 `check:copy-style`。
  - 性能：快照只加载一次放进面板 state，`memo` 保持现有卡片不因输入评价整页重渲染；`useDeferredValue` 搜索不变；不新增全局轮询，只用现有事件 + 手动刷新。
  - mock/dev：`src/dev/koujouMock.ts` 补 `feedback-schema` 与 `feedback.v1.json` 夹具；`src/dev/mock.ts` 补新命令默认响应；`fail-reads` 场景失败反馈读取但目录仍可展示（验证解耦）。

### 22.8 踩坑点与防线（逐项）

| # | 坑 | 后果 | 防线 |
|---:|---|---|---|
| 1 | 匿名 ID 被当账号 | 重装/清数据丢编辑权；被复制后无法防刷 | 明确不承诺找回；本地持久目录不是缓存；限频+边缘防护；不存邮箱/IP |
| 2 | 词表 ID 改动/复用 | 旧客户端误解标签，统计数据串义 | `id` 永不复用；`retired` 下线保留历史；`vocabVersion`；未知 ID 丢弃 |
| 3 | 链接 URL 变化/带 `pwd` 参数 | 误删 query 导致链接失效；URL 变化导致票丢失 | 导出时算 `linkId`；只做最小规范化；URL 变更为新链接，不跨目标迁移 |
| 4 | 资源与链接目标混用 | “有效/已失效”标到整帖，误导 | `targetKey` 区分 `kojo:`/`patch:`/`link:`；词表按目标类目绑；服务端拒绝错类目 |
| 5 | 计数并发读改写 | 并发丢增量，标签计数长期偏差 | `tag_votes` 差量 + `tag_counts` 原子 UPSERT；同批事务；低频对账任务 |
| 6 | D1 行读放大 | 免费 5M 行/天被 Cron 扫表打爆 | 聚合表 + 索引 + `LIMIT`；上线前 `EXPLAIN` 与真实数据压测；70% 阈值降频/物化 |
| 7 | Worker 10 ms CPU 限制 | Cron 构建超时/失败，快照不更新 | SQL 聚合、快照 ≤512 KB、每目标 ≤5 条；先测真实 CPU；超限降频或挪 Actions；失败保留旧快照 |
| 8 | 额外快照请求吃 Workers 日额度 | 免费 100k/天提前耗尽，Android 更新被 1027 拒绝 | 单文件直读不指针；TTL 12h 懒加载；事件失败不回读；70% 阈值评估合并单快照 |
| 9 | 失败重试风暴/重复提交 | 请求刷爆、重复评价/重复计数 | 成功事件才触发重读；outbox 指数退避+抖动；429 遵守 `Retry-After`；客户端 UUID+唯一索引幂等 |
| 10 | 已公开评价被编辑绕过审核 | 审核后改正文注入垃圾/违规内容 | 编辑一律退回 `pending`，旧正文从快照撤下；删除清正文 |
| 11 | 文本长度口径不一致 | JS 按 UTF-16、Rust 按字节/字符不一致，客户端能过服务端拒或被绕过 | 服务端以 Unicode 码位 + UTF-8 字节双上限；客户端同样口径；换行规范化；控制字符/URL 拒绝 |
| 12 | XSS/HTML/Markdown/链接注入 | 评价变成钓鱼入口或破坏 UI | React 文本节点渲染，禁 `dangerouslySetInnerHTML`；禁自动链接；拒绝 URL/HTML；不拼接 DOM |
| 13 | 链接失效被少数票绑架 | 恶意/误操作把可用链接盖成失效 | 单选覆盖、最低样本阈值、只提示“疑似失效”；不自动隐藏/阻断打开 |
| 14 | 审核/下架延迟误判 | 管理员以为已全网删除 | 快照 15 分钟内更新、客户端缓存 12h；紧急开关 `enabled:false`；文案不承诺秒删 |
| 15 | 共享 Worker 改动回归 | Android 更新/错误上报/统计被打断 | 新路由独立前缀并置于令牌门之前；全套既有 `worker.test.mjs` 必须通过；部署可回滚；生产先灰度验证 `/updates/` |
| 16 | 运维密钥/日志泄漏 | `KOJO_ADMIN_TOKEN`/`KOJO_ID_SALT` 或评价正文进日志 | Secret 只放 Worker secret；管理接口独立令牌；日志只记错误码/计数；错误 DTO 不含正文/installId |
| 17 | R2 快照损坏/构建半成品 | 客户端解析失败或展示半份评价 | 先完整构建并校验 schema/大小，再一次 PUT 原子覆盖；失败保留上一版；客户端损坏时回退本地缓存 |
| 18 | D1 数据误删/迁移失败 | 评价与标签丢失不可恢复 | 迁移脚本入仓库、只向前迁移；D1 Time Travel 免费 7 天恢复窗口；重要操作前导出；不接未审批的破坏性 SQL |
| 19 | 本地文件损坏/版本旧 | 身份丢失或合并冲突 | 每文件带 `schemaVersion`；损坏隔离为 `.corrupt` 后重建但提示不再可编辑旧评价；合并规则固定为本地覆盖层优先 |
| 20 | 免费额度无监控 | 超额后 R2 扣费或 Worker 1027 停服 | Cloudflare 面板/日志监控 Workers 日请求、D1 行读/写、R2 A/B；70% 告警阈值；先降频/合并快照/挪构建，再考虑付费 |
| 21 | 词表来源耦合目录发布 | 只更新目录没更新词表，客户端标签错位 | `feedback-schema.v1.json` 与目录同批导出、同版本校验；内置种子兜底；缺词表时只读本机状态 |
| 22 | 跨端字段序列化差异（Rust snake_case / JS camelCase） | 命令入参或快照字段对不上 | DTO 全部 `serde(rename_all = "camelCase")`，与 TS interface 同名字段；单测覆盖 round-trip；mock 与真实 DTO 同形 |

### 22.9 施工顺序与验收

| 阶段 | 内容 | 验收 |
|---|---|---|
| P9-0 | 目录导出补 `linkId`；新增 `feedback-schema.v1.json`（导出/内置种子/Workflow） | 导出文件字节稳定；链接凭 `linkId` 可复现；旧目录字段不破坏 |
| P9-1 | Worker：D1 schema/迁移、写入/编辑/删除/举报/管理接口、限频与校验、D1 测试 | `worker.test.mjs` 全绿；未知标签/越权编辑/重复提交/文本超限/URL 注入均被拒；既有 Android 接口回归通过 |
| P9-2 | Worker Cron 聚合快照 → R2 `kojo/feedback.v1.json`；`worker.test.mjs` 覆盖构建与失败保留 | 测试写入后快照含对应计数/仅 published 评价；空库可生成合法快照；R2 内容类型正确；Cron CPU/行读有实测记录 |
| P9-3 | Rust `engine/koujou_feedback` + 本地身份/缓存/outbox + host 命令；mock 夹具 | `cargo test --lib`；命令面测试通过；离线写标签/评价不报错且重连补发幂等；快照损坏回退本地缓存 |
| P9-4 | 前端详情标签/评价 UI、本机状态、举报/删除、文案 | `pnpm build`、`pnpm copy:export`、`check:copy-style`；人工展开资源详情可打标签、提交评价并在本机显示待审核 |
| P9-5 | 上线标签先开、评价后开（先审后发）；监控 7 天 | 手动审核通过后 15 分钟内快照出现评价；免费额度各指标 <70%；关闭 Worker 写入口时目录面板仍正常 |

**验收清单（人工）**
1. 打开库页 → 展开“口上资源” → 进入某条口上详情，应看到当前类目标签与计数；点击后立即高亮并写入本机，断网重启仍保留。
2. 在详情写一条评价提交：本机显示“待审核”，其他设备暂不可见；审核通过后重新拉取快照可见，且正文只按纯文本显示。
3. 打开“已失效”投票的链接目标，未达到样本阈值时只显示计数，不出现“疑似失效”强提示，也不阻断“打开”。
4. 断网/接口 500/429 时：列表没有无限重试请求，目录仍能读取，本地草稿仍在；恢复后最多补发一次成功。

### 22.10 部署与运维备忘

- 新资源准备：`wrangler d1 create baka-kojo-feedback`（免费 1 库）→ 将 database_id 写入 `wrangler.toml` 的 `[[d1_databases]]`（binding `KOJO_DB`）→ 执行迁移 SQL → `wrangler secret put KOJO_ID_SALT` / `KOJO_ADMIN_TOKEN` → 部署 Worker（保留现有 `/updates/`、`/report`、`/site` 路径与绑定）→ 首次触发快照构建。
- 本地凭据与 R2 发布仍走仓库外 `local.r2.properties`/环境变量；不把 D1 id、secret、token 写入客户端或 Git。
- 回滚：Worker 版本回滚保持旧 D1 schema 向后兼容（新增表/列只加不删）；快照构建失败自动保留上一版；客户端功能开关/内置种子可停留在“仅本地标签”模式。
- 本方案不涉及邮箱登录、账号、跨设备同步；若未来引入可选绑定，另在本节追加并保持“匿名可用”不变量。

## 23. 前端资源热更（2026-12-22 裁定）

前端热更只替换 `dist`（HTML/JS/CSS/图片），不升级原生 exe、不改版本号；原生/依赖/权限变更仍走版本发布。

- **信任锚**：客户端内置官方 ed25519 资源公钥（`engine/assets.rs::BUILTIN_TRUST_KEYS`，signer id `baka-official`），启动时 `ensure_builtin_trust` 幂等登记到 `<数据根>/webview-assets/trusted-keys.json`，保留已有自定义公钥。资源包验签、逐文件 BLAKE3、禁可执行后缀与安装闸不变（fail-closed）。
- **版本线闸门**：热更版本只能是 `<原生版本>` 或 `<原生版本>.<单一纯数字热修号>`（如 `0.1.18.1`），边界按 `.` 对齐。启动解析（`resolve_active_for_version`）、`baka://` 协议、状态查询与手动安装共用同一闸门；生产后台检查也拒绝别线指针且不下载。原生升级后上一版本线的热更目录不被加载，回落内嵌 `dist`，避免新旧外壳/前端错配；`pending_version` 同时校验热更目录/清单/签名真实可解析。
- **发布**：`release.yml` 在标签发布时用 `BAKA_ASSETS_SIGNING_KEY`/`BAKA_ASSETS_SIGNER` 签包（私钥只经 env 传入，不进命令行参数），zip 上传自有内容 CDN `https://eratw-android.asia/updates/packages/web-assets-<version>.zip`，`latest-web.json`（`schemaVersion/version/url/sha256/publishedAt`）指向 CDN 并留在 Release 资产；发布清单 `latest.json` 仍指向 CDN 安装包。
- **纯前端热修**：`.github/workflows/web-hotfix.yml`（`workflow_dispatch`，输入 `hotfix` 单个正整数）以当前 `tauri.conf.json` 原生版本为基，要求该版本已有正式 Release，产出 `<base>.<hotfix>`，通过 `publish-web-pointer.mjs --previous` 强校验严格高于该 Release 既有指针版本（预检与最终生成各一次）后上传 CDN 并覆盖 `latest-web.json`。不需要重新打包安装包或改版本号。首次可用热更的原生版本为 `0.1.18`（旧二进制无内置信任锚，无法获得该能力）。
- **客户端生效**：窗口就绪后后台检查 `latest-web.json`（6h TTL）；默认指针先取本原生版本 tag（`v<version>`）的钉死指针，再按正式 tag 顺序（每 tag 内镜像竞速），最后回退 `releases/latest`。下载校验后切 `current.json`，下次启动生效；运行中不 reload。