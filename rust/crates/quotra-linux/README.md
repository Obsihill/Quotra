<div align="center">
  <img src="docs/readme/icon.png" width="72" alt="Quotra 아이콘">
  <h1>Quotra Linux</h1>
  <p><strong>화면 상단에서 AI 잔여량을 한눈에.</strong></p>
  <p>ChatGPT · Claude · Command Code · OpenCode Go</p>
  <p><a href="docs/readme/usage.mp4"><strong>사용 영상 보기 (11초 · MP4)</strong></a></p>
</div>

![KDE 바탕화면에서 Quotra로 ChatGPT 세션과 주간 잔여량을 확인하는 화면](docs/readme/widget.png)

*화면과 영상은 Linux 오프라인 데모의 예시 데이터로 촬영했습니다.*

## 빠른 시작

1. 아래 실행 명령으로 위젯을 엽니다. 예시 데이터로 둘러보려면 `--demo`를 사용합니다.
2. 숨겨진 위젯은 트레이에서 **Show Quotra**를 선택해 엽니다. KWin 스크립트를 설치했다면 화면 맨 위에서 마우스를 좌우로 빠르게 흔들어도 됩니다.
3. 서비스 이름에 마우스를 올려 잔여량과 초기화 시간을 확인합니다. 클릭하면 상세 창이 고정되고 다시 클릭하면 닫힙니다.

![ChatGPT, Claude, Command Code, OpenCode Go의 상세 정보를 차례로 여는 모습](docs/readme/details.gif)

**예상 소진까지**는 현재 속도로 잔여량을 모두 쓰기까지 걸리는 시간입니다. **현재 소모 속도**가 5%p/h라면 시간당 잔여량이 5%포인트씩 줄어든다는 뜻입니다.

최근 3시간의 기록을 사용합니다. 최소 45초에 걸쳐 두 번 이상 조회하기 전에는 ‘측정 중’, 변화가 작으면 ‘소모 속도 낮음’으로 표시합니다. 앱을 다시 실행하거나 계정 변경 또는 쿼터 초기화가 감지되면 새로 측정합니다.

사용량을 읽을 수 없는 서비스는 숨깁니다. 잔량이 0%인 서비스는 그대로 표시합니다.

## Claude Desktop 연동

최근 30분 안에 Claude Desktop이 기록한 5시간·주간 사용량을 우선 표시합니다. 상세 창에서 기록 시점을 확인할 수 있습니다. 이 기록에는 초기화 시각이 없으며 계정 전환 직후에는 이전 값이 보일 수 있습니다.

기록이 없거나 오래됐거나 여러 조직의 기록이 섞이면 Claude Code 로그인을 사용합니다. 값이 보이지 않으면 Claude Desktop에서 **설정 → 사용량**을 열어 보세요.

## 위치와 자동 숨김

- **위치 저장**　왼쪽 **⠿** 손잡이를 X11 또는 XWayland에서 끌어 옮기면 다음 실행 때도 같은 위치에 뜹니다. 모니터 구성이 바뀌면 위치가 초기화될 수 있습니다.
- **자동 숨김 (KWin)**　위젯에서 마우스를 떼면 2초 뒤 사라집니다.

### Linux 로그인 시 자동 실행

위젯을 우클릭하고 **Linux 로그인 시 자동 실행**을 선택하세요. **켜짐**이면 다음 로그인부터 자동으로 시작합니다. 다시 선택하면 **꺼짐**으로 바뀝니다.

### KDE Plasma 6

[선택 설치 스크립트](kwin/quotra-shake)는 XWayland에서 화면 상단 흔들기, 자동 숨김과 작업표시줄 제외를 지원합니다. 위젯이 실행 중일 때 포인터 위치를 확인합니다. 이 디렉터리에서 설치한 뒤 **시스템 설정 → KWin 스크립트 → Quotra Shake**를 켜세요.

```sh
kpackagetool6 --type KWin/Script --install ./kwin/quotra-shake
```

## 소스에서 실행

기본 모드는 로컬 로그인 정보를 읽고 각 서비스에 접속합니다. Rust와 GTK4·X11 개발 라이브러리를 설치한 뒤 이 디렉터리에서 실행하세요.

```sh
GDK_BACKEND=x11 cargo run --locked --release          # 실제 사용량
GDK_BACKEND=x11 cargo run --locked --release -- --demo  # 오프라인 데모
```

서비스가 보이지 않으면 해당 서비스의 로그인 상태와 [연동 안내](../quotra-linux-backend/README.md)를 확인하세요.

[개발 및 테스트 안내](DEVELOPMENT.md)
