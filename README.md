<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="104" height="104" alt="Baka Launcher 图标">
</p>

# Baka Launcher

era 系游戏启动器：把公开的发布链接变成可启动、可校验、可回滚的本地实例。

首发 eraTW + Emuera；架构按多游戏、创意工坊、外部运行时的最终形态设计。启动器不内建引擎，只负责实例、校验与回滚。

## 状态

开发中。已有：实例宿主、eraTW 探测与启动（含 `RuntimeDriver` 驱动层）、进程/日志/存档宿主命令、内容包安装与诊断、创意工坊（签名包 / 索引 / 依赖解析）、数据根迁移。

- P0（schema v2、`core` 边界、迁移）、P1（Base/Instance、overlay 硬链接、原目录零写入）、P2（manifest v2、BLAKE3 树身份、只读校验）、P3（在线安装、SHA-1 核对、Range 续传、失败无半实例）、P4（基座版本切换、overlay 事务快照、启动前存档快照）、P5（工坊包格式与签名、`dir`/`https` 源、DFS 依赖解析）、P6-1/2/3/5（运行时契约、Emuera / 直启 / 外部运行时包驱动、CSV 追加包合并）、P7（四视图与视觉系统）已完成。
- 运行时不内建：`RuntimeDriver` 只描述宿主形态（进程 / 进程内），桌面自带进程托管，其它平台等外部运行时交付（见 `DESIGN.md` §19）。
- 前端：库 / 实例详情（概览·内容包·存档·日志）/ 创意工坊 / 任务中心四视图；事件驱动，无全局轮询。
- 未完成：P6-4 Kotera 桌面宿主（等 `kotera-host`）、离线密钥备份。发布链已通：NSIS 打包、安装包签名、Tauri updater（GitHub Releases + `latest.json`）。

## 环境

- Windows 10/11
- Node 22+ / pnpm 11+
- Rust stable（MSVC 工具链）
- WebView2 Runtime

## 开发

```powershell
pnpm install
pnpm tauri dev        # 开发窗口，端口 1420
pnpm build            # tsc --noEmit + vite build
pnpm copy:export      # 导出全部玩家文案到 copy/zh-CN.json

cargo test --manifest-path src-tauri\Cargo.toml --lib
pnpm tauri build      # NSIS 安装包
```

真实语料冒烟默认 `#[ignore]`：

```powershell
$env:BAKA_SMOKE_GAME='D:\Game\eratw\<你的 eraTW 目录>'
cargo test --manifest-path src-tauri\Cargo.toml --lib smoke_real_eratw_launch -- --ignored --nocapture
```

## 发布与更新

自更新走 GitHub Releases 的公仓资产：`tauri.conf.json` 里 endpoints 指向
`https://github.com/Poboking/baka-launcher/releases/latest/download/latest.json`，
客户端用内置公钥验签，签名不匹配不会安装。

推一个 `v*` 标签即由 `.github/workflows/release.yml` 出包（草稿 Release，先验再发）。仓库需要两个 secret：

- `TAURI_SIGNING_PRIVATE_KEY`：更新私钥全文（仓库外 `updater/baka-launcher.key`）
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`：对应密码（仓库外 `updater/password.txt`）

没有 CI 时在本机发：

```powershell
& 'D:\DSH\BaKa启动器-keys\load-release-env.ps1'   # 载入更新私钥
pnpm tauri build                                   # 产出 exe + exe.sig
node tools/latest-json.mjs --version 0.1.1 --tag v0.1.1
gh release create v0.1.1 --draft "<nsis 目录>\*.exe" "<nsis 目录>\*.sig" "<nsis 目录>\latest.json"
```

`latest.json` 必须在**正式**（非草稿、非预发布）Release 里，`releases/latest` 才会解析到它。

## 文档

- `DESIGN.md` — 施工设计：领域模型、存储、运行时、工坊、性能预算、阶段验收
- `AGENTS.md` — 协作准则：架构铁律、测试准入、验证矩阵、提交纪律

## 许可

GPL-3.0，见 `LICENSE`。
