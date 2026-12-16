# AGENTS.md — Baka Launcher 工作准则

> 本文件是人（贡献者）与 Agent 的最高行为准则。产品与架构事实以 `DESIGN.md` v2.0 为准；本文件管“怎么做、怎么验、怎么提交”。
> 改本文件必须单独 commit，并写明理由。

---

## 0. 一句话与仓库地图

**Baka Launcher 是 era 系游戏启动器：把公开链接变成可启动、可校验、可回滚的本地实例。首发 eraTW + Emuera，数据模型按工坊、多游戏、Kotera 的最终形态定死。**

| 位置 | 内容 |
|---|---|
| `AGENTS.md` | 本文件：铁律、测试准入、命令、提交纪律 |
| `DESIGN.md` | 施工设计 v2.0：领域模型、存储、运行时、工坊、性能预算、阶段验收 |
| `README.md` | 面向使用者的简介、构建与运行入口 |
| `src/` | React 19 + TypeScript 壳 |
| `src/copy/zh-CN.json` | 玩家可见文案的唯一来源 |
| `src-tauri/` | Rust 单 crate：`core` / `engine` / `host` / `platform` / `games` |
| `tools/` | 可复用脚本；一次性输出不入仓 |
| `baka-launcher`（用户级 Skill，仓库外） | 本机发布密钥、证书、更新密钥、加密备份与恢复规则；签名/发布前必读 |

必读顺序：本文件 → `DESIGN.md` 相关章节 → 最近 `git log -- <path>`。不要凭记忆改架构。

### 本地发布 Skill（仓库外）

- 用户级 Skill **`baka-launcher`** 记录本机密钥目录、代码签名证书、Tauri 更新密钥、加密备份与恢复步骤；不在 Git 仓库内，换机/换环境可能不存在。
- 涉及代码签名、发布密钥、密钥备份/恢复、安装包签名时，先读该 Skill，再动手。
- 仓库内只保留规则与相对位置；不写私钥、密码、证书导出、备份归档或本机绝对路径。Skill 不存在时先问用户，不自行生成或假定密钥材料。

### 发布与更新（仅对 Agent / 维护者）

面向使用者的 `README.md` 不放本节：安装包签名、更新密钥、secret 属于仓库外信息，只有本文件和用户级 Skill 能出现。

