# BaKa 启动器 · 技术栈与概念设计

> 设计稿 v1.1 · 2026-12-07（技术栈已对齐当日 npm / crates.io 最新稳定版，见 §3.1）· 执行入口见 §9
> 一句话：**wiki 是后端，极狐 hub 是分发层，BaKa 是把"链接"变成"能跑的游戏 + 可回滚的存档 + 能定位的报错"的执行端。**

---

## 1. 名字与基调

BaKa（ばか）——把玩家最容易踩的坑做成一次点击。名字轻，界面必须稳：玩不了的时候，它是唯一给出确定下一步的东西。

视觉基调：**书库**，不是管家软件。封面网格承担 90% 的视觉重量，界面其余部分退到背景里。强调色只有一枚，只出现在"能跑 / 坏了"和主按钮上。

---

## 2. 边界

| 做 | 不做 |
|---|---|
| 索引 era 宇宙 wiki 的 release 链接（catalog） | 托管、镜像、二次分发游戏本体 |
| 三载体安装 + 内容身份校验 | 内置浏览器 / 网盘客户端 |
| 四级自愈，A 级静默、D 级给步骤 | 成就系统 / 社区动态 / 好友 |
| 多实例并存 + 存档时间线 | 替玩家改系统语言、自动加杀软白名单 |
| 启动、进程树、日志、可玩判据 | 赌"启动成功"而不验证 |
| 报错定位并深链到 kojo-editor | 在启动器里重写一个 ERB 分析器 |

**一条产品铁律**：所有自动化都必须"能证明自己修好了"，不能证明的就不做，改成给玩家一条确定的指引。

---

## 3. 技术栈（定版）

| 层 | 选型（2026-12-07 实测最新） | 理由 / 禁则 |
|---|---|---|
| 壳 | Tauri **2.13.0**（crate + CLI + API 同版）+ tauri-build **2.8.0** | WebView2 随系统；不引 Electron |
| 运行时 | Rust **stable 最新**（本机 1.99.0，开工前 `rustup update stable`），edition 2024 | 不钉死小版本，钉 channel |
| UI | React **19.3.1** + TypeScript **7.0.2** + Vite **8.4.1** + @vitejs/plugin-react **6.3.1** | 不引重型组件库；照 kojo 的语义 token 纪律自绘 |
| 状态 | SQLite（rusqlite **0.43**，bundled）+ 单写者 | 写只在 Rust 侧；前端只做查询 + 命令，**不碰文件系统** |
| HTTP | reqwest **0.13.5** + tokio **1.54** + Range / ETag | 断点、条件请求、多源回退 |
| Git | gix **0.91**（纯 Rust，只读） | 差分更新的主载体；不引 libgit2（C 依赖 + 交叉编译痛） |
| 归档 | zip **9.9** + sevenz-rust **0.6** | era 包 7z 极常见，嵌套包装要能剥 |
| 哈希 | blake3 **1.8** | 大目录树；与 SHA 一样可信，速度高一个量级 |
| 进程 | windows **0.101** | Job Object 管进程树、EnumWindows 认窗口、ShellExecuteW runas 提权 |
| 监视 | notify **9.0** | 存档目录变更 → 触发快照 |
| 基础 | serde **1.0.229** / serde_json **1.0.157** / thiserror **2.0.21** | — |
| 测试 | Vitest **5.1.2**（前端）+ cargo test（Rust） | 契约测试 = JSON Schema 快照，schema 变了必须显式改测试 |
| 发布 | tauri-action + @tauri-apps/plugin-updater **2.14.1** | 启动器自更新；签名公钥为必选项（否则本体必被误报） |
| 工具链 | Node **26.14.0 LTS（Lithium）** + pnpm **12.26.0** | Node 26 是当前 LTS；pnpm 由 `packageManager` 字段钉在仓库里 |

**不引入**：Node 运行时、任何需要常驻后台的服务、任何云端账号体系。BaKa 是纯本地的，断网也必须能启动已装实例。

### 3.1 版本基线与复核

上表是 2026-12-07 当场查 npm / crates.io 得到的，不是记忆。版本会漂，开工第一步先复核：

