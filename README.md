# Baka Launcher

era 系游戏启动器：把公开的发布链接变成可启动、可校验、可回滚的本地实例。

首发 eraTW + Emuera；架构按多游戏、创意工坊、Kotera 运行时的最终形态设计，当前施工从 Base/Instance 分层开始。

## 状态

开发中。已有：实例宿主、eraTW 探测与启动、进程/日志/存档宿主命令、wiki 目录清单解析。P0（schema v2、`core` 边界、迁移）、P1（Base/Instance、overlay 硬链接、原目录零写入）、P2（manifest v2、BLAKE3 树身份、只读校验）、P3（在线安装、SHA-1 核对、Range 续传、失败无半实例）已完成，启动时清理超过 24h 的安装/overlay 暂存；overlay 建实例走后台任务，前端事件驱动刷新。下一步是 P4 基座版本回滚与存档快照。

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

## 文档

- `DESIGN.md` — 施工设计：领域模型、存储、运行时、工坊、性能预算、阶段验收
- `AGENTS.md` — 协作准则：架构铁律、测试准入、验证矩阵、提交纪律

## 许可

GPL-3.0，见 `LICENSE`。
