<p align="center">
  <a href="../../README.md">English</a> |
  <a href="README.zh-CN.md">简体中文</a> |
  <a href="README.zh-TW.md">繁體中文</a> |
  <a href="README.ko.md">한국어</a> |
  <a href="README.de.md">Deutsch</a> |
  <a href="README.es.md">Español</a> |
  <a href="README.fr.md">Français</a> |
  <a href="README.it.md">Italiano</a> |
  <a href="README.da.md">Dansk</a> |
  <a href="README.ja.md">日本語</a> |
  <a href="README.pl.md">Polski</a> |
  <a href="README.ru.md">Русский</a> |
  <a href="README.bs.md">Bosanski</a> |
  <a href="README.ar.md">العربية</a> |
  <a href="README.no.md">Norsk</a> |
  <a href="README.pt-BR.md">Português (Brasil)</a> |
  <a href="README.th.md">ไทย</a> |
  <a href="README.tr.md">Türkçe</a> |
  <a href="README.uk.md">Українська</a> |
  <a href="README.bn.md">বাংলা</a> |
  <a href="README.el.md">Ελληνικά</a> |
  <a href="README.vi.md">Tiếng Việt</a>
</p>

<p align="center">
  <img src="../../frontend/assets/linger-icon.png" alt="Linger" width="80" height="80" />
</p>

<h1 align="center">Linger</h1>

<p align="center">
  <strong>AI コーディングエージェントのためのオープンソース・ローカル司令塔。</strong><br/>
  Cursor、Claude Code、ChatGPT、Antigravity、Kiro、Grok をひとつのローカル優先インボックスに統合。スマホから即返信し、クライアント間でセッションをワンクリック引き継ぎ、離席中も開発を止めません。
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">公式サイト</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">ダウンロード</a> ·
  <a href="#features">主な特徴</a> ·
  <a href="#how-it-works">仕組み</a> ·
  <a href="#getting-started">はじめに</a>
</p>

---

AI コーディングエージェントは高速ですが、離席中の質問待ちやクォータ上限、複数アプリへの分断で作業が止まりがちです。

**Linger がそれを解決します。** すべての待機ターンをデスクトップとスマホにリアルタイム集約し、ワンクリック引き継ぎや自律実行もすべてローカルで完結します。

---

<a id="features"></a>
## 主な特徴

### 1. クロス・クライアント・セッション引き継ぎ — 勢いを止めない
7+ クライアント（Cursor、ChatGPT、Claude Code、Antigravity、Kiro、Grok CLI/Bot）間でライブセッションをワンクリック移行。ネイティブ履歴の抽出・機密情報の自動マスク・ファイル参照／分割インライン配信に対応します。（[詳細](../session-handoff.md)）

### 2. モバイル連携 & セルフホスト E2EE リレー
LAN Wi-Fi での即時接続に加え、独自サーバーのエンドツーエンド暗号化リレー（`relay/`）で外出先からも安全に返信できます。

### 3. あらゆる MCP エージェントを統一インボックスへ
`127.0.0.1` ループバックブリッジと標準 MCP ツール `wait_for_user_input` で動作し、エディタへのパッチは一切不要です。

### 4. 無人自律実行 & クロス・クライアント・ワークフロー
セッション目標・ガードレール・自動返信・複数エージェント連携をローカル監査ログ付きで実行できます。

### 5. Rust + Tauri 2 ネイティブ高速動作、100% ローカル優先
macOS / Windows ネイティブインストーラーを提供。履歴と SQLite データはすべて自分のマシン内に保存されます。

---

<a id="how-it-works"></a>
## 仕組み

エージェントが `wait_for_user_input` を呼び出し → Linger がローカル保存してデスクトップ／スマホに表示 → 返信すると即座に再開。

```json
{
  "tool": "wait_for_user_input",
  "arguments": {
    "message": "Finished the refactor and all 52 tests pass. Ready to deploy?",
    "followups": ["Deploy to staging", "Review the diff first"]
  }
}
```

---

## 必要なもの

- macOS または Windows · Node.js 20+ · stdio MCP 対応コーディングエージェント（クラウドアカウント不要）。

---

<a id="getting-started"></a>
## はじめに

- **ダウンロード**: [GitHub Releases](https://github.com/MoveBricksBee/linger/releases/latest) · [linger.thinkerly.cn](https://linger.thinkerly.cn/)
- **ソースから起動**: `cargo install tauri-cli --version 2.11.4 --locked && cd src-tauri && cargo tauri dev`

---

## ドキュメントとライセンス

[セッション引き継ぎ](../session-handoff.md) · [自律実行](../session-autonomy.md) · [ワークフロー](../cross-client-workflows.md) · [貢献ガイド](../../CONTRIBUTING.md) · [MIT License](../../LICENSE)
