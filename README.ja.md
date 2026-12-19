<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="104" height="104" alt="Baka Launcher アイコン">
</p>

# Baka Launcher

[中文](README.md) · [English](README.en.md) · 日本語

era 系ゲームのランチャー：公開されたリリースリンクを、起動可能・検証可能・ロールバック可能なローカルインスタンスに変える。

初回リリースは eraTW + Emuera。アーキテクチャはマルチゲーム、クリエイティブワークショップ、外部ランタイムという最終形を前提に設計されている。ランチャーはエンジンを内蔵せず、インスタンス・検証・ロールバックのみを担う。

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