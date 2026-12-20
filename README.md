<p align="center">
  <img src="assets/readme/banner-zh.png" width="100%" alt="Baka Launcher — 把公开链接，变成可启动的本地实例">
</p>

<p align="center">
  <b>简体中文</b> · <a href="README.en.md">English</a> · <a href="README.ja.md">日本語</a>
</p>

<p align="center">
  <a href="https://github.com/Poboking/baka-launcher/releases"><img src="https://img.shields.io/github/v/release/Poboking/baka-launcher?style=for-the-badge&amp;label=release&amp;labelColor=0f2244&amp;color=2e6fe4&amp;logo=github&amp;logoColor=white" alt="最新版本"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/Poboking/baka-launcher?style=for-the-badge&amp;label=license&amp;labelColor=0f2244&amp;color=2e6fe4" alt="许可证：GPL-3.0"></a>
  <a href="https://github.com/Poboking/baka-launcher/releases"><img src="https://img.shields.io/github/downloads/Poboking/baka-launcher/total?style=for-the-badge&amp;label=downloads&amp;labelColor=0f2244&amp;color=2e6fe4" alt="总下载量"></a>
  <a href="https://github.com/Poboking/baka-launcher/stargazers"><img src="https://img.shields.io/github/stars/Poboking/baka-launcher?style=for-the-badge&amp;label=stars&amp;labelColor=0f2244&amp;color=2e6fe4&amp;logo=github&amp;logoColor=white" alt="GitHub Stars"></a>
  <a href="https://github.com/Poboking/baka-launcher/commits/main"><img src="https://img.shields.io/github/last-commit/Poboking/baka-launcher?style=for-the-badge&amp;label=last%20commit&amp;labelColor=0f2244&amp;color=2e6fe4" alt="最近提交"></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-2e6fe4?style=for-the-badge&amp;labelColor=0f2244" alt="平台：Windows 10/11">
  <img src="https://img.shields.io/badge/Tauri-2-2e6fe4?style=for-the-badge&amp;logo=tauri&amp;logoColor=white&amp;labelColor=0f2244" alt="Tauri 2">
  <img src="https://img.shields.io/badge/Rust-stable-2e6fe4?style=for-the-badge&amp;logo=rust&amp;logoColor=white&amp;labelColor=0f2244" alt="Rust stable">
  <img src="https://img.shields.io/badge/React-19-2e6fe4?style=for-the-badge&amp;logo=react&amp;logoColor=white&amp;labelColor=0f2244" alt="React 19">
  <img src="https://img.shields.io/badge/TypeScript-7-2e6fe4?style=for-the-badge&amp;logo=typescript&amp;logoColor=white&amp;labelColor=0f2244" alt="TypeScript 7">
</p>

</p>

> **Era 系游戏启动器**：收录了 160+ Era游戏资源、游戏本体自动更新、整合散落在网盘里的大量口上资源。

<p align="center">
  ⭐ 顺手留颗Star给喵~&nbsp;·&nbsp; <a href="https://github.com/Poboking/baka-launcher">好喵！</a>
</p>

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

## 文档

- `DESIGN.md` — 施工设计：领域模型、存储、运行时、工坊、性能预算、阶段验收
- `AGENTS.md` — 协作准则：架构铁律、测试准入、验证矩阵、提交纪律

## 许可

GPL-3.0，见 `LICENSE`。
