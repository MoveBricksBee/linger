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
  <strong>AI 코딩 에이전트를 위한 오픈소스 로컬 커맨드 센터.</strong><br/>
  Cursor, Claude Code, ChatGPT, Antigravity, Kiro, Grok을 하나의 로컬 우선 인박스로 통합하세요 — 모바일에서 즉시 답장하고, 클라이언트 간 세션을 원클릭으로 이전하며, 자리를 비워도 작업을 계속 진행할 수 있습니다.
</p>

<p align="center">
  <a href="https://linger.thinkerly.cn/">웹사이트</a> ·
  <a href="https://github.com/MoveBricksBee/linger/releases/latest">다운로드</a> ·
  <a href="#features">주요 기능</a> ·
  <a href="#how-it-works">작동 방식</a> ·
  <a href="#getting-started">시작하기</a>
</p>

---

AI 코딩 에이전트는 빠르지만, 자리를 비운 사이 질문을 남기거나 할당량에 도달해 작업이 멈추곤 합니다.

**Linger가 이를 해결합니다.** 모든 대기 요청이 데스크톱 인박스와 모바일에 실시간으로 동기화되며, 원클릭 세션 이전과 자율 실행까지 모두 로컬에서 안전하게 동작합니다.

---

<a id="features"></a>
## 주요 기능

### 1. 크로스 클라이언트 세션 핸드오프 — 흐름을 잃지 않는 연속 개발
Cursor, ChatGPT, Claude Code, Antigravity, Kiro, Grok CLI/Bot 간 원클릭 세션 이전. 네이티브 기록 추출, 민감 정보 마스킹, 파일 참조/청크 인라인 자동 전환을 지원합니다. ([문서](../session-handoff.md))

### 2. 모바일 컴패니언 & 셀프 호스팅 E2EE 릴레이
로컬 Wi-Fi 또는 자체 서버의 종단간 암호화 릴레이(`relay/`)를 통해 스마트폰에서 바로 확인하고 답장할 수 있습니다.

### 3. 모든 MCP 에이전트를 위한 통합 인박스
`127.0.0.1` 루프백 브리지와 표준 `wait_for_user_input` MCP 도구로 에디터 패치 없이 깔끔하게 연동됩니다.

### 4. 무인 자율 실행 & 멀티 에이전트 워크플로우
세션 목표, 가드레일, 자동 응답 및 크로스 클라이언트 워크플로우를 로컬 감사 로그와 함께 운영합니다.

### 5. Rust + Tauri 2 네이티브 성능, 100% 로컬 우선
macOS 및 Windows 네이티브 설치 파일 제공. 모든 대화와 SQLite 상태는 내 컴퓨터에만 저장됩니다.

---

<a id="how-it-works"></a>
## 작동 방식

에이전트가 `wait_for_user_input` 호출 → Linger가 로컬에 저장하고 데스크톱/모바일에 표시 → 답장 즉시 에이전트 재개.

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

## 요구 사항

- macOS 또는 Windows · Node.js 20+ · stdio MCP 지원 코딩 에이전트 (클라우드 계정 불필요).

---

<a id="getting-started"></a>
## 시작하기

- **다운로드**: [GitHub Releases](https://github.com/MoveBricksBee/linger/releases/latest) · [linger.thinkerly.cn](https://linger.thinkerly.cn/)
- **소스 실행**: `cargo install tauri-cli --version 2.11.4 --locked && cd src-tauri && cargo tauri dev`

---

## 문서 및 라이선스

[세션 핸드오프](../session-handoff.md) · [자율 실행](../session-autonomy.md) · [워크플로우](../cross-client-workflows.md) · [기여 가이드](../../CONTRIBUTING.md) · [MIT License](../../LICENSE)