```powershell
foreach($p in '@tauri-apps/cli','@tauri-apps/api','@tauri-apps/plugin-updater','react','react-dom','typescript','vite','vitest','@vitejs/plugin-react'){ "$p = " + (npm view $p version) }
foreach($p in 'tauri','tauri-build','rusqlite','reqwest','gix','sevenz-rust','blake3','windows','notify','tokio','thiserror','zip','serde_json'){ "$p = " + (Invoke-RestMethod "https://crates.io/api/v1/crates/$p").crate.max_stable_version }
```

本机现状与基线的差距（不补齐第一条命令就会红）：

| 项 | 本机 | 基线 | 动作 |
|---|---|---|---|
| Node | 22.23.2 | 26.14.0 LTS（Lithium） | 装 26，用 `.nvmrc` + `packageManager` 钉住 |
| pnpm | 11.22.0 | 12.26.0 | `corepack use pnpm@12.26.0` |
| Rust | 1.99.0 | stable 最新 | `rustup update stable` |

**同代大版本一起跳**（Vite 8 / Vitest 5 / plugin-react 6 / TS 7）意味着 breaking 叠加，所以 R1 的第一条判据不是业务代码，而是空工程跑通 `tsc --noEmit` + `vitest run` + `tauri build` 三件事。跑不通先修工具链，别往里搬代码。

---

## 4. 领域模型与不变量

```
Release   { id, 名称, 系列, 版本标签, 发布日, 来源URL, 载体kind, identity, 引擎要求, 体积, 标签[] }
Artifact  { releaseId, url, kind(git|http|pan|local), size, etag, 可用性, 检测时间 }
Instance  { id, path, releaseId?, identity, 引擎版本, 状态, 最后启动, 备注 }
Snapshot  { id, instanceId, 时间, 目录, 方式(hardlink), 注释, sessionId? }
Session   { id, instanceId, pid, 起止, 退出码, 日志摘录, snapshotId? }
Finding   { id, instanceId, ruleId, severity, evidence, remedies[] }
Remedy    { kind, params, requires(none|confirm|elevate), reversible, impact }
```

不变量（写测试钉住，不是靠自觉）：

1. `Release.identity` 唯一；版本标签允许重复（同名不同内容就是这个世界的常态）
2. `Instance.identity` 必须**能从磁盘重算**——算不出来就不许入库
3. 每条 `Remedy` 必须声明 `requires` 与 `reversible`；`reversible=false` 的必须在 UI 上显式加红
4. `Snapshot` 与 `Instance` 必须同卷（跨卷没有硬链接，退化为复制，必须提前拦）
5. A 级 `Remedy` 执行前必须有快照；执行后必须跑验证；失败自动回滚

---

## 5. 关键机制

### 5.1 catalog ingest

`抓取 → 解析 → 归一化 → 去重 → 落库`，每一步都可单独重跑。

- 输入优先级：`api.erag.eu.org`（若活）> wiki 页面 > 人工 `overrides.json`
- 解析器对表格结构**必须容错**：列漂移、合并单元格、链接藏在纯文本里都要能捞；捞不出来的行进 `unparsed[]`，不许静默丢弃
- **抓取结果只当"清单"，不当"内容"**：所有链接在安装时再验活，catalog 里存的可用性带检测时间用于展示
- `overrides.json` 是正式机制：不改代码就能修一条解析错
- 每次 ingest 存一份快照（时间戳 + 来源 etag），可回看"某天 wiki 长什么样"

### 5.2 三载体安装

| 载体 | 身份 | 流程 |
|---|---|---|
| git | commit | `gix` 只读 clone/fetch → checkout 到 `staging/` → 校验 → 原子 rename |
| http | 文件清单 tree hash | Range + ETag 差分 → `staging/` → 逐文件校验 → rename |
| 手动/网盘 | 解出来的 tree hash | 拖入 → 剥单层包装 → 解到 `staging/` → 算身份 → 认领 |

- 一律 `staging/` 打底，**绝不直接往 `instances/` 里写**
- 路径预检：全路径 >250 字符、含中文、在 OneDrive 同步目录内 —— 安装前就给结论，别等解压炸
- 安装完立刻算身份，和 catalog 对不上就是"来源被改了"，拒绝入库并留证