- 自更新走 GitHub Releases 公仓资产，客户端用内置公钥验签（`engine/update/keyring.rs`），签名不匹配不安装。清单发现走 `releases.atom`：只认 `vX.Y.Z` 正式版 tag，按版本号倒序，清单地址钉到具体 tag（`releases/download/<tag>/latest.json`）。`releases/latest/download/latest.json` 只作兜底——GitHub 的 latest 是「仓库最近一次非草稿、非预发布发布」，同仓的运行时包等非版本 Release 会把它顶走（2026-12-16 `runtime-era-electron-5.1.0`），依赖它的旧客户端会 404 并误报「已是最新」。新发非版本 Release 用 `gh release create --latest=false`，别抢 latest。
- 推 `v*` 标签触发 `.github/workflows/release.yml`：`node scripts/version.mjs check --tag <tag>` 校验三处版本一致 → `tauri-action` 出草稿 Release（NSIS 安装包 + `.sig` + `latest.json`）→ `scripts/publish-manifest.mjs` 注入灰度/最低版本/拉黑 → `gh release upload latest.json --clobber`。**草稿先验再手动发布**；`latest.json` 必须在正式（非草稿、非预发布）Release 里，`releases/latest` 才解析得到。
- 仓库 secrets（值在仓库外密钥目录，见用户级 Skill；不进 Git、不进 README）：`TAURI_SIGNING_PRIVATE_KEY`（`updater/baka-launcher.key` 全文）、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`（`updater/password.txt`）。前端热更包另需 `BAKA_ASSETS_SIGNING_KEY`（secret）+ `BAKA_ASSETS_SIGNER`（variable），缺省则跳过且不阻断发版。灰度策略走仓库 Variables：`BAKA_ROLLOUT_PERCENT` / `BAKA_MIN_VERSION` / `BAKA_BLOCKED_VERSIONS`。
- 没有 CI 时本机发（密钥目录路径读用户级 Skill，不写进仓库）：

```powershell
& "<密钥目录>\load-release-env.ps1"      # 载入更新私钥到当前 PowerShell
pnpm tauri build                          # 产出 exe + exe.sig，落在 src-tauri\target\release\bundle\nsis\
node tools/latest-json.mjs --version <x.y.z> --tag v<x.y.z>
gh release create v<x.y.z> --draft "<nsis 目录>\*.exe" "<nsis 目录>\*.sig" "<nsis 目录>\latest.json"
```

---

## 1. 架构铁律（违反即返工）

1. **依赖单向**：`UI → host → engine → core`。`core` 不 import `tauri`、`rfd`、`windows-sys`，必须能在无桌面环境 `cargo check`。
2. **宿主零游戏知识**：游戏探测、目录布局、启动差异只能进 `games/<id>/` 与 `GameDefinition`；`core/engine/host` 不出现具体游戏名。
3. **Base 只读**：`BaseInstall` 建立后不再写。所有写只允许落 `overlay/`、`saves/`、`compiled/`、`logs/`、`transactions/`。
4. **覆盖硬链接前必须 unlink**：禁止在基座硬链接上原地写；这是保护原游戏目录的底线。
5. **命令只认 ID**：不接受任意目标路径；写域外只走“原生对话框 + 同一 Rust 命令内写盘”。
6. **持久化对象带 `schemaVersion`**：迁移幂等；不静默改字段含义。
7. **运行时走 `RuntimeDriver`**：驱动只描述**宿主形态**（`RuntimePlan::Process` / `InProcess`），怎么承载归 `engine`；Emuera、Kotera、外部运行时都是驱动。不许在宿主里写 `if exe` 或 `if 平台` 分支；`core`/`engine` 生产路径不许出现 `#[cfg(windows)]`，平台事实只能落在 `platform/`（详见 `DESIGN.md` §19）。
8. **不做 OS 容器**：不做 Windows Sandbox、VHDX、Hyper-V、ProjFS 作为运行前提；隔离是目录分层。
9. **工坊包必须有来源**：官方索引/包签名校验；包内禁止 exe/dll；未签名包不静默直装。
10. **重试与回滚必须可证明**：不能验证“修好了”的自动修复不许做，改成一条确定指引。

---

## 2. 产品与 UI 规范

- 玩家可见文案**全部**放 `src/copy/zh-CN.json`；组件里不写中文字面量。
- 文案风格：官方、正式、简洁、易懂。不写冗余提示、不说教、不解释启动器内部概念。
- 新增文案必须能通过 `pnpm copy:export` 导出；导出物 `copy/` 不入仓。
- 错误面：一句玩家话 + 一个动作；原始错误只进折叠的“技术详情”。
- 不弹信任确认框：实例创建/启动由宿主自动登记 exe 哈希；变化时后台重算。
- 一个屏幕只有一个主操作；安装、更新、修复都进任务中心，不用模态窗堆流程。
- 不做 1.5 s 全局轮询；进程与任务用事件驱动，窗口聚焦时 reconcile 一次。
- 视觉只在“按下/启动”瞬间使用 Sakuga；不做整站皮肤、不做毛玻璃堆叠。

---

## 3. 性能规范

- 预算见 `DESIGN.md` §13；性能改动必须给出改前/改后读数，不接受“感觉更快”。
- 启动路径不扫全树、不联网、不建清单；只读实例摘要与 exe 元数据。
- 大文件/大目录哈希走 BLAKE3 + Rayon；不在 IPC 线程做哈希、解压、复制。
- 日志在 Rust 侧解码，按 64 KB 文本页返回；禁止 base64 放大。
- 列表只回摘要；清单、日志、文件列表分页；单次 IPC ≤256 KB。
- 进度事件 10 Hz 合并；取消在块边界生效；禁止裸 `spawn` 无限开线程。
- 新增依赖前先问：是否能用现有栈完成；引入大依赖必须说明启动/内存/包体影响。

### 3.1 网络与代理（Clash）

本机外部网络走 Clash for Windows，混合 HTTP 代理为 `http://127.0.0.1:7890`。代理只对当前命令生效，不改 Clash 配置、系统代理或 TUN。

```powershell
$env:HTTP_PROXY='http://127.0.0.1:7890'
$env:HTTPS_PROXY='http://127.0.0.1:7890'
$env:ALL_PROXY='http://127.0.0.1:7890'
$env:NO_PROXY='localhost,127.0.0.1,::1'
```

