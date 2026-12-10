# Quotra

Windows 11 x64용 Rust 위젯입니다. ChatGPT, Claude, Command Code, OpenCode Go 중 실제 조회에 성공한 서비스의 남은 사용량을 표시합니다.

## 설치

[Quotra Rust 0.1.1](https://github.com/Obsihill/Quotra/releases/tag/rust-v0.1.1)에서 **Quotra-Rust-Setup-0.1.1-win-x64.exe**를 받아 실행하세요. 설치 파일은 코드 서명 없이 배포되며, 같은 페이지의 SHA256SUMS.txt로 다운로드를 확인할 수 있습니다.

기존 C# 버전이 설치돼 있다면 Rust 설치 파일을 실행해 교체할 수 있습니다.

## 사용법

- 화면 상단 가장자리에서 마우스 방향을 좌우로 두 번 바꾸면 위젯이 열립니다. 기본 단축키는 **Ctrl+Alt+F9**입니다.
- 서비스 항목을 클릭하면 상세 사용량과 초기화까지 남은 시간이 표시됩니다.
- 바의 빈 영역을 끌어 위치를 옮길 수 있습니다. 다음 상단 제스처로 열 때는 기본 위치로 돌아옵니다.
- 우클릭 메뉴에서 고정, 테마, 새로고침, 종료를 선택할 수 있습니다.
- 새 버전이 있으면 시작 시 알림이 표시됩니다. 알림에서 GitHub 릴리스 페이지를 열고, 새 설치 파일을 직접 실행해 업데이트합니다.

## 개발

Windows 11 x64에서 Rust MSVC 도구 체인과 Windows App Runtime을 사용합니다.

```powershell
cargo build --locked --manifest-path rust/crates/quotra-widget/Cargo.toml
cargo test --locked --manifest-path rust/crates/quotra-widget/Cargo.toml
```

[릴리스 목록](https://github.com/Obsihill/Quotra/releases) · [Rust 포팅 현황](rust/PORTING_STATUS.md)
