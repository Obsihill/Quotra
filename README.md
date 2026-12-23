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

![자동 실행이 켜진 Quotra 트레이 메뉴](docs/readme/tray-017.png)

<details>
<summary>Claude Code 구독 한도 연결</summary>

Windows에서 Claude Code에 로그인하면 Quotra가 5시간·주간 한도를 읽습니다. Claude Code 상태줄에 최신 한도가 들어오면 그 값을 우선 사용하고, 새 상태줄 값이 없으면 Claude Code 로그인으로 조회합니다.

상태줄 연동을 사용하려면 Claude Code의 사용자 `settings.json`에 아래 `statusLine` 항목을 추가하세요. 경로는 실제 Quotra 설치 위치에 맞추세요. 이미 다른 상태줄을 쓰고 있다면 기존 설정을 유지하거나 필요한 경우에만 직접 교체하세요.

```json
{
  "statusLine": {
    "type": "command",
    "command": "powershell -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File \"C:/Users/your-name/AppData/Local/Programs/Quotra/claude-statusline.ps1\""
  }
}
```

Claude Code에서 응답을 한 번 받으면 상태줄에 구독 한도가 전달됩니다. Claude Code가 한도를 제공하는 구독이 필요합니다. [Claude Code 상태줄 문서](https://code.claude.com/docs/en/statusline#available-data)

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