- 每条新 shell 都要重新设置；不要把代理写进 `.env`、`Cargo.toml`、`package.json` 或提交记录。
- 本地地址必须绕过代理：`localhost` / `127.0.0.1` / `::1` 已在 `NO_PROXY`；`curl` 访问本地显式加 `--noproxy '*'`。
- Git 已配置 `http.proxy=http://127.0.0.1:7890`；推送前用 `git config --global --get http.proxy` 确认。只有端口变化才改，不要重复写进仓库配置。
- `pnpm install`、`cargo fetch`、`cargo test` 需要外网时，在同一 PowerShell 进程先设上述四个变量。`pnpm` / `npm` 当前没有持久 proxy 配置，不要用 `pnpm config set proxy` 污染全局。
- 连通性检查：

```powershell
Get-NetTCPConnection -LocalPort 7890 -State Listen
curl.exe -x http://127.0.0.1:7890 -I https://github.com
curl.exe --noproxy '*' -I http://localhost:1420
```

- Clash 未启动或端口不通：停下并报告阻塞；不要为过闸改系统代理/TUN，也不要把网络型测试从 `#[ignore]` 改成默认测试。

---

## 4. 测试准则（严格准入，不设数量指标）

### 4.1 原则

测试是保险，不是产出。**本仓库不设测试/源码比例、覆盖率、测试数量、单测行数、单 commit 行数、文档/源码比例等数字指标；测试是否值得写只看它锁住的风险，不看数量。**

严格体现在准入，不体现在堆量：

- 没有具体风险的测试不写。
- 能用类型系统、编译器、现有测试挡住的，不重复写。
- 不允许为了“可测试”改生产结构。
- 不允许用脚本、验证报告、密集日志替代测试。

### 4.2 必须写测试的风险

改动触及以下任一“静默失败”面，必须有一个最小测试锁住：

- 身份与哈希：清单树哈希、文件排序、BLAKE3/SHA-1 口径、编码差异。
- 路径与写域：zip slip、相对路径逃逸、Base/overlay 边界、硬链接覆盖前 unlink。
- 回滚与事务：overlay 事务失败恢复、基座切换、存档回滚不碰游戏文件。
- 状态机：安装 `resolve→…→commit`、进程启动/停止/退出原因分类、任务取消。
- 迁移：`schemaVersion` 升级幂等、旧字段兼容、旧信任记录升级。
- 契约：工坊包签名/依赖/冲突解析、catalog 字段漂移、命令面不接受任意路径。
- 已发生的静默 bug：修复时必须补一个回归测试；如果已有测试能覆盖，则不重复。

### 4.3 不该写测试

- 一行 getter、`is_alive()`、纯展示映射、显而易见的 `Option` 分支。
- UI 布局、颜色、动画、React 组件快照。
- 依赖真实网络/真实游戏语料才能成立的默认测试；这类只能 `#[ignore]` + 环境变量。
- 为了覆盖率补的不可达分支、为了“正常/空/边界”凑数的三连测。
- 测自己刚写的 mock、测测试辅助函数。

### 4.4 写法

- 一个测试只证明一件事；测试名或首行注释写清风险句：
  `// 风险：覆盖基座硬链接前未 unlink，会改坏原游戏目录`
- 只测公开行为与不变量，不测私有实现；不 mock 本仓库模块。
- 用临时目录与夹具，不写用户 `%APPDATA%`，不依赖时钟/随机/语言环境。
- 进程测试用有上限的轮询，不用裸 `sleep` 赌时序。
- 真实网络/真实语料测试必须 `#[ignore]`，默认套件零网络、零游戏数据。
- 测试代码只在保护风险时存在；风险消失就删，不保留“以后可能有用”。

### 4.5 已有测试

- 可以运行；不得修改/删除/跳过/重写已有测试来让实现“通过”。
- 接口变更导致已有测试失败：先报告失败内容与原因，等指示；不许改测试绕过。
- 测试数量不是 KPI；数量下降不等于质量下降，数量上升也不等于更可靠。

### 4.6 需要测试但没被批准

不写。回复末尾列“建议测试点（待确认）”，每条一句话说明风险，交给用户决定。

### 4.7 完成的定义

任务完成 = 以下同时成立：