### 5.3 四级自愈

| 级 | 处理 | 判定 |
|---|---|---|
| A 静默自动 | 直接做，做完给 diff | 后果完全可预期、可逆 |
| B 确认后自动 | 弹计划 + 影响面 | 有副作用（迁移目录、装运行时） |
| C 提权 | 走 UAC | 系统级（HKLM、杀软白名单） |
| D 只能引导 | 给可复制的步骤 | 技术或政策上不能替玩家做 |

A 级清单（只列真能自动的）：

| 项 | 判据 | 动作 | 验证 |
|---|---|---|---|
| config 与 CSV 不一致 | CSV 表头/`GAMEBASE` 行 vs `emuera.config` 键 | 备份后重写对应键 | 启动无 CSV 相关报错 |
| 缺文件 | catalog 清单 vs 实盘 | 补下载 | 身份重算一致 |
| 只读 / ACL 不对 | 试写 `tmp` | `icacls` 授当前用户 | 写成功 |
| 残留锁 / 半存档 | `*.lock`、残文件 | 移入 `trash/` | 启动成功 |
| 存档目录不可写 | 试写 `sav/` | 建目录 + ACL | 写成功 |
| 引擎版本不符 | exe 版本资源 vs release 要求 | 切随包引擎 | 进程存活 |
| 字体缺失 | config 指定字体 vs 系统 | 装到用户字体目录 | 启动无缺字 |
| BOM / 编码漂移 | 抽样 ERB 头 3 字节 | 去 BOM（先备份） | 解析一致 |

B/C 级（必须显式确认）：迁移到短路径、装 .NET 运行时、切换 DPI 兼容（HKCU 可不提权，但仍给 diff）、杀软排除（必须看到路径）。
D 级（只给步骤）：系统"非 Unicode 程序语言"改日语（需重启且影响全系统）。

**两条红线**：不静默修改影响游戏语义的配置（`UseERG`、mod 加载开关一律显示 diff）；不自动把游戏加入杀软白名单。

### 5.4 运行与"可玩"判据

可玩 = 以下全部成立，否则一律算失败：

```
创建进程（cwd = 实例目录）→ 置入 Job Object → 进程存活 ≥ 8s
→ EnumWindows 能匹配到该 pid 的可见窗口
→ 日志里无已知致命模式（规则包）
→ 实例目录下的存档路径可写
```

失败产出**诊断包**（身份 + 命中规则 + 日志尾 + 配置 diff + 运行环境快照），玩家可直接贴到论坛/issue。这份东西会长成社区支持资产。

### 5.5 存档时间线

- `sav/` 每次启动前做硬链接快照；差异靠 `mtime + size` 判定，只补新增
- 回滚 = 两次原子 rename（旧存档进 `trash/`，快照出位），**不做逐文件删除**
- 快照带注释与所属 session，可回看"这一档是什么时候、在哪个版本下产生的"
- 与版本谱系关联：换版后能不能读这个档，用引擎/版本关系给一个概率，不给承诺

### 5.6 与 kojo 的接缝

- 单向依赖：BaKa 通过 `kojo://open?path=<abs>&line=<n>` 深链跳转；**启动器不依赖 kojo 二进制**，缺了只是少一个按钮
- 报错解析在本侧完成（函数名/行号/错误码），只把"要看的那个位置"交出去
- 反向不做（不在启动器里实现 ERB 索引）；真要静态体检，后续调 kojo 的 CLI，别重写

---

## 6. 首批契约文件（schema 先行）

```
schemas/catalog.schema.json     # Release / Artifact
schemas/instance.schema.json    # Instance / Snapshot / Session
schemas/finding.schema.json     # Finding / Remedy（含 requires/reversible 枚举）
```

契约先行的理由很实在：这四个对象是 catalog、安装器、自愈、存档四条线的公共面，任何一处字段含义漂移都会让另外三处返工。schema 定完，模块之间就只剩实现问题。

---

## 7. 仓库结构

