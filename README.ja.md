<p align="center">
  <img src="assets/readme/banner-ja.png" width="100%" alt="Baka Launcher — 公開リンクを、起動可能なローカルインスタンスへ。">
</p>

<p align="center">
  <a href="README.md">中文</a> · <a href="README.en.md">English</a> · <b>日本語</b>
</p>

<p align="center">
  <a href="https://github.com/Poboking/baka-launcher/releases"><img src="https://img.shields.io/github/v/release/Poboking/baka-launcher?style=for-the-badge&amp;label=release&amp;labelColor=0f2244&amp;color=2e6fe4&amp;logo=github&amp;logoColor=white" alt="最新リリース"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/Poboking/baka-launcher?style=for-the-badge&amp;label=license&amp;labelColor=0f2244&amp;color=2e6fe4" alt="ライセンス：GPL-3.0"></a>
  <a href="https://github.com/Poboking/baka-launcher/releases"><img src="https://img.shields.io/github/downloads/Poboking/baka-launcher/total?style=for-the-badge&amp;label=downloads&amp;labelColor=0f2244&amp;color=2e6fe4" alt="総ダウンロード数"></a>
  <a href="https://github.com/Poboking/baka-launcher/stargazers"><img src="https://img.shields.io/github/stars/Poboking/baka-launcher?style=for-the-badge&amp;label=stars&amp;labelColor=0f2244&amp;color=2e6fe4&amp;logo=github&amp;logoColor=white" alt="GitHub Stars"></a>
  <a href="https://github.com/Poboking/baka-launcher/commits/main"><img src="https://img.shields.io/github/last-commit/Poboking/baka-launcher?style=for-the-badge&amp;label=last%20commit&amp;labelColor=0f2244&amp;color=2e6fe4" alt="最終コミット"></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-2e6fe4?style=for-the-badge&amp;labelColor=0f2244" alt="プラットフォーム：Windows 10/11">
  <img src="https://img.shields.io/badge/Tauri-2-2e6fe4?style=for-the-badge&amp;logo=tauri&amp;logoColor=white&amp;labelColor=0f2244" alt="Tauri 2">
  <img src="https://img.shields.io/badge/Rust-stable-2e6fe4?style=for-the-badge&amp;logo=rust&amp;logoColor=white&amp;labelColor=0f2244" alt="Rust stable">
  <img src="https://img.shields.io/badge/React-19-2e6fe4?style=for-the-badge&amp;logo=react&amp;logoColor=white&amp;labelColor=0f2244" alt="React 19">
  <img src="https://img.shields.io/badge/TypeScript-7-2e6fe4?style=for-the-badge&amp;logo=typescript&amp;logoColor=white&amp;labelColor=0f2244" alt="TypeScript 7">
</p>


</p>

> **Era系ゲームランチャー**：160以上のEraゲームリソースを収録、ゲーム本体の自動更新、ネットディスクに散在する大量の口上リソースを統合。

<p align="center">
  ⭐ ついでにStarをポチっとお願いニャ～&nbsp;·&nbsp; <a href="https://github.com/Poboking/baka-launcher">いいニャ！</a>
</p>

## ステータス

開発中。実装済み：インスタンスホスト、eraTW の検出と起動（`RuntimeDriver` ドライバ層を含む）、プロセス／ログ／セーブのホストコマンド、コンテンツパックのインストールと診断、クリエイティブワークショップ（署名パッケージ／インデックス／依存解決）、データルート移行。

- P0（schema v2、`core` 境界、移行）、P1（Base/Instance、overlay ハードリンク、元ディレクトリへのゼロ書き込み）、P2（manifest v2、BLAKE3 ツリー identity、読み取り専用検証）、P3（オンラインインストール、SHA-1 照合、Range レジューム、失敗時に中途半端なインスタンスを残さない）、P4（ベースバージョン切替、overlay トランザクションスナップショット、起動前セーブスナップショット）、P5（ワークショップパッケージ形式と署名、`dir`/`https` ソース、DFS 依存解決）、P6-1/2/3/5（ランタイム契約、Emuera／直接起動／外部ランタイムパッケージのドライバ、CSV 追加パックのマージ）、P7（4 ビューとビジュアルシステム）は完了。
- ランタイムは内蔵しない：`RuntimeDriver` はホスト形態（プロセス／プロセス内）のみを記述する。デスクトップはプロセスホスティングを自前で備え、その他のプラットフォームは外部ランタイムの提供を待つ（`DESIGN.md` §19 参照）。
- フロントエンド：ライブラリ／インスタンス詳細（概要・コンテンツパック・セーブ・ログ）／クリエイティブワークショップ／タスクセンターの 4 ビュー。イベント駆動で、グローバルポーリングなし。
- 未完了：P6-4 Kotera デスクトップホスト（`kotera-host` 待ち）、オフライン鍵バックアップ。リリースチェーンは開通済み：NSIS パッケージング、インストーラ署名、Tauri updater（GitHub Releases + `latest.json`）。

## 環境

- Windows 10/11
- Node 22+ / pnpm 11+
- Rust stable（MSVC ツールチェーン）
- WebView2 Runtime

## 開発

```powershell
pnpm install
pnpm tauri dev        # 開発ウィンドウ、ポート 1420
pnpm build            # tsc --noEmit + vite build
pnpm copy:export      # プレイヤー向け文言をすべて copy/zh-CN.json にエクスポート

cargo test --manifest-path src-tauri\Cargo.toml --lib
pnpm tauri build      # NSIS インストーラ
```

実データのスモークテストはデフォルトで `#[ignore]`：

```powershell
$env:BAKA_SMOKE_GAME='D:\Game\eratw\<あなたの eraTW ディレクトリ>'
cargo test --manifest-path src-tauri\Cargo.toml --lib smoke_real_eratw_launch -- --ignored --nocapture
```

## ドキュメント

- `DESIGN.md` — 実装設計：ドメインモデル、ストレージ、ランタイム、ワークショップ、性能予算、段階別受け入れ
- `AGENTS.md` — 協働ガイドライン：アーキテクチャの鉄則、テスト受け入れ基準、検証マトリクス、コミット規律

## ライセンス

GPL-3.0、`LICENSE` を参照。