1. 事先声明的验证命令全部退出码 0。
2. `git diff --stat` 只包含事先声明的文件；没有顺手重构。
3. 给出一个人工验收点（“打开 X 应看到 Y”）。
4. 性能相关改动给出改前/改后读数。
5. 新增代码不引入新的编译 warning。

不是“覆盖率多少”、不是“测试写了几个”、不是“看起来很健壮”。

### 4.8 开工前声明

```text
计划改动：文件清单
风险：这次改动最可能静默坏掉的一件事
验证命令：...
人工验收：...
```

实际范围明显超出声明 → 停下来报告，不默默扩张。

---

## 5. 验证矩阵

```powershell
pnpm install

# 前端 / 文案
pnpm build                 # tsc --noEmit + vite build
pnpm copy:export           # 导出全部玩家文案到 copy/zh-CN.json

# Rust
cargo check --manifest-path src-tauri\Cargo.toml
cargo test  --manifest-path src-tauri\Cargo.toml --lib

# 真实语料冒烟（默认 ignored；路径按本机实际）
$env:BAKA_SMOKE_GAME='D:\Game\eratw\eratw-sub-modding-eratw4.980-260326-SANYOUSEI(PC)'
cargo test --manifest-path src-tauri\Cargo.toml --lib smoke_real_eratw_launch -- --ignored --nocapture

# 桌面开发 / 打包
pnpm tauri dev             # 端口 1420，strictPort
pnpm tauri build           # NSIS
```

按改动类型取舍：

| 改动 | 必跑 |
|---|---|
| 纯文档 | `git diff --check`；确认链接/命令仍准确 |
| 前端 / 文案 | `pnpm build`；`pnpm copy:export`；点一遍受影响界面 |
| Rust 纯逻辑 | `cargo test --lib`；触及身份/回滚/路径时跑对应测试 |
| 进程 / 启动 | `cargo test --lib` + 真实语料冒烟 + 一次真机启动 |
| catalog | fixture 测试 + 一次 live ignored 抓取 |
| schema / 迁移 | 迁移测试 + 旧数据夹具；启动不阻塞 |
| 打包 / Tauri 配置 | `pnpm tauri build`；安装包启动一次 |

### 5.1 调试回路（CDP，不用合成鼠标）

`tools/debug.mjs` 把 WebView2 的 DevTools 协议接到命令行：`run` 起**已构建的 release exe** 并挂 CDP，之后按选择器点击、由渲染器自己截图、从 IPC 读窗口状态。

合成鼠标（`SetCursorPos` + `mouse_event`）和全屏抓图猜像素**不进验收流程**：它慢，而且会把「按钮被标题栏拖动区吃掉」这种纯逻辑 bug 判成「动画没生效」。

```powershell
node tools/debug.mjs run                                                  # 起 target\release\baka-launcher.exe，--exe 指定别的
node tools/debug.mjs state                                                # 前端（主题/覆盖层/按钮）+ 宿主（最大化/最小化）
node tools/debug.mjs film .baka-debug\f --frames=14 --interval=25 --click=.win-btn --index=1
node tools/debug.mjs shot .baka-debug\bar.png --selector=.topbar          # 元素特写
node tools/debug.mjs trace 5                                              # console 与异常，不重载
node tools/debug.mjs log 20                                               # 宿主 blog! 日志（stderr → .baka-debug\run.log）
node tools/debug.mjs stop
```

- 动效验收看 `film --click` 的帧：帧上有形变就是真的播了。
- 「真的最小化了」只认 `state.host.minimized`；页面的 `visibilityState` 在 WebView2 里即使窗口被吸进任务栏也一直是 `visible`。
- 真鼠标只用来验**系统级**输入路径（拖动标题栏、从任务栏还原），一次为限，不当回归手段。

---

## 6. Git 与文档纪律

- 远端固定 `https://github.com/Poboking/baka-launcher.git`；**push 前先 `git remote -v`**，禁止推到 kojo 或其他仓库。
- `main` 是主干；多 agent/长任务用短命分支 `b/<agent>/<MMDD>-<slug>`，rebase 后合回；不改写已公开历史，不 force `main`。
- 一个 commit 一件事；提交信息用中文 Conventional Commits：
  `feat(engine): 安装状态机与原子提交`
  正文写“为什么/迁移影响”，不复述 diff。
