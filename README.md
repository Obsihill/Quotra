<div align="center">
  <img src="docs/readme/icon.png" width="72" alt="Quotra 아이콘">
  <h1>Quotra</h1>
  <p><strong>화면 상단에서 AI 사용량을 한눈에.</strong></p>
  <p>ChatGPT · Claude · Command Code · OpenCode Go</p>
  <p><a href="https://github.com/Obsihill/Quotra/releases"><strong>Windows 11 x64 설치 파일 받기</strong></a></p>
  <a href="https://github.com/Obsihill/Quotra/actions/workflows/ci.yml"><img src="https://github.com/Obsihill/Quotra/actions/workflows/ci.yml/badge.svg?branch=main" alt="Windows 빌드 상태"></a>
</div>

![Quotra에 서비스별 잔여량이 표시되고, ChatGPT 상세 화면에 세션·주간 잔여량과 초기화 시간이 보입니다.](docs/readme/widget.png)

*위 화면과 아래 GIF는 실제 Rust 위젯을 예시 데이터로 실행해 촬영했습니다.*

## 빠른 시작

1. [GitHub Releases](https://github.com/Obsihill/Quotra/releases)에서 `Quotra-Rust-Setup-버전-win-x64.exe`를 받아 실행합니다.
2. 화면 맨 위에서 마우스를 좌우로 흔들어 방향을 두 번 바꾸거나 **Ctrl + Alt + F9**를 누릅니다.
3. 서비스 이름을 클릭하면 잔여량과 초기화까지 남은 시간을 볼 수 있습니다.

![포인터가 화면 상단에서 방향을 두 번 바꾸자 Quotra가 열리고, ChatGPT를 클릭하자 상세 화면이 나타납니다.](docs/readme/gesture.gif)

실제 사용량을 가져온 서비스만 표시합니다. 위젯의 빈 곳을 끌어 옮길 수 있고, 우클릭에서 테마 전환·새로고침·종료를 선택할 수 있습니다.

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
