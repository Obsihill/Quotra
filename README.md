<div align="center">
  <img src="docs/readme/icon.png" width="72" alt="Quotra 아이콘">
  <h1>Quotra</h1>
  <p><strong>화면 상단에서 AI 사용량을 한눈에.</strong></p>
  <p>ChatGPT · Claude · Command Code · OpenCode Go</p>
  <p><a href="https://github.com/Obsihill/Quotra/releases"><strong>Windows 11 x64 설치 파일 받기</strong></a></p>
  <a href="https://github.com/Obsihill/Quotra/actions/workflows/ci.yml"><img src="https://github.com/Obsihill/Quotra/actions/workflows/ci.yml/badge.svg?branch=main" alt="Windows 빌드 상태"></a>
</div>

![ChatGPT 세션·주간 잔여량과 예상 소진 시간, 초기화까지 남은 시간, 현재 소모 속도](docs/readme/widget-017.png)

*위젯 화면과 GIF는 Quotra 0.1.7의 예시 데이터로 촬영했습니다.*

## Linux (실험 버전)

Linux GTK 위젯은 아직 개발 중입니다. Ubuntu 24.04 x86-64에서 합성 데모로 시험했으며, 실제 계정 연동과 Wayland는 검증되지 않았습니다. [Linux 빌드·실행 안내](rust/crates/quotra-linux/README.md)를 참고하세요. `--demo` 없이 실행하면 로컬 인증정보를 읽고 제공자에 접속할 수 있습니다.

## 빠른 시작

1. [GitHub Releases](https://github.com/Obsihill/Quotra/releases)에서 `Quotra-Rust-Setup-버전-win-x64.exe`를 받아 실행합니다.
2. 화면 맨 위에서 마우스를 좌우로 흔들어 방향을 두 번 바꾸거나 **Ctrl + Alt + F9**를 누릅니다.
3. 서비스 이름을 클릭하면 잔여량과 초기화 시간을 볼 수 있습니다. 사용량 변화가 확인되면 예상 소진 시간도 표시합니다.

![ChatGPT에서 Claude로 전환하며 서비스별 잔여량과 예상 소진 시간을 확인하는 모습](docs/readme/details-017.gif)

실제 사용량을 가져온 서비스만 표시합니다. 위젯의 빈 곳을 끌어 옮길 수 있고, 우클릭에서 테마 전환·새로고침·종료를 선택할 수 있습니다.

### 로그인 시 자동 실행

**Linux**에서는 위젯을 우클릭하고 **Linux 로그인 시 자동 실행**을 선택하세요. **켜짐**으로 표시되면 다음 로그인부터 위젯이 자동으로 시작됩니다.

**Windows**에서는 작업 표시줄의 Quotra 아이콘을 우클릭하고 **Windows 로그인 시 실행**을 선택하세요. 체크 표시가 있으면 다음 로그인부터 위젯이 자동으로 시작됩니다.

![자동 실행과 Claude 연결 상태를 확인할 수 있는 Quotra 트레이 메뉴](docs/readme/tray-019.png)

<details>
<summary>Claude 데스크톱 · Claude Code 구독 한도 연결</summary>

- **데스크톱만 사용** — CLI 설치 없이 앱이 저장한 5시간·주간 잔여량을 1분마다 확인합니다. 보이지 않으면 Claude 앱에서 **설정 → 사용량**을 열어 보세요. 앱 버전에 따라 기록이 저장되지 않거나 표시가 늦어질 수 있습니다.
- **Claude Code 사용** — 로그인 파일이 있으면 이 연결을 우선합니다. 비어 있는 사용자 상태줄에 수집기가 자동 등록되며, 첫 응답 후 한도를 확인할 수 있습니다.
- **연결 확인** — 트레이에서 **Quotra 우클릭 → Claude 연결 상태**를 선택하세요.

데스크톱 상세 화면에 마지막 측정 시점을 표시합니다. 30분이 지난 기록과 초기화된 한도는 숨깁니다. 여러 프로필이나 조직이 감지되면 표시를 보류합니다. 데스크톱 캐시는 로그인 여부를 보장하지 않으며 계정별 소진 예측에 사용하지 않습니다.

**상태줄 관리**  기존 설정은 보존합니다. 자동 등록한 `statusLine`을 Claude Code의 사용자 `settings.json`에서 삭제하면 다시 추가하지 않습니다. 직접 연결할 경우 아래 예시의 설치 경로를 수정하세요.

```json
{
  "statusLine": {
    "type": "command",
    "command": "powershell -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File \"C:/Users/your-name/AppData/Local/Programs/Quotra/claude-statusline.ps1\""
  }
}
```

Quotra는 [Claude Code 상태줄](https://code.claude.com/docs/en/statusline#available-data)을 우선 사용하고, 최근 2분 내 값이 없으면 기존 로그인으로 조회합니다. 일시적인 실패 시 **마지막 측정값**으로 표시하고 예측을 중단합니다. 토큰 갱신은 Claude Code가 담당합니다. 계정·조직을 확인할 수 없는 상태에서 토큰이 바뀌면 Claude Code에서 새 세션을 시작하세요.

</details>

## 업데이트

새 버전 알림에서 GitHub 릴리스 페이지를 열고 설치 파일을 직접 실행합니다. 설치 파일은 서명 없이 배포되며, 같은 페이지의 `SHA256SUMS.txt`로 파일을 확인할 수 있습니다.

<details>
<summary>소스에서 빌드</summary>

Windows 11 x64, Rust MSVC 도구 체인, Windows App Runtime이 필요합니다.

~~~powershell
cargo build --locked --manifest-path rust/crates/quotra-widget/Cargo.toml
cargo test --locked --manifest-path rust/crates/quotra-widget/Cargo.toml
~~~

[릴리스 빌드 및 검증](rust/tools/release/README.md)

</details>