```
BaKa/
├─ crates/
│  ├─ baka-core/      # 领域模型 + sqlite + 迁移 + 不变量测试（无 Tauri 依赖）
│  ├─ baka-catalog/   # ingest + 解析 + override + 快照
│  ├─ baka-install/   # git / http / manual 三载体
│  ├─ baka-repair/    # 规则引擎 + 四级执行 + 沙箱预演
│  ├─ baka-runtime/   # spawn / Job Object / 窗口探测 / 日志
│  ├─ baka-archive/   # 硬链接快照 + 回滚
│  └─ baka-era/       # 游戏知识适配器（eraTW 起步，eraFL 等后加）
├─ apps/desktop/      # Tauri 壳 + React UI
├─ rules/             # 自愈规则包（JSON，可热更新）
└─ schemas/
```

`baka-era` 单独一层的意义：游戏知识（`emuera.config` 键名、`sav` 布局、CSV 语义）必须能换掉；将来加 era 系其它作品时只动这一层。

---

## 8. 迭代脊线（按依赖排序，每轮都留可验证读数）

| 轮 | 产出 | 判据 |
|---|---|---|
| R1 | workspace 骨架 + schema + sqlite 迁移 + Tauri 窗口能开 | `cargo test` 绿；`pnpm tauri build` 出 exe |
| R2 | catalog ingest 跑真实页面，产出真实清单 | 对真页面产出 ≥N 条 release；重复跑幂等；`unparsed[]` 有账 |
| R3 | http 载体全量安装 + 身份校验 | 装一个真包，身份可从磁盘重算且与 catalog 一致 |
| R4 | 启动 + 可玩判据 + Job Object | 能启动真游戏；退出后进程树干净，无残留 |
| R5 | 自愈 A 级前 6 条 + 沙箱预演 | 人为造 6 个坏例，全部修好并通过验证；撤销后回到原状 |
| R6 | 存档快照 / 回滚 | 100 次快照的磁盘增量远小于全量；回滚后游戏能读档 |
| R7 | 差分更新（gix / 清单）+ kojo 深链 | 跨版更新传输量 <10% 体积；报错行能跳到 kojo 对应行 |

顺序不能换的理由：身份（R3）是自愈（R5）和差分（R7）的前提；可玩判据（R4）是自愈"验证"环节的前提。

---

## 9. 新会话启动包

**第一步：抓一个真实 release 页面，改模型。** 在写任何 Rust 之前，先确认三件事：

1. 极狐 hub 上的 release 是 **Git 仓库 / Release 附件 zip / 只是指向网盘的链接**
2. `api.erag.eu.org` 是否还活着（活着就直接吃 JSON，别抓 HTML）
3. wiki 页面里 release 条目的字段到底有哪几列

这三条决定了 §5.2 的载体优先级，写错了后面全返工。

**第二步：按 §7 建 workspace**，先只落 `baka-core` 的四个模型 + schema + 迁移，跑通 `cargo test`。

**第三步：R2 的 ingest**——写死一个源，抓一次，把真实清单打印出来，和手抄的条目对数。

**验收三件套**（每轮都要）：`cargo test`、`pnpm typecheck`、一次真机启动（不是单元测试里 mock 的进程）。

---

## 10. 风险与红线

| 风险 | 应对 |
|---|---|
| wiki 结构变动 / 链接失效 | override 层 + 可用性字段 + 多源回退 |
| 极狐 403 / 防盗链 | UA/Referer/Range 试探；失败降级到"打开网页手动下" |
| 7z 嵌套包装 | 剥单层、剔 `__MACOSX`/`.DS_Store`，剥不动就问人（进 `unparsed`） |
| 杀软误报（启动器自身） | 代码签名证书，必须项 |
| 自更新被中间人劫持 | updater 公钥签名，禁用 `dangerousInsecureTransportProtocol` |
| 内容合规 | 只索引公开链接 + 本地文件操作；不缓存、不镜像、不转存 |

**红线**：不做静默写系统级配置；不做未验证的"修复成功"；不因为"方便"绕开授权与确认。

---

## 11. 仍待拍板

1. 极狐载体形态（决定差分是 git 原生还是自制清单）
2. 是否吃 `api.erag.eu.org`（决定 ingest 是 JSON 还是 HTML 解析）
3. 要不要做反向（作者发布流水线 + 链接体检回馈 wiki）——建议做，但排在 R7 之后