- 逐文件 `git add`；不用 `git add -A` 兜底。不提交 `node_modules/`、`dist/`、`target/`、`copy/`、日志、游戏语料、构建产物。
- 发布密钥、证书、密码和加密备份归档只在仓库外；不建密钥私仓，不提交 `.pfx`、`.key`、`password.txt`、`*.7z`。
- 文档只有三份：`DESIGN.md`（架构/验收）、`README.md`（使用/构建）、本文件（规则）。不写批次 log、总结报告、验证报告；历史交给 git。
- `DESIGN.md` 只在决策变化时改，改一节算一节；实现与文档冲突且实现正确时，同步一行，不重写全文。
- 代码注释写“为什么/不变量”，不写“这行做了什么”。

---

## 7. 代码风格

**Rust**

- 单 crate；模块按 `core/engine/host/platform/games` 落，不拆 workspace。
- `cargo fmt` 为准；新增代码不新增 clippy warning；触及模块的 warning 顺手清。
- 外部输入（路径、zip、JSON、包清单）一律 `Result`，禁止 `unwrap()` / `expect()`；测试代码可用。
- 路径用 `PathBuf` 与 `strip_prefix`/`join`，不拼字符串；所有相对路径先校验无 `..`、无绝对前缀。
- 错误用稳定 `code` + 玩家文案表；Rust 原始 message 只作技术详情。
- 状态变更先 staging 后原子替换；不在目标目录里“边写边删”。

**TypeScript / React**

- `strict` 为准；边界数据用显式 interface，不用 `any` 逃逸。
- 组件只做视图与交互；文件系统、哈希、进程一律走命令。
- 文案只从 `src/copy` 取；新增 key 同时更新导出。
- 列表 >60 才虚拟化；进度只订阅任务 store，不重渲染整页。

**命名**

- 领域词固定：`BaseInstall`、`Instance`、`Overlay`、`ContentLock`、`RuntimeRef`、`Session`、`Snapshot`、`Transaction`、`Finding`。
- 不用“容器”指代目录分层；UI 不出现 overlay/事务等内部词。

---

## 8. 禁止事项

| 禁止 | 依据 |
|---|---|
| 在 `core` 里 import `tauri`/`rfd`/`windows-sys` | §1.1 |
| 在宿主写具体游戏名/路径规则 | §1.2 |
| 直接写 `games/` 或 `BaseInstall` | §1.3 |
| 在硬链接上原地写 | §1.4 |
| 命令接受任意目标路径 | §1.5 |
| 无 `schemaVersion` 改持久化字段 | §1.6 |
| 引入 OS 容器/VHDX 作为运行前提 | §1.8 |
| 无签名包静默直装 / 包内带 exe、dll | §1.9 |
| 组件里硬编码中文文案 | §2 |
| 启动时全量扫盘 / 全量校验 | §3 |
| 用脚本、验证报告、密集日志替代测试 | §4.1 |
| 为测试改生产结构、加 test-only 构造器 | §4.1 |
| 改已有测试让实现通过 | §4.5 |
| 覆盖率/测试数量当 KPI | §4.1 |
| 顺手重构无关文件 | §4.7 |
| `git add -A`、force `main`、推错仓库 | §6 |
| 提交构建产物、日志、游戏语料 | §6 |
| 提交密钥/证书/密码/加密备份，或为密钥新建私仓 | §6 |

---

## 9. 不确定时

| 情况 | 默认做法 |
|---|---|
| 架构边界拿不准 | 先读 `DESIGN.md` 对应节；仍不清就停下问，不猜 |
| 想加测试 | 先写风险句；写不出就不写，列“建议测试点” |
| 想加依赖 | 先证明现有栈做不到；说明启动/内存/包体影响 |
| 想改 UI 文案 | 只改 `src/copy/zh-CN.json`，跑导出 |
| 发布/签名/备份路径拿不准 | 先读用户级 `baka-launcher` Skill；没有就停下问，不猜 |
| 想改持久化字段 | 先升 `schemaVersion` + 迁移 + 旧夹具 |
| 性能拿不准 | 先埋点拿读数，再决定是否优化 |
| 工坊/运行时接口拿不准 | 以 `DESIGN.md` 的包格式与 `RuntimeDriver` 为准，不另起协议 |
| 拿不准 | 问。一次提问低于一次返工 |
