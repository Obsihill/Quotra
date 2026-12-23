mod x11;
mod settings;
mod tray;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Box as GtkBox, Button, DrawingArea, GestureClick, Label, Orientation, Popover, ProgressBar, ScrolledWindow};
use quotra_linux_backend::{Backend, Forecast, Mode, Row};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct ShellState {
    x11: Option<x11::XShell>,
    ready: bool,
    pinned: bool,
    restore_above: bool,
    pending: Option<(bool, Instant)>,
    auto_hide: bool,
    shortcut_confirmed: bool,
    idle_since: Option<Instant>,
    last_position: Option<(i32, i32)>,
    last_workarea: Option<(i32,i32,i32,i32)>,
    restore_position_checked: bool,
    last_width: i32,
    suppress_until: Option<Instant>,
    last_key: Option<Instant>,
    pin: Option<glib::WeakRef<Button>>,
    pin_icon: Option<glib::WeakRef<DrawingArea>>,
    shell_status: Option<glib::WeakRef<Label>>,
    tray_status: Option<glib::WeakRef<Label>>,
    menu_feedback: Option<glib::WeakRef<Label>>,
}
type Shell = Rc<RefCell<ShellState>>;

fn refresh_pin(shell: &Shell) {
    let s=shell.borrow();
    if let Some(pin)=s.pin.as_ref().and_then(|p| p.upgrade()) {
        let can=s.x11.as_ref().is_some_and(|x| x.supports_above);
        pin.set_sensitive(s.ready && can && s.pending.is_none());
        let text=if !s.ready { "창 관리자 확인 중" } else if !can { "이 창 관리자는 항상 위 고정을 지원하지 않습니다" }
        else if s.pinned { "고정됨: 클릭하여 고정 해제" } else { "고정 해제됨: 클릭하여 항상 위에 고정" };
        pin.set_tooltip_text(Some(text));
    }
    if let Some(icon)=s.pin_icon.as_ref().and_then(|p| p.upgrade()) { icon.queue_draw(); }
    if let Some(status)=s.shell_status.as_ref().and_then(|p| p.upgrade()) {
        let text=if !s.ready { "셸 기능 확인 중" }
        else if !s.x11.as_ref().is_some_and(|x| x.hotkey) { "전역 단축키 / 자동 숨김: 사용 불가" }
        else if !s.shortcut_confirmed { "Ctrl+Alt+F9 대기 중\n자동 숨김: 단축키 확인 후 사용" }
        else if s.auto_hide { "Ctrl+Alt+F9: 표시 / 숨김\n자동 숨김: 켜짐" }
        else { "Ctrl+Alt+F9: 표시 / 숨김\n자동 숨김: 꺼짐" };
        status.set_text(text);
        status.set_tooltip_text(Some("X11에서 단축키를 등록해도 운영체제가 가상 터미널 전환용으로 선점할 수 있습니다."));
    }
}

// A visible popover counts as activity, including a click-locked detail flyout.
fn has_visible_popover(w: &impl IsA<gtk::Widget>) -> bool {
    let mut child=w.as_ref().first_child();
    while let Some(c)=child {
        if (c.is::<Popover>() && c.is_visible()) || has_visible_popover(&c) { return true; }
        child=c.next_sibling();
    }
    false
}

// The asynchronous tray popup has only been exercised with the GTK X11
// backend. Other backends still present the bar for manual right-click.
fn tray_context_popup_supported(display_type: &str) -> bool {
    display_type == "GdkX11Display"
}


const CSS: &str = r#"
window { background: transparent; }
.bar { background: #1e1f21; border: 1px solid #292a2c; border-radius: 12px; padding: 4px; color: #e4e4e4; }
.bar.light { background: #fafafc; border-color: #d8d8dd; color: #202020; }
.provider { background: transparent; color: inherit; border: 0; box-shadow: none; border-radius: 7px; padding: 0 8px; min-height: 44px; }
.provider:hover, .provider:active { background: #303033; }
.light .provider:hover, .light .provider:active { background: #f1f1f5; }
.name { font-size: 17px; font-weight: bold; }
.percent { font-size: 17px; font-weight: bold; }
.normal { color: #60cdff; } .warning { color: #fce100; } .danger { color: #ff99a4; } .empty { color: #969696; }
.light .normal { color: #0067c0; } .light .warning { color: #896400; } .light .danger { color: #c42b1c; } .light .empty { color: #737373; }
.credit-title, .muted { color: #a8a9ae; font-size: 11px; }
.credit-value { color: #61e0af; font-size: 17px; }
.light .credit-title, .light .muted { color: #606065; }
.light .credit-value { color: #006b4a; }
.demo { color: #fce100; font-weight: bold; font-size: 10px; padding: 0 6px; }
.light .demo { color: #896400; }
.drag { color: #a8a9ae; padding: 0 4px; font-size: 13px; }
.pin { color: #60cdff; background: transparent; border: 0; box-shadow: none; padding: 0 5px; font-size: 17px; }
popover > contents { background: #1e1f21; color: #f5f5f5; border: 1px solid #292a2c; border-radius: 8px; padding: 0; }
.light popover > contents { background: #fafafc; color: #202020; border-color: #d8d8dd; }
.detail { min-width: 230px; padding: 10px 12px; }
.detail.tiny { min-width: 130px; }
.detail-title { font-size: 13px; font-weight: bold; }
.detail-status { font-size: 11px; }
.detail-value { font-size: 11px; }
progressbar trough { min-height: 4px; border-radius: 2px; background: #3a3a3d; }
progressbar progress { min-height: 4px; border-radius: 2px; background: #60cdff; }
progressbar.warning progress { background: #fce100; }
progressbar.danger progress { background: #ff99a4; }
progressbar.empty progress { background: #969696; }
.light progressbar trough { background: #e8e8ed; }
.light progressbar progress { background: #0067c0; }
.light progressbar.warning progress { background: #896400; }
.light progressbar.danger progress { background: #c42b1c; }
.light progressbar.empty progress { background: #737373; }
separator { background: #3a3a3d; min-height: 1px; margin: 8px 0; }
.light separator { background: #e8e8ed; }
.menu { min-width: 160px; padding: 5px; }
.menu button { background: transparent; border: 0; box-shadow: none; color: inherit; }
.menu button:hover { background: #303033; }
.light .menu button:hover { background: #e8e8ed; }
"#;

// Backend percentages already represent remaining capacity, never used capacity.
fn valid(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0))
}
fn percent(value: Option<f64>) -> String {
    valid(value).map(|v| format!("{:.0}%", v * 100.0)).unwrap_or_else(|| "—".into())
}
fn window_label(name: &str) -> String {
    if name.contains("잔여") { name.to_owned() } else { format!("{name} 잔여량") }
}
fn level(value: Option<f64>) -> &'static str {
    match valid(value) { None | Some(0.0) => "empty", Some(v) if v <= 0.10 => "danger", Some(v) if v <= 0.20 => "warning", Some(_) => "normal" }
}
// The Windows dock prefers the shorter secondary window, except when Claude's
// primary itself is its five-hour window.
fn short_is_primary(row: &Row) -> bool { row.id == "claude" && row.primary_label == "5시간" }
fn remaining(row: &Row) -> Option<f64> {
    if short_is_primary(row) { valid(row.primary) } else { valid(row.secondary).or_else(|| valid(row.primary)) }
}
fn reset_text(at: Option<i64>, now: i64) -> String {
    let Some(at) = at else { return "정보 없음".into() };
    let mins = at.saturating_sub(now).max(0).saturating_add(30) / 60;
    if mins == 0 { return "0분 후".into(); }
    let mut out = Vec::new();
    for (n, unit) in [(mins / 1440, "일"), (mins / 60 % 24, "시간"), (mins % 60, "분")] {
        if n > 0 { out.push(format!("{n}{unit}")); }
    }
    format!("{} 후", out.join(" "))
}
fn now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|x| x.as_secs().min(i64::MAX as u64) as i64).unwrap_or(0) }
fn label(text: &str, class: &str) -> Label {
    let l = Label::new(Some(text)); l.add_css_class(class); l
}
fn pair(left: &str, right: &str, left_class: &str, right_class: &str) -> GtkBox {
    let h = GtkBox::new(Orientation::Horizontal, 8);
    let a = label(left, left_class); a.set_hexpand(true); a.set_xalign(0.0);
    let b = label(right, right_class); b.set_xalign(1.0);
    h.append(&a); h.append(&b); h
}
fn battery(value: Rc<Cell<Option<f64>>>, dark: Rc<Cell<bool>>) -> DrawingArea {
    let area = DrawingArea::new(); area.set_content_width(33); area.set_content_height(18); area.set_valign(gtk::Align::Center);
    area.set_draw_func(move |_, c, _, _| {
        let is_dark = dark.get();
        let (r,g,b) = if is_dark { (0.66,0.66,0.68) } else { (0.38,0.38,0.40) };
        c.set_source_rgb(r,g,b); c.set_line_width(1.0); c.rectangle(0.5,2.5,28.0,13.0); let _ = c.stroke();
        c.rectangle(30.0,7.0,2.0,4.0); let _ = c.fill();
        if let Some(v) = valid(value.get()) {
            let color = match (level(Some(v)),is_dark) {
                ("normal",true)=>(0.376,0.804,1.0), ("normal",false)=>(0.0,0.404,0.753),
                ("warning",true)=>(0.988,0.882,0.0), ("warning",false)=>(0.537,0.392,0.0),
                ("danger",true)=>(1.0,0.6,0.643), ("danger",false)=>(0.769,0.169,0.11),
                _=>(0.59,0.59,0.59)
            };
            c.set_source_rgb(color.0,color.1,color.2); c.rectangle(2.5,4.5,24.0*v,9.0); let _ = c.fill();
        }
    }); area
}

// Fixed help text only: never interpolate a home, credential, path, error, or
// provider response. These selectors match the Linux backend, not Windows vaults.
fn connection_help(id: &str) -> Option<&'static str> {
    match id {
        "codex" => Some("Codex의 ChatGPT 로그인을 제공자 도구에서 설정하세요. CODEX_HOME을 절대 경로로 지정해도 HOME이 설정되어 있어야 합니다. 상대 CODEX_HOME은 현재 작업 디렉터리가 아닌 HOME을 기준으로 해석합니다. 설정이 없거나 비어 있으면 HOME의 .codex를 사용합니다. Linux 백엔드는 해당 디렉터리의 auth.json만 읽습니다. access token과 account ID가 필요하며 auth_mode가 있으면 chatgpt여야 합니다.\n\n키링 전용 또는 app-server 전용 로그인은 지원하지 않습니다. 파일이 없거나 읽을 수 없고, 형식이 잘못되었거나 지원되지 않으면 조회할 수 없습니다. 로그인 방법은 제공자의 공식 문서를 확인하세요."),
        "claude" => Some("Claude Desktop의 최근 30분 내 사용량 기록을 우선 표시합니다. Desktop에서 설정 → 사용량을 열면 갱신에 도움이 됩니다. 기록에는 초기화 시각이 없습니다.\n\n기록을 사용할 수 없으면 Claude Code OAuth로 조회합니다. HOME이 절대 경로여야 하며 CLAUDE_CONFIG_DIR이 없으면 ~/.claude/.credentials.json을 사용합니다. 상대 경로는 현재 작업 디렉터리가 아닌 HOME 기준입니다.\n\nstatusline은 읽지 않습니다. 로컬 기록은 현재 계정과의 일치를 증명하지 못합니다."),
        "commandcode" => Some("데스크톱 D-Bus 세션에서 이미 실행 중이고 잠금 해제된 Secret Service가 필요합니다. DH 암호화 세션을 지원해야 하며 Quotra는 서비스를 시작하거나 잠금을 해제하지 않습니다. /usr/bin/python3, PyGObject와 libsecret GI도 필요합니다 (Ubuntu: python3-gi, gir1.2-secret-1).\n\n암호 관리자에서 속성 application=quotra-linux, provider=commandcode인 항목 하나를 만들고 비밀 값에 API 키를 입력하세요. 중복 항목은 제거해야 합니다. 또는 터미널에서 아래 오픈소스 secret-tool을 실행하고 대화형 프롬프트에만 키를 입력하세요.\n\nsecret-tool store --label='Quotra Command Code' application quotra-linux provider commandcode\n\n키를 명령 인자나 로그에 넣지 마세요. 변경 후 새로고침하세요."),
        "opencode-go" => Some("데스크톱 D-Bus 세션에서 이미 실행 중이고 잠금 해제된 Secret Service가 필요합니다. DH 암호화 세션을 지원해야 하며 Quotra는 서비스를 시작하거나 잠금을 해제하지 않습니다. /usr/bin/python3, PyGObject와 libsecret GI도 필요합니다 (Ubuntu: python3-gi, gir1.2-secret-1).\n\n암호 관리자에서 속성 application=quotra-linux, provider=opencode-go인 항목 하나를 만들고 비밀 값에 API 키를 입력하세요. 중복 항목은 제거해야 합니다. 또는 터미널에서 아래 오픈소스 secret-tool을 실행하고 대화형 프롬프트에만 키를 입력하세요.\n\nsecret-tool store --label='Quotra OpenCode Go' application quotra-linux provider opencode-go\n\n키를 명령 인자나 로그에 넣지 마세요. 변경 후 새로고침하세요."),
        _ => None,
    }
}
fn help_status(status: &str, demo: bool) -> &'static str {
    if demo { return "DEMO / 오프라인 예시: 실제 연결 상태가 아닙니다."; }
    match status {
        "등록 안 됨" => "상태: 등록 안 됨",
        "자격 증명 없음" => "상태: 자격 증명 없음",
        "자격 증명 조회 오류" => "상태: 자격 증명 조회 오류",
        "조회 오류" => "상태: 조회 오류",
        "조회 오류 · 이전 값일 수 있음" => "상태: 조회 오류 · 이전 값일 수 있음",
        "계정 변경 · 다시 조회" => "상태: 계정 변경 · 다시 조회",
        "조회 불가" => "상태: 조회 불가",
        "조회 중 또는 값 만료" => "상태: 조회 중 또는 값 만료",
        "조회 중" => "상태: 조회 중",
        "연결됨" => "상태: 연결됨",
        _ if status.starts_with("Desktop · ") => "상태: Claude Desktop 기록",
        _ => "상태: 알 수 없음",
    }
}
fn forecast_text(value: Forecast) -> (String, String) {
    let dash = "—".to_string();
    match value {
        Forecast::Unavailable => (dash.clone(), dash),
        Forecast::Collecting => ("측정 중".into(), dash),
        Forecast::Idle => ("소모 속도 낮음".into(), dash),
        Forecast::Estimate { minutes, rate, .. } => {
            let time = [(minutes / 1440, "일"), (minutes / 60 % 24, "시간"), (minutes % 60, "분")]
                .into_iter().filter(|(v,_)| *v > 0)
                .map(|(v,unit)| format!("{v}{unit}")).collect::<Vec<_>>().join(" ");
            let speed = if rate.fract().abs() < 0.05 { format!("{rate:.0}%p/h") }
                        else { format!("{rate:.1}%p/h") };
            (format!("약 {time}"), speed)
        }
    }
}
struct DetailWindow { title: Label, value: Label, progress: ProgressBar }
struct DetailView {
    root: GtkBox,
    stack: gtk::Stack,
    help_button: Option<Button>,
    help_back: Option<Button>,
    help_status: Option<Label>,
    title: Label,
    status: Label,
    windows: Vec<DetailWindow>,
    eta: Label,
    speed: Label,
    reset: Label,
    reset_at: Rc<Cell<Option<i64>>>,
}
fn set_level(widget: &impl IsA<gtk::Widget>, value: Option<f64>) {
    for class in ["normal", "warning", "danger", "empty"] { widget.remove_css_class(class); }
    widget.add_css_class(level(value));
}
impl DetailView {
    fn new(row: &Row, demo: bool) -> Self {
        let root=GtkBox::new(Orientation::Vertical,0); root.add_css_class("detail");
        let header=pair("", "", "detail-title", "detail-status");
        let title=header.first_child().unwrap().downcast::<Label>().unwrap();
        let status=header.last_child().unwrap().downcast::<Label>().unwrap(); root.append(&header);
        let mut windows=Vec::new();
        for _ in 0..2 {
            let line=pair("", "", "muted", "detail-value"); line.set_margin_top(8);
            let title=line.first_child().unwrap().downcast::<Label>().unwrap();
            let value=line.last_child().unwrap().downcast::<Label>().unwrap(); root.append(&line);
            let progress=ProgressBar::new(); progress.set_margin_top(5); root.append(&progress);
            windows.push(DetailWindow { title, value, progress });
        }
        root.append(&gtk::Separator::new(Orientation::Horizontal));
        let metric = |name: &str| {
            let line = pair(name,"—","muted","detail-value");
            line.set_margin_top(3);
            root.append(&line);
            line.last_child().unwrap().downcast::<Label>().unwrap()
        };
        let eta = metric("예상 소진까지");
        let reset = metric("쿼터 초기화");
        let speed = metric("현재 소모 속도");
        let reset_at=Rc::new(Cell::new(None));
        { let weak=reset.downgrade(); let reset_at=reset_at.clone();
          glib::timeout_add_local(Duration::from_secs(30), move || {
              if let Some(label)=weak.upgrade() {
                  label.set_text(&reset_text(reset_at.get(),now()));
                  if label.ellipsize()!=gtk::pango::EllipsizeMode::None { label.set_tooltip_text(Some(&label.text())); }
                  glib::ControlFlow::Continue
              }
              else { glib::ControlFlow::Break }
          });
        }
        let stack=gtk::Stack::new(); stack.set_hhomogeneous(false); stack.set_vhomogeneous(false);
        let main=GtkBox::new(Orientation::Vertical,0);
        // Move the existing detail into a stack without changing its ordinary
        // layout. The separate page is bounded and scrollable on small screens.
        while let Some(child)=root.first_child() { root.remove(&child); main.append(&child); }
        let mut help_button=None; let mut help_back=None; let mut status_help=None;
        if let Some(text)=connection_help(&row.id) {
            let open=Button::with_label("연결 도움말"); open.set_margin_top(8); main.append(&open);
            let help=GtkBox::new(Orientation::Vertical,6);
            let back=Button::with_label("← 상세로"); help.append(&back);
            let status_label=label("", "detail-status"); status_label.set_xalign(0.0); status_label.set_wrap(true); status_label.set_max_width_chars(28); help.append(&status_label);
            let scroll=ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vscrollbar_policy(gtk::PolicyType::Automatic).build();
            scroll.set_overlay_scrolling(false); scroll.set_min_content_height(160); scroll.set_max_content_height(220); scroll.set_propagate_natural_height(true);
            let body=label(&format!("{text}\n\n조회 오류가 반드시 자격 증명이 없다는 뜻은 아닙니다. 계정이나 사용량의 출처는 인증되지 않습니다. 계정 전환 후 이전 값이 잠시 표시될 수 있습니다. Quotra는 여기서 자격 증명을 변경하지 않습니다."), "muted");
            body.set_xalign(0.0); body.set_wrap(true); body.set_wrap_mode(gtk::pango::WrapMode::WordChar); body.set_max_width_chars(28); body.set_selectable(true);
            scroll.set_child(Some(&body)); help.append(&scroll);
            stack.add_named(&help,Some("help"));
            help_button=Some(open); help_back=Some(back); status_help=Some(status_label);
        }
        stack.add_named(&main,Some("detail")); stack.set_visible_child_name("detail"); root.append(&stack);
        let view=Self { root, stack, help_button, help_back, help_status: status_help, title, status, windows, eta, speed, reset, reset_at };
        view.update(row,demo); view
    }
    fn update(&self, row: &Row, demo: bool) {
        if let Some(status)=&self.help_status { status.set_text(help_status(&row.status,demo)); }
        self.title.set_text(&row.name);
        self.status.set_text(&if matches!(row.forecast, Forecast::Estimate { resets_first:true, .. }) { format!("초기화 우선 · {}",row.status) } else if demo { format!("예시 · {}",row.status) } else { row.status.clone() });
        for label in [&self.title,&self.status] {
            if label.ellipsize()!=gtk::pango::EllipsizeMode::None { label.set_tooltip_text(Some(&label.text())); }
        }
        set_level(&self.status,remaining(row));
        let windows=if short_is_primary(row) {
            [(&row.primary_label,row.primary), (&row.secondary_label,row.secondary)]
        } else { [(&row.secondary_label,row.secondary), (&row.primary_label,row.primary)] };
        for (widgets,(title,value)) in self.windows.iter().zip(windows) {
            widgets.title.set_text(&window_label(title)); widgets.value.set_text(&percent(value));
            widgets.progress.set_fraction(valid(value).unwrap_or(0.0)); set_level(&widgets.progress,value);
        }
        let (eta,speed) = forecast_text(row.forecast);
        self.eta.set_text(&eta);
        self.speed.set_text(&speed);
        let at=if short_is_primary(row) { row.primary_reset } else if valid(row.secondary).is_some() { row.secondary_reset } else { row.primary_reset };
        self.reset_at.set(at); self.reset.set_text(&reset_text(at,now()));
        if self.reset.ellipsize()!=gtk::pango::EllipsizeMode::None { self.reset.set_tooltip_text(Some(&self.reset.text())); }
    }
}
struct RowView {
    id: String,
    row: Row,
    button: Button,
    name: Label,
    value: Label,
    charge: Rc<Cell<Option<f64>>>,
    battery: DrawingArea,
    pop: Popover,
    detail: DetailView,
    locked: Rc<Cell<bool>>,
    in_button: Rc<Cell<bool>>,
    in_pop: Rc<Cell<bool>>,
    restore_until: Rc<Cell<Option<Instant>>>,
    scroll_handler: Option<(gtk::Adjustment, glib::SignalHandlerId)>,
}
impl Drop for RowView {
    fn drop(&mut self) {
        if let Some((adjustment, handler))=self.scroll_handler.take() { adjustment.disconnect(handler); }
    }
}
impl RowView {
    fn update(&mut self, row: &Row, demo: bool, redraw: bool) {
        if self.row != *row {
            self.name.set_text(&row.name);
            self.value.set_text(&percent(remaining(row)));
            set_level(&self.value,remaining(row));
            self.charge.set(remaining(row));
            if self.charge.get().is_none() {
                self.restore_until.set(None);
                self.locked.set(false);
                self.pop.popdown();
            }
            self.button.set_visible(self.charge.get().is_some());
            self.battery.queue_draw();
            self.detail.update(row,demo);
            self.row = row.clone();
        } else if redraw { self.battery.queue_draw(); }
    }
}
fn install_row(bar: &GtkBox, row: &Row, demo: bool, dark: Rc<Cell<bool>>, scroll: &ScrolledWindow) -> RowView {
    let button = Button::new(); button.add_css_class("provider");
    let name = label(&row.name,"name");
    let content = GtkBox::new(Orientation::Horizontal, 9); content.append(&name);
    let charge = Rc::new(Cell::new(remaining(row)));
    let battery = battery(charge.clone(),dark); content.append(&battery);
    button.set_visible(charge.get().is_some());
    let value = label(&percent(remaining(row)),"percent"); value.add_css_class(level(remaining(row))); content.append(&value);
    button.set_child(Some(&content));
    let pop = Popover::new(); pop.set_autohide(false); pop.set_has_arrow(false); pop.set_position(gtk::PositionType::Bottom);
    let detail=DetailView::new(row,demo); pop.set_child(Some(&detail.root)); pop.set_parent(&button);
    let locked = Rc::new(Cell::new(false));
    let in_button = Rc::new(Cell::new(false));
    let in_pop = Rc::new(Cell::new(false));
    let restore_until = Rc::new(Cell::new(None::<Instant>));
    if let (Some(open),Some(back))=(&detail.help_button,&detail.help_back) {
        for (button,page) in [(open,"help"),(back,"detail")] {
            let stack=detail.stack.downgrade(); let locked=locked.clone(); let deadline=restore_until.clone();
            button.connect_clicked(move |_| {
                if let Some(stack)=stack.upgrade() {
                    locked.set(true); deadline.set(Some(Instant::now()+Duration::from_secs(1)));
                    stack.set_visible_child_name(page);
                }
            });
        }
    }
    // GTK/X11 may dismiss a popup when changed labels resize its surface. Restore
    // once after a refresh only, and only while the user still wants it open.
    { let weak=pop.downgrade(); let anchor=button.downgrade(); let locked=locked.clone(); let inside=in_button.clone(); let tip=in_pop.clone(); let deadline=restore_until.clone();
      pop.connect_closed(move |_| {
          if !deadline.get().is_some_and(|until| Instant::now() < until) { return; }
          let (weak,anchor,locked,inside,tip,deadline)=(weak.clone(),anchor.clone(),locked.clone(),inside.clone(),tip.clone(),deadline.clone());
          glib::idle_add_local_once(move || {
              if deadline.get().is_some_and(|until| Instant::now() < until) && (locked.get() || inside.get() || tip.get()) {
                  deadline.set(None);
                  if let (Some(pop),Some(anchor))=(weak.upgrade(),anchor.upgrade()) {
                      if anchor.is_mapped() && !pop.is_visible() { pop.popup(); }
                  }
              }
          });
      });
    }
    let motion = gtk::EventControllerMotion::new();
    { let pop=pop.clone(); let inside=in_button.clone(); motion.connect_enter(move |_,_,_| { inside.set(true); pop.popup(); }); }
    { let pop=pop.clone(); let inside=in_button.clone(); let tip=in_pop.clone(); let locked=locked.clone(); motion.connect_leave(move |_| {
        inside.set(false); let (pop,inside,tip,locked)=(pop.clone(),inside.clone(),tip.clone(),locked.clone());
        glib::timeout_add_local_once(Duration::from_millis(350),move || { if !inside.get() && !tip.get() && !locked.get() { pop.popdown(); } });
    }); }
    button.add_controller(motion);
    let motion = gtk::EventControllerMotion::new();
    { let inside=in_pop.clone(); motion.connect_enter(move |_,_,_| inside.set(true)); }
    { let weak=pop.downgrade(); let inside=in_button.clone(); let tip=in_pop.clone(); let locked=locked.clone(); motion.connect_leave(move |_| {
        tip.set(false); let (weak,inside,tip,locked)=(weak.clone(),inside.clone(),tip.clone(),locked.clone());
        glib::timeout_add_local_once(Duration::from_millis(350),move || { if !inside.get() && !tip.get() && !locked.get() { if let Some(pop) = weak.upgrade() { pop.popdown(); } } });
    }); }
    pop.add_controller(motion);
    { let pop=pop.clone(); let locked=locked.clone(); let deadline=restore_until.clone(); let stack=detail.stack.clone(); button.connect_clicked(move |_| { let next=!locked.get(); locked.set(next); deadline.set(None); if next { pop.popup(); } else { pop.popdown(); stack.set_visible_child_name("detail"); } }); }
    // Popovers parented manually must be unparented before their button is disposed.
    { let pop=pop.clone(); button.connect_destroy(move |_| { if pop.parent().is_some() { pop.unparent(); } }); }
    // A popup may fail to position when its anchor scrolls off-screen on
    // GTK/X11. Close it before the adjustment moves its anchor out of the viewport;
    // focus-driven scrolling that keeps the anchor visible must not unlock it.
    let adjustment=scroll.hadjustment();
    let scroll_handler={ let weak=pop.downgrade(); let button=button.downgrade(); let scroll=scroll.downgrade();
        let locked=locked.clone(); let deadline=restore_until.clone(); let stack=detail.stack.clone(); let previous=Cell::new(adjustment.value());
        adjustment.connect_value_changed(move |adj| {
            let delta=adj.value()-previous.replace(adj.value());
            let safe=button.upgrade().zip(scroll.upgrade()).and_then(|(button,scroll)| {
                let rect=button.compute_bounds(&scroll)?;
                let centre=(rect.x()+rect.width()/2.0) as f64;
                let inside=|x: f64| x>=4.0 && x<(scroll.width() as f64-4.0);
                Some(inside(centre) && inside(centre-delta))
            }).unwrap_or(false);
            if !safe {
                deadline.set(None); locked.set(false);
                if let Some(pop)=weak.upgrade() { if pop.is_visible() { pop.popdown(); } }
                stack.set_visible_child_name("detail");
            }
        })
    };
    bar.append(&button);
    RowView { id: row.id.clone(), row: row.clone(), button, name, value, charge, battery, pop, detail, locked, in_button, in_pop, restore_until, scroll_handler: Some((adjustment,scroll_handler)) }
}

const OPENAI_BILLING_URI: &str = "https://platform.openai.com/settings/organization/billing/overview";
type Launcher = Rc<dyn Fn(&str) -> Result<(), String>>;

// One slot per bar, shared by hover, click, refresh and the context menu.
// Weak references keep a removed provider from retaining its widget tree.
struct ActivePopup {
    pop: glib::WeakRef<Popover>,
    reset: Rc<dyn Fn()>,
}

#[derive(Clone, Default)]
struct PopupGroup(Rc<RefCell<Option<ActivePopup>>>);

impl PopupGroup {
    fn register(&self, pop: &Popover, reset: impl Fn() + 'static) {
        let active = self.0.clone();
        let reset: Rc<dyn Fn()> = Rc::new(reset);
        pop.connect_show(move |next| {
            let old = active.replace(Some(ActivePopup {
                pop: next.downgrade(),
                reset: reset.clone(),
            }));
            if let Some(old) = old {
                if let Some(previous) = old.pop.upgrade().filter(|p| p != next) {
                    // Cancel any scheduled refresh restore before GTK emits closed.
                    (old.reset)();
                    previous.set_visible(false);
                }
            }
        });
    }

    fn register_row(&self, row: &RowView) {
        let locked = row.locked.clone();
        let deadline = row.restore_until.clone();
        let inside = row.in_button.clone();
        let tip = row.in_pop.clone();
        let stack = row.detail.stack.downgrade();
        self.register(&row.pop, move || {
            deadline.set(None);
            locked.set(false);
            inside.set(false);
            tip.set(false);
            if let Some(stack) = stack.upgrade() {
                stack.set_visible_child_name("detail");
            }
        });
    }
}

struct BarView {
    popups: PopupGroup,
    scroll: ScrolledWindow,
    handle: Label,
    demo_label: Option<Label>,
    pin: Button,
    rows_box: GtkBox,
    rows: Vec<RowView>,
    credit: Button,
    credit_value: Label,
    empty: Label,
    demo: bool,
    dark: Rc<Cell<bool>>,
}
impl BarView {
    fn update(&mut self, rows: &[Row], credit: &Option<String>) {
        for view in &self.rows {
            if view.pop.is_visible() { view.restore_until.set(Some(Instant::now()+Duration::from_secs(1))); }
        }
        self.credit.set_visible(credit.is_some());
        if let Some(value) = credit { self.credit_value.set_text(value); }
        self.empty.set_visible(rows.is_empty() && credit.is_none());
        // Keep each button and its popover alive by provider identity, including
        // across reorderings; remove only providers no longer in the snapshot.
        let mut old = std::mem::take(&mut self.rows);
        let mut previous: Option<Button> = None;
        for row in rows {
            let mut view = if let Some(index) = old.iter().position(|v| v.id == row.id) {
                old.remove(index)
            } else {
                let view = install_row(&self.rows_box, row, self.demo, self.dark.clone(), &self.scroll);
                self.popups.register_row(&view);
                view
            };
            view.update(row, self.demo, true);
            if view.button.prev_sibling() != previous.as_ref().map(|p| p.clone().upcast::<gtk::Widget>()) {
                self.rows_box.reorder_child_after(&view.button, previous.as_ref());
            }
            previous = Some(view.button.clone());
            self.rows.push(view);
        }
        for view in old {
            view.restore_until.set(None); view.locked.set(false); view.pop.popdown();
            self.rows_box.remove(&view.button);
        }
    }
}
fn fingerprint(rows: &[Row], credit: &Option<String>, dark: bool) -> String {
    let mut s = format!("{:?}|{dark}", credit);
    for r in rows { s.push_str(&format!("{:?}",r.forecast)); s.push_str(&format!("|{:?}{:?}{:?}{:?}{:?}{:?}{:?}{:?}{:?}", r.id,r.name,r.primary_label,r.secondary_label,r.primary,r.secondary,r.primary_reset,r.secondary_reset,r.status)); }
    s
}
fn build_bar(bar: &GtkBox, demo: bool, dark: Rc<Cell<bool>>, window: &ApplicationWindow, shell: Shell, launcher: Launcher) -> BarView {
    let handle = label("⠿", "drag"); handle.set_tooltip_text(Some("드래그하여 이동 (창 관리자가 지원하는 경우)"));
    let gesture=gtk::GestureDrag::new(); gesture.set_button(1);
    let origin=Rc::new(Cell::new(None::<(i32,i32)>));
    { let shell=shell.clone(); let origin=origin.clone(); let window=window.clone(); gesture.connect_drag_begin(move |g,x,y| {
        let mut state=shell.borrow_mut();
        state.restore_position_checked=true; // Never override a drag with a late restore.
        if let Some(x11)=&state.x11 { origin.set(x11.position()); }
        else if let (Some(device),Some(surface))=(g.current_event_device(),window.surface()) {
            if let Ok(top)=surface.downcast::<gdk::Toplevel>() {
                if let Some((x,y))=g.widget().and_then(|w| w.translate_coordinates(&window,x,y)) { top.begin_move(&device,1,x,y,g.current_event_time()); }
            }
        }
    }); }
    { let shell=shell.clone(); let origin=origin.clone(); let window=window.clone(); gesture.connect_drag_update(move |_,dx,dy| {
        if let (Some((x,y)),Some(x11))=(origin.get(),shell.borrow().x11.as_ref()) {
            let scale=window.scale_factor() as f64; x11.move_to(x+(dx*scale).round() as i32,y+(dy*scale).round() as i32);
        }
    }); }
    { let origin=origin.clone(); let shell=shell.clone(); let weak=window.downgrade();
      gesture.connect_drag_end(move |_,_,_| {
          let start=origin.take();
          if let Some(start)=start.filter(|_| position_opt_in()) {
              let weak=weak.clone(); let shell=shell.clone();
              glib::timeout_add_local_once(Duration::from_millis(120),move || {
                  if let Some(window)=weak.upgrade() { save_drag_position(&window,&shell,start); }
              });
          }
      });
    }
    handle.add_controller(gesture); bar.append(&handle);
    let demo_label=demo.then(|| label("DEMO", "demo"));
    if let Some(label)=&demo_label { bar.append(label); }
    // Keep the drag handle, demo marker and pin outside the viewport. GTK's
    // horizontal scrollbar makes every provider and credit segment reachable
    // without shrinking text or hit targets when the monitor is narrow.
    let scroll=ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never).propagate_natural_width(true).propagate_natural_height(true).build();
    scroll.set_min_content_width(1);
    // An always-visible scrollbar when overflowing also gives mouse users an
    // obvious way to reach clipped controls (overlay indicators can disappear).
    scroll.set_overlay_scrolling(false);
    let content=GtkBox::new(Orientation::Horizontal,0);
    scroll.set_child(Some(&content));
    bar.append(&scroll);
    let credit_button=Button::new(); credit_button.add_css_class("provider");
    credit_button.set_tooltip_text(Some("OpenAI API 결제 페이지 열기"));
    let b=GtkBox::new(Orientation::Vertical,0); b.set_margin_start(8); b.set_margin_end(12);
    let title=label("OpenAI API","credit-title"); title.set_xalign(0.0); b.append(&title);
    let credit_value=label("","credit-value"); credit_value.set_xalign(0.0); b.append(&credit_value);
    credit_button.set_child(Some(&b));
    credit_button.connect_clicked(move |button| {
        if launcher(OPENAI_BILLING_URI).is_err() {
            button.set_tooltip_text(Some("결제 페이지를 열 수 없습니다"));
            eprintln!("Unable to open the OpenAI billing page.");
        } else { button.set_tooltip_text(Some("OpenAI API 결제 페이지 열기")); }
    });
    content.append(&credit_button);
    let empty=label("연결된 쿼타가 없습니다", "muted"); empty.set_margin_start(8); empty.set_margin_end(8); content.append(&empty);
    let rows_box=GtkBox::new(Orientation::Horizontal,0); content.append(&rows_box);
    let pin=Button::new(); pin.add_css_class("pin"); pin.set_sensitive(false);
    let icon=DrawingArea::new(); icon.set_content_width(18); icon.set_content_height(20);
    { let shell=shell.clone(); icon.set_draw_func(move |_,c,_,_| {
        let pinned=shell.borrow().pinned;
        if !pinned { c.translate(9.0,10.0); c.rotate(-0.61); c.translate(-9.0,-10.0); }
        c.set_source_rgb(0.376,0.804,1.0); c.set_line_width(1.2);
        c.move_to(7.0,2.0); c.line_to(11.0,2.0); c.line_to(10.0,8.0);
        c.line_to(13.0,11.0); c.line_to(13.0,13.0); c.line_to(5.0,13.0);
        c.line_to(5.0,11.0); c.line_to(8.0,8.0); c.close_path(); let _=c.stroke();
        c.move_to(9.0,13.0); c.line_to(9.0,19.0); let _=c.stroke();
    }); }
    pin.set_child(Some(&icon));
    { let shell=shell.clone(); pin.connect_clicked(move |_| {
        let mut s=shell.borrow_mut();
        let next=!s.pinned;
        if let Some(x)=&s.x11 { if x.supports_above && s.pending.is_none() {
            x.set_above(next); s.pending=Some((next,Instant::now())); s.idle_since=None;
        }}
        drop(s); refresh_pin(&shell);
    }); }
    { let mut s=shell.borrow_mut(); s.pin=Some(pin.downgrade()); s.pin_icon=Some(icon.downgrade()); }
    bar.append(&pin); refresh_pin(&shell);
    BarView { popups: PopupGroup::default(), scroll, handle, demo_label, pin, rows_box, rows: Vec::new(), credit: credit_button, credit_value, empty, demo, dark }
}

fn position_opt_in() -> bool {
    // Only the X11 shell (including XWayland) calls the position APIs.
    std::env::var("QUOTRA_SAVE_POSITION").as_deref()!=Ok("0")
}
type Rect=(i32,i32,i32,i32);
fn monitor_topology(window: &ApplicationWindow) -> Option<Vec<Rect>> {
    let display=gdk::Display::default()?; let monitors=display.monitors();
    let scale=window.scale_factor().max(1); let mut out=Vec::new();
    for i in 0..monitors.n_items() {
        let m=monitors.item(i)?.downcast::<gdk::Monitor>().ok()?;
        // Mixed-scale global coordinates are not reliably convertible to X11.
        if m.scale_factor()!=scale { return None; }
        let r=m.geometry(); out.push((r.x()*scale,r.y()*scale,r.width()*scale,r.height()*scale));
    }
    if out.is_empty() || out.len()>32 { return None; } out.sort_unstable(); Some(out)
}
fn fits_area(x: i32,y: i32,width: i32,height: i32,area: Rect) -> bool {
    width>0 && height>0 && (x as i64)>=(area.0 as i64) && (y as i64)>=(area.1 as i64) &&
        (x as i64)+(width as i64)<=(area.0 as i64)+(area.2 as i64) &&
        (y as i64)+(height as i64)<=(area.1 as i64)+(area.3 as i64)
}
fn save_drag_position(window: &ApplicationWindow,shell: &Shell,start: (i32,i32)) {
    if !window.is_mapped() { return; }
    let Some(topology)=monitor_topology(window) else { return };
    let Some(display)=gdk::Display::default() else { return };
    let Some(monitor)=window.surface().and_then(|s| display.monitor_at_surface(&s)) else { return };
    let scale=window.scale_factor().max(1); let r=monitor.geometry();
    let monitor=(r.x()*scale,r.y()*scale,r.width()*scale,r.height()*scale);
    let state=shell.borrow(); let Some(x11)=&state.x11 else { return };
    let Some((x,y))=x11.position() else { return };
    // Missing work areas or off-screen drags must not replace a known good
    // position. Save the WM's readback, not the requested coordinates.
    let Some(area)=x11.workarea(monitor) else { return };
    if (x,y)==start || !fits_area(x,y,window.width()*scale,window.height()*scale,area) { return; }
    let p=settings::Position { x,y,monitor,area,topology };
    if let Err(e)=settings::set_position(&p) { eprintln!("Unable to save window position: {e}"); }
}
fn restore_saved_position(window: &ApplicationWindow,shell: &Shell) {
    if !position_opt_in() { return; }
    let Some(saved)=settings::position() else { return };
    if monitor_topology(window).as_ref()!=Some(&saved.topology) { return; }
    let state=shell.borrow(); let Some(x11)=&state.x11 else { return };
    if x11.workarea(saved.monitor)!=Some(saved.area) { return; }
    let scale=window.scale_factor().max(1);
    if fits_area(saved.x,saved.y,window.width()*scale,window.height()*scale,saved.area) {
        x11.move_to(saved.x,saved.y); // A WM may refuse the request.
    }
}

// GDK monitor geometries are logical pixels. X11 _NET_WORKAREA, when
// available, further excludes panels; Wayland exposes only monitor geometry.
fn fit_bar(window: &ApplicationWindow, view: &BarView, shell: &Shell) {
    let Some(display)=gdk::Display::default() else { return };
    let monitor=window.surface().and_then(|s| display.monitor_at_surface(&s))
        .or_else(|| display.monitors().item(0).and_then(|m| m.downcast::<gdk::Monitor>().ok()));
    let Some(monitor)=monitor else { return };
    let geometry=monitor.geometry();
    let scale=window.scale_factor().max(1);
    let monitor_rect=(geometry.x()*scale,geometry.y()*scale,geometry.width()*scale,geometry.height()*scale);
    let area=shell.borrow().x11.as_ref().and_then(|x| x.workarea(monitor_rect)).unwrap_or(monitor_rect);
    let available=area.2/scale;
    // Correct placement once when the monitor/work area changes; do not fight
    // subsequent user drags. This is a request: an X11 WM may ignore it.
    let mut restore=false;
    if window.is_mapped() {
        let mut state=shell.borrow_mut();
        if state.x11.is_some() && state.last_workarea.is_some() && !state.restore_position_checked {
            state.restore_position_checked=true; restore=true;
        }
        if state.x11.is_some() && state.last_workarea!=Some(area) {
            if let Some(x11)=&state.x11 {
                if let Some((x,y))=x11.position() {
                    let width=(window.width()*scale).min(area.2);
                    let height=(window.height()*scale).min(area.3);
                    let nx=(x as i64).clamp(area.0 as i64,area.0 as i64+area.2 as i64-width as i64) as i32;
                    let ny=(y as i64).clamp(area.1 as i64,area.1 as i64+area.3 as i64-height as i64) as i32;
                    if (nx,ny)!=(x,y) { x11.move_to(nx,ny); }
                }
            }
            state.last_workarea=Some(area);
        }
    }
    let natural=|w: &gtk::Widget| w.measure(Orientation::Horizontal,-1).1;
    let fixed=natural(view.handle.upcast_ref()) + natural(view.pin.upcast_ref())
        + view.demo_label.as_ref().map_or(0,|w| natural(w.upcast_ref())) + 10;
    let width=(available-fixed).max(1);
    if view.scroll.max_content_width()!=width { view.scroll.set_max_content_width(width); }
    let compact=view.scroll.child().is_some_and(|child| child.measure(Orientation::Horizontal,-1).1>width);
    // Reserve space below the 44px row, rather than letting the scrollbar eat
    // into its click area. The ordinary bar keeps its original natural height.
    let height=if compact { 59 } else { -1 };
    if view.scroll.height_request()!=height { view.scroll.set_height_request(height); }
    for row in &view.rows {
        let tiny=available<320;
        if tiny { row.detail.root.add_css_class("tiny"); } else { row.detail.root.remove_css_class("tiny"); }
        row.detail.reset.set_ellipsize(if tiny { gtk::pango::EllipsizeMode::End } else { gtk::pango::EllipsizeMode::None });
        row.detail.reset.set_max_width_chars(if tiny { 8 } else { -1 });
        if tiny { row.detail.reset.set_tooltip_text(Some(&row.detail.reset.text())); } else { row.detail.reset.set_tooltip_text(None); }
        // Long headers otherwise force GTK's popup surface wider than small
        // screens. Preserve the full tooltip and the original ample layout.
        for label in [&row.detail.title,&row.detail.status] {
            label.set_ellipsize(if compact { gtk::pango::EllipsizeMode::End } else { gtk::pango::EllipsizeMode::None });
            label.set_max_width_chars(if tiny { 6 } else if compact { 12 } else { -1 });
            if compact { label.set_tooltip_text(Some(&label.text())); } else { label.set_tooltip_text(None); }
        }
    }
    // Status messages must wrap too: otherwise the right-click popover itself
    // can exceed the monitor and GTK/X11 immediately dismisses it.
    let state=shell.borrow();
    for weak in [&state.shell_status,&state.tray_status,&state.menu_feedback].into_iter().flatten() {
        if let Some(label)=weak.upgrade() {
            label.set_wrap(compact || state.menu_feedback.as_ref().is_some_and(|f| f==weak));
            label.set_max_width_chars(if compact { 18 } else { -1 });
        }
    }
    drop(state);
    if restore { restore_saved_position(window,shell); }
}
fn main() {
    let mut demo = false;
    for arg in std::env::args().skip(1) { match arg.as_str() {
        "--demo" => demo=true,
        "--help" | "-h" => { println!("quotra-linux [--demo]\n  --demo  Display explicitly labelled synthetic data; default is live mode"); return; },
        _ => { eprintln!("Unknown argument: {arg}"); std::process::exit(2); }
    }}
    let backend = match Backend::start(if demo {Mode::Demo} else {Mode::Live}) { Ok(b)=>Rc::new(RefCell::new(b)), Err(e)=>{ eprintln!("Backend startup failed: {e}"); std::process::exit(1); } };
    // A non-unique app permits independent demo instances without forwarding to live mode.
    let app = Application::builder().application_id("io.quotra.Linux").flags(gio_flags()).build();
    { let backend=backend.clone(); app.connect_activate(move |app| build_ui(app, backend.clone(),demo)); }
    { let backend=backend.clone(); app.connect_shutdown(move |_| backend.borrow_mut().shutdown()); }
    // Arguments are parsed above; do not pass --demo to GApplication.
    app.run_with_args::<&str>(&[]);
}
fn gio_flags() -> gtk::gio::ApplicationFlags { gtk::gio::ApplicationFlags::NON_UNIQUE }
fn shell_tick(window: &ApplicationWindow, bar: &GtkBox, shell: &Shell) {
    let now=Instant::now();
    let mut s=shell.borrow_mut();
    if !s.ready {
        if !window.is_mapped() { return; }
        s.x11=x11::XShell::new(window); s.ready=true;
        if let Some(x)=&s.x11 {
            eprintln!("Quotra X11: always-on-top={}, Ctrl+Alt+F9={}",x.supports_above,x.hotkey);
            if x.supports_above { x.set_above(true); s.pending=Some((true,now)); }
            else { eprintln!("Window manager does not advertise _NET_WM_STATE_ABOVE; pin disabled."); }
            if !s.x11.as_ref().unwrap().hotkey { eprintln!("Global shortcut unavailable; auto-hide disabled to keep the bar reachable."); }
        } else { eprintln!("Non-X11 display: global shortcut, X11 movement and always-on-top are unavailable."); }
    }
    if s.x11.is_some() && !s.restore_position_checked && window.width()>0 && window.height()>0 {
        s.restore_position_checked=true;
        drop(s);
        restore_saved_position(window,shell);
        s=shell.borrow_mut();
    }
    let Some(x)=s.x11.as_ref() else { drop(s); refresh_pin(shell); return; };
    let above=(x.supports_above && window.is_mapped()).then(|| x.above());
    let key=x.hotkey && x.hotkey_pressed();
    let pointer=x.pointer();
    let position=if window.is_visible() {x.position()} else {None};
    let hotkey=x.hotkey;
    if let Some(pos)=position { s.last_position=Some(pos); }
    if window.is_mapped() && window.width()>0 { s.last_width=window.width()*window.scale_factor(); }
    // Window managers may discard EWMH state when a window is unmapped.
    // Reassert the previously confirmed pin only after it is mapped again.
    if s.restore_above && window.is_mapped() {
        if let Some(x)=&s.x11 { x.set_above(true); }
        s.pending=Some((true,now)); s.restore_above=false;
    }
    if let Some(actual)=above {
        if let Some((wanted,since))=s.pending {
            if actual==wanted {
                s.pending=None; s.pinned=actual; s.auto_hide=!actual && hotkey && s.shortcut_confirmed; s.idle_since=None;
                if !actual && hotkey && !s.shortcut_confirmed { eprintln!("Auto-hide waits for a successful Ctrl+Alt+F9; the X server may reserve it for VT switching."); }
            } else if now.duration_since(since)>Duration::from_secs(2) {
                eprintln!("Window manager did not confirm always-on-top={wanted}; keeping actual state.");
                s.pending=None; s.pinned=actual; s.auto_hide=false;
            }
        } else if actual!=s.pinned { s.pinned=actual; s.auto_hide=false; }
    }
    let key=key && s.last_key.is_none_or(|last| now.duration_since(last)>Duration::from_millis(350));
    if key {
        s.shortcut_confirmed=true;
        s.auto_hide=!s.pinned && hotkey && s.x11.as_ref().is_some_and(|x| x.supports_above) && s.pending.is_none();
        s.last_key=Some(now); s.idle_since=None;
        if window.is_visible() { s.restore_above=s.pinned; window.set_visible(false); }
        else { window.present(); if let (Some(x),Some((px,py)))=(&s.x11,s.last_position) { x.move_to(px,py); } s.suppress_until=Some(now+Duration::from_secs(3)); }
    } else if s.auto_hide && s.pending.is_none() {
        if window.is_visible() {
            let scale=window.scale_factor();
            let inside=match (pointer,position) { (Some((px,py)),Some((x,y))) => px>=x && px<x+window.width()*scale && py>=y && py<y+window.height()*scale, _=>true };
            if inside || has_visible_popover(bar) || s.suppress_until.is_some_and(|until| now<until) { s.idle_since=None; }
            else if let Some(start)=s.idle_since { if now.duration_since(start)>Duration::from_secs(2) { window.set_visible(false); s.idle_since=None; } }
            else { s.idle_since=Some(now); }
        } else if let (Some((px,py)),Some((x,y)))=(pointer,s.last_position) {
            // Edge reveal only where the bar was actually at the top of the X root.
            if y<=4 && py<=2 && px>=x && px<x+s.last_width {
                window.present(); if let Some(x11)=&s.x11 { x11.move_to(x,y); }
                s.suppress_until=Some(now+Duration::from_secs(3));
            }
        }
    }
    drop(s); refresh_pin(shell);
}
fn build_ui(app: &Application, backend: Rc<RefCell<Backend>>, demo: bool) {
    let launcher: Launcher = Rc::new(|uri| gtk::gio::AppInfo::launch_default_for_uri(uri, None::<&gtk::gio::AppLaunchContext>).map_err(|e| e.to_string()));
    build_ui_with_launcher(app,backend,demo,launcher);
}
// A GTK popover has its own X11 surface. KWin can minimize the parent
// without unmapping the GTK widget, so handle both paths.
fn follow_parent(window: &ApplicationWindow, view: &Rc<RefCell<BarView>>, menu: &Popover) {
    view.borrow().popups.register(menu, || {});
    let view = Rc::downgrade(view);
    let menu = menu.downgrade();
    let dismiss = move || {
        if let Some(view) = view.upgrade() {
            for row in &view.borrow().rows {
                row.restore_until.set(None);
                row.locked.set(false);
                row.in_button.set(false);
                row.in_pop.set(false);
                row.pop.set_visible(false);
                row.detail.stack.set_visible_child_name("detail");
            }
        }
        if let Some(menu) = menu.upgrade() { menu.set_visible(false); }
    };
    let on_unmap = dismiss.clone();
    window.connect_unmap(move |_| on_unmap());
    window.connect_realize(move |window| {
        if let Some(surface) = window.surface().and_then(|s| s.downcast::<gdk::Toplevel>().ok()) {
            let dismiss = dismiss.clone();
            surface.connect_state_notify(move |top| {
                if top.state().contains(gdk::ToplevelState::MINIMIZED) { dismiss(); }
            });
        }
    });
}

fn autostart_label(enabled: bool) -> &'static str {
    if enabled { "Linux 로그인 시 자동 실행: 켜짐" } else { "Linux 로그인 시 자동 실행: 꺼짐" }
}

fn build_ui_with_launcher(app: &Application, backend: Rc<RefCell<Backend>>, demo: bool, launcher: Launcher) {
    let css = gtk::CssProvider::new(); css.load_from_data(CSS);
    if let Some(display)=gdk::Display::default() { gtk::style_context_add_provider_for_display(&display,&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION); }
    let window=ApplicationWindow::builder().application(app).title(if demo { "Quotra — DEMO" } else { "Quotra" }).decorated(false).resizable(false).build();
    let bar=GtkBox::new(Orientation::Horizontal,0); bar.add_css_class("bar"); window.set_child(Some(&bar));
    let dark=Rc::new(Cell::new(settings::dark()));
    if !dark.get() { bar.add_css_class("light"); }
    let shell: Shell=Rc::new(RefCell::new(ShellState::default()));
    let menu=Popover::new(); menu.set_has_arrow(false); menu.set_parent(&bar);
    let menu_box=GtkBox::new(Orientation::Vertical,0); menu_box.add_css_class("menu");
    let shell_status=label("셸 기능 확인 중", "muted");
    shell_status.set_margin_start(8); shell_status.set_margin_end(8); shell_status.set_margin_top(5); shell_status.set_margin_bottom(5); shell_status.set_xalign(0.0);
    shell.borrow_mut().shell_status=Some(shell_status.downgrade()); menu_box.append(&shell_status);
    let tray_status=label("트레이 확인 중", "muted"); tray_status.set_xalign(0.0); tray_status.set_margin_start(8); menu_box.append(&tray_status);
    let feedback=label("", "muted"); feedback.set_wrap(true); feedback.set_xalign(0.0); feedback.set_margin_start(8); menu_box.append(&feedback);
    { let mut s=shell.borrow_mut(); s.tray_status=Some(tray_status.downgrade()); s.menu_feedback=Some(feedback.downgrade()); }
    let theme=Button::with_label("밝은 / 어두운 테마"); let refresh=Button::with_label("새로고침"); let quit=Button::with_label("종료");
    let autostart=Button::with_label(autostart_label(settings::autostart_enabled(demo)));
    menu_box.append(&theme); menu_box.append(&autostart); menu_box.append(&refresh); menu_box.append(&quit); menu.set_child(Some(&menu_box));
    { let bar=bar.clone(); let dark=dark.clone(); let feedback=feedback.clone(); theme.connect_clicked(move |_| { let d=!dark.get(); dark.set(d); if d {bar.remove_css_class("light");} else {bar.add_css_class("light");} match settings::set_dark(d) {Ok(())=>feedback.set_text("테마 저장됨"),Err(e)=>feedback.set_text(&format!("테마 저장 실패: {e}"))}; }); }
    { let feedback=feedback.clone(); autostart.connect_clicked(move |button| { let enable=!settings::autostart_enabled(demo); match settings::set_autostart(enable,demo) {
        Ok(()) => { button.set_label(autostart_label(enable)); feedback.set_text("자동 실행 설정 저장됨"); },
        Err(e) => feedback.set_text(&format!("자동 실행 설정 실패: {e}")),
    } }); }
    // Preserve the focused control across menu refresh: otherwise GTK may
    // focus the first (credit) button and scroll a locked detail off-screen.
    let menu_focus: Rc<RefCell<Option<glib::WeakRef<gtk::Widget>>>>=Rc::new(RefCell::new(None));
    // Some hosts call ContextMenu instead of rendering DBusMenu. Anchor the
    // existing bar menu only after the window and anchor are actually mapped;
    // if a compositor refuses the request, stop rather than positioning an
    // unmapped popup. Weak references avoid extending the window's lifetime.
    { let backend=backend.clone(); let weak_window=window.downgrade(); let weak_bar=bar.downgrade(); let weak_menu=menu.downgrade(); let menu_focus=menu_focus.clone();
      let generation=Rc::new(Cell::new(0u64));
      tray::install(&window,app,move || backend.borrow().refresh(),move || {
          let Some(window)=weak_window.upgrade() else { return }; window.present();
          if !tray_context_popup_supported(gtk::prelude::WidgetExt::display(&window).type_().name()) { return; }
          let serial=generation.get().wrapping_add(1); generation.set(serial);
          let generation=generation.clone(); let window=weak_window.clone(); let bar=weak_bar.clone(); let menu=weak_menu.clone(); let focus=menu_focus.clone();
          let mut attempts=0;
          glib::timeout_add_local(Duration::from_millis(30),move || {
              if generation.get()!=serial { return glib::ControlFlow::Break; }
              let (Some(window),Some(bar),Some(menu))=(window.upgrade(),bar.upgrade(),menu.upgrade()) else { return glib::ControlFlow::Break };
              if window.is_mapped() && bar.is_mapped() && menu.parent().is_some() && bar.width()>1 && bar.height()>1 {
                  // Keep the original bar focus if a host repeats ContextMenu
                  // while the same menu is already open.
                  if menu.is_visible() { return glib::ControlFlow::Break; }
                  *focus.borrow_mut()=gtk::prelude::RootExt::focus(&window).map(|w| w.downgrade());
                  menu.set_pointing_to(Some(&gdk::Rectangle::new(8,bar.height()/2,1,1)));
                  menu.popup(); return glib::ControlFlow::Break;
              }
              attempts+=1; if attempts>=67 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
          });
      },&tray_status);
    }
    { let backend=backend.clone(); let menu=menu.clone(); let menu_focus=menu_focus.clone(); refresh.connect_clicked(move |_| {
        backend.borrow().refresh();
        if let Some(focus)=menu_focus.borrow().as_ref().and_then(|w| w.upgrade()) { focus.grab_focus(); }
        menu.popdown();
    }); }
    { let app=app.clone(); quit.connect_clicked(move |_| app.quit()); }
    let right=GestureClick::new(); right.set_button(3); right.set_propagation_phase(gtk::PropagationPhase::Capture);
    { let menu=menu.clone(); let window=window.downgrade(); let menu_focus=menu_focus.clone(); right.connect_released(move |_,_,x,y| {
        *menu_focus.borrow_mut()=window.upgrade().and_then(|w| gtk::prelude::RootExt::focus(&w)).map(|w| w.downgrade());
        menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32,y as i32,1,1))); menu.popup();
    }); }
    bar.add_controller(right);
    { let menu=menu.clone(); window.connect_destroy(move |_| { if menu.parent().is_some() {menu.unparent();} }); }
    { let weak_window=window.downgrade(); let weak_bar=bar.downgrade(); let shell=shell.clone();
      glib::timeout_add_local(Duration::from_millis(100), move || {
          match (weak_window.upgrade(),weak_bar.upgrade()) {
              (Some(window),Some(bar)) => { shell_tick(&window,&bar,&shell); glib::ControlFlow::Continue },
              _ => glib::ControlFlow::Break
          }
      });
    }
    let view=Rc::new(RefCell::new(build_bar(&bar,demo,dark.clone(),&window,shell.clone(),launcher)));
    follow_parent(&window, &view, &menu);
    let last=Rc::new(RefCell::new(String::new()));
    let fit_window=window.clone();
    let update = move || {
        let (rows,credit) = { let backend=backend.borrow(); (backend.snapshot(),backend.credit()) };
        let key=fingerprint(&rows,&credit,dark.get());
        let mut view=view.borrow_mut();
        if *last.borrow()!=key { view.update(&rows,&credit); *last.borrow_mut()=key; }
        fit_bar(&fit_window,&view,&shell);
    };

    update(); window.present();
    glib::timeout_add_local(Duration::from_secs(1), move || { update(); glib::ControlFlow::Continue });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] #[ignore]
    fn pinned_popup_follows_parent() {
        gtk::init().unwrap();
        let window=ApplicationWindow::builder().title("Quotra popup test").decorated(false).build();
        let bar=GtkBox::new(Orientation::Horizontal,0);
        window.set_child(Some(&bar));
        let menu=Popover::new();
        menu.set_parent(&bar);
        let view=Rc::new(RefCell::new(build_bar(&bar,true,Rc::new(Cell::new(true)),&window,
            Rc::new(RefCell::new(ShellState::default())), Rc::new(|_|Ok(())))));
        follow_parent(&window,&view,&menu);
        let rows=Backend::start(Mode::Demo).unwrap().snapshot();
        view.borrow_mut().update(&rows,&None);
        window.present(); pump();
        for minimize in [true,false] {
            let v=view.borrow();
            let row=&v.rows[0];
            row.button.emit_clicked(); pump();
            assert!(row.locked.get() && row.pop.is_mapped());
            row.restore_until.set(Some(Instant::now()+Duration::from_secs(1)));
            if minimize && std::env::var_os("QUOTRA_TEST_KWIN_HIDE").is_some() {
                for _ in 0..12 {
                    pump();
                    if window.surface().unwrap().downcast::<gdk::Toplevel>().unwrap().state().contains(gdk::ToplevelState::MINIMIZED) {break;}
                }
                assert!(window.surface().unwrap().downcast::<gdk::Toplevel>().unwrap().state().contains(gdk::ToplevelState::MINIMIZED));
            } else if minimize {window.minimize();} else {window.set_visible(false);}
            pump(); pump();
            assert!(!row.pop.is_mapped() && !row.pop.get_visible());
            assert!(!row.locked.get() && row.restore_until.get().is_none());
            window.unminimize(); window.present(); pump();
            assert!(!row.pop.is_mapped());
        }
        menu.unparent();
        window.close();
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn exclusive_popups() {
        gtk::init().unwrap();
        let window = ApplicationWindow::builder().title("Quotra popup test").decorated(false).build();
        let bar = GtkBox::new(Orientation::Horizontal, 0);
        bar.set_can_target(false); // Drive synthetic clicks without hover from the desktop pointer.
        window.set_child(Some(&bar));
        let menu = Popover::new();
        menu.set_child(Some(&Label::new(Some("Menu"))));
        menu.set_parent(&bar);
        let view = Rc::new(RefCell::new(build_bar(&bar, true, Rc::new(Cell::new(true)),
            &window, Rc::new(RefCell::new(ShellState::default())), Rc::new(|_| Ok(())))));
        follow_parent(&window, &view, &menu);
        let rows = Backend::start(Mode::Demo).unwrap().snapshot();
        view.borrow_mut().update(&rows, &None);
        window.present();
        pump();
        view.borrow().rows[0].button.emit_clicked();
        pump();
        assert!(view.borrow().rows[0].pop.is_mapped());
        view.borrow_mut().update(&rows, &None);
        let v = view.borrow();
        let (a, b) = (&v.rows[0], &v.rows[1]);
        a.pop.popdown(); // queue the old refresh callback
        b.pop.popup(); // same path as pointer enter
        pump();
        assert!(!a.pop.is_mapped() && !a.locked.get() && a.restore_until.get().is_none());
        assert!(b.pop.is_mapped());
        b.button.emit_clicked();
        a.button.emit_clicked();
        pump();
        assert!(a.pop.is_mapped() && a.locked.get());
        assert!(!b.pop.is_mapped() && !b.locked.get());
        menu.popup();
        pump();
        assert!(menu.is_mapped() && !a.pop.is_mapped() && !a.locked.get());
        menu.popdown();
        menu.unparent();
        window.close();
    }

    #[test] #[ignore] fn provider_visibility() {
        gtk::init().unwrap();
        let mut row=Row{forecast:Forecast::Unavailable,id:"codex".into(),name:"Test".into(),primary_label:"".into(),secondary_label:"".into(),primary:None,secondary:None,primary_reset:None,secondary_reset:None,status:String::new()};
        let container=GtkBox::new(Orientation::Horizontal,0);
        let mut view=install_row(&container,&row,true,Rc::new(Cell::new(false)),&ScrolledWindow::new());
        assert!(!view.button.get_visible());
        for v in [Some(0.0),None,Some(0.4),Some(f64::NAN),Some(1.0)] { row.primary=v; view.update(&row,true,false); assert_eq!(view.button.get_visible(),valid(v).is_some()); }
    }
    #[test]
    fn windows_forecast_labels() {
        let estimate = |minutes,rate| forecast_text(Forecast::Estimate {minutes,rate,resets_first:false});
        assert_eq!(estimate(191,27.),("약 3시간 11분".into(),"27%p/h".into()));
        assert_eq!(estimate(8,37.5),("약 8분".into(),"37.5%p/h".into()));
        assert_eq!(forecast_text(Forecast::Collecting).0,"측정 중");
        assert_eq!(forecast_text(Forecast::Idle).0,"소모 속도 낮음");
    }
    #[test] fn values_are_remaining_not_used() { assert_eq!(percent(Some(0.86)),"86%"); assert_eq!(percent(Some(1.2)),"100%"); assert_eq!(percent(Some(-1.0)),"0%"); }
    #[test] fn window_labels_explicitly_say_remaining() { assert_eq!(window_label("세션"),"세션 잔여량"); assert_eq!(window_label("세션 잔여량"),"세션 잔여량"); }
    #[test] fn nonfinite_and_missing_are_unknown() { assert_eq!(percent(Some(f64::NAN)),"—"); assert_eq!(percent(Some(f64::INFINITY)),"—"); assert_eq!(percent(None),"—"); }
    #[test] fn threshold_boundaries() { assert_eq!(level(Some(0.0)),"empty"); assert_eq!(level(Some(0.1)),"danger"); assert_eq!(level(Some(0.2)),"warning"); assert_eq!(level(Some(0.201)),"normal"); }
    #[test] fn resets_are_safe_and_readable() { assert_eq!(reset_text(None,0),"정보 없음"); assert_eq!(reset_text(Some(0),100),"0분 후"); assert_eq!(reset_text(Some(90000),0),"1일 1시간 후"); assert_eq!(reset_text(Some(i64::MIN),i64::MAX),"0분 후"); }
    #[test] fn short_window_and_claude_primary_are_preferred() {
        let mut row = Row { forecast:Forecast::Unavailable, id:"codex".into(), name:"ChatGPT".into(), primary_label:"주간".into(), secondary_label:"세션".into(), primary:Some(0.92), secondary:Some(0.86), primary_reset:None, secondary_reset:None, status:String::new() };
        assert_eq!(remaining(&row),Some(0.86));
        row.secondary=Some(f64::NAN); assert_eq!(remaining(&row),Some(0.92));
        row.id="claude".into(); row.primary_label="5시간".into(); row.secondary=Some(0.86);
        assert_eq!(remaining(&row),Some(0.92));
    }
    #[test] fn connection_guidance_matches_linux_sources() {
        let codex=connection_help("codex").unwrap();
        for part in ["CODEX_HOME","HOME이 설정", "현재 작업 디렉터리가 아닌 HOME", "auth.json","account ID","키링 전용","app-server"] { assert!(codex.contains(part)); }
        let claude=connection_help("claude").unwrap();
        for part in ["OAuth","CLAUDE_CONFIG_DIR","HOME이 절대 경로", "현재 작업 디렉터리가 아닌 HOME", ".credentials.json","statusline","증명하지 못합니다"] { assert!(claude.contains(part)); }
        for (id,selector) in [("commandcode","provider=commandcode"),("opencode-go","provider=opencode-go")] {
            let text=connection_help(id).unwrap();
            for part in ["application=quotra-linux",selector,"secret-tool store","대화형","중복","명령 인자", "이미 실행 중", "DH 암호화", "시작하거나 잠금을 해제하지"] { assert!(text.contains(part),"{id}: {part}"); }
        }
        assert!(connection_help("unknown").is_none());
    }
    #[test] fn tray_context_popup_is_x11_only() {
        assert!(tray_context_popup_supported("GdkX11Display"));
        for name in ["GdkWaylandDisplay", "GdkBroadwayDisplay", "", "SomeX11Display"] { assert!(!tray_context_popup_supported(name)); }
    }
    #[test] fn help_status_is_allowlisted_and_demo_is_never_live() {
        for status in ["등록 안 됨","자격 증명 없음","자격 증명 조회 오류","조회 오류","연결됨"] {
            assert!(help_status(status,false).ends_with(status));
            assert_eq!(help_status(status,true),"DEMO / 오프라인 예시: 실제 연결 상태가 아닙니다.");
        }
        assert_eq!(help_status("synthetic credential and /private/path",false),"상태: 알 수 없음");
    }

    #[test]
    #[ignore = "requires isolated Xvfb/Openbox and xdotool; see DEVELOPMENT.md"]
    fn isolated_connection_help_pointer() {
        assert_eq!(std::env::var("QUOTRA_TEST_ISOLATED").as_deref(),Ok("1"));
        gtk::init().unwrap();
        let css=gtk::CssProvider::new(); css.load_from_data(CSS);
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(),&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        let app=Application::builder().application_id("io.quotra.Linux.HelpTest").flags(gio_flags()).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window=ApplicationWindow::builder().application(&app).decorated(false).resizable(false).build();
        let bar=GtkBox::new(Orientation::Horizontal,0); bar.add_css_class("bar"); window.set_child(Some(&bar));
        let shell: Shell=Rc::new(RefCell::new(ShellState::default()));
        let calls=Rc::new(Cell::new(0));
        let launcher: Launcher={ let calls=calls.clone(); Rc::new(move |_| {calls.set(calls.get()+1); Ok(())}) };
        // A demo backend is the only data source. Render copies as simulated live
        // rows so disconnected/error statuses can be exercised without live I/O.
        let backend=Backend::start(Mode::Demo).unwrap();
        let mut rows=backend.snapshot();
        // Keep synthetic quotas visible while exercising each help status.
        for row in &mut rows { row.status="등록 안 됨".into(); }
        let mut view=build_bar(&bar,false,Rc::new(Cell::new(true)),&window,shell.clone(),launcher);
        view.update(&rows,&None); fit_bar(&window,&view,&shell); window.present(); pump();
        shell_tick(&window,&bar,&shell); fit_bar(&window,&view,&shell); pump();
        let monitor=gdk::Display::default().unwrap().monitor_at_surface(&window.surface().unwrap()).unwrap().geometry();
        let area=(monitor.x(),monitor.y(),monitor.width(),monitor.height());
        let (wx,wy)=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        assert!(fits_area(wx,wy,window.width(),window.height(),area));
        for index in 0..rows.len() {
            let button=view.rows[index].button.clone(); let pop=view.rows[index].pop.clone();
            reach_by_wheel(&window,&view.scroll,&button,&shell);
            click_widget(&window,&view.scroll,&button,&shell); pump();
            assert!(view.rows[index].locked.get() && pop.is_mapped());
            let open=view.rows[index].detail.help_button.clone().unwrap();
            click_popup(&pop,&open,&shell); pump();
            assert_eq!(view.rows[index].detail.stack.visible_child_name().as_deref(),Some("help"));
            assert!(pop.is_mapped()); assert_popup_in_area(&pop,&shell,area);
            assert!(contains_label(&pop,"상태: 등록 안 됨"));
            assert!(contains_label(&pop,"출처는 인증되지 않습니다"));
            assert!(contains_label(&pop,connection_help(&rows[index].id).unwrap()));
            // Scroll the real help surface by mouse wheel, not by adjustment API.
            let help=view.rows[index].detail.stack.visible_child().unwrap();
            let mut c=help.first_child(); let mut help_scroll=None;
            while let Some(child)=c { c=child.next_sibling(); if let Ok(s)=child.downcast::<ScrolledWindow>() { help_scroll=Some(s); break; } }
            let help_scroll=help_scroll.unwrap(); let adj=help_scroll.vadjustment();
            assert!(adj.upper()>adj.page_size(),"help must be scrollable: {}",rows[index].id);
            let rect=help_scroll.compute_bounds(&pop).unwrap();
            let surface=pop.native().unwrap().surface().unwrap();
            let (px,py)=shell.borrow().x11.as_ref().unwrap().surface_position(&surface).unwrap();
            xtest(&["mousemove",&(px+(rect.x()+rect.width()/2.0) as i32).to_string(),&(py+(rect.y()+rect.height()/2.0) as i32).to_string(),"click","5"]); pump();
            assert!(adj.value()>0.0,"mouse wheel did not scroll help");
            xtest(&["click","--repeat","40","--delay","1","5"]); pump();
            assert!(adj.value()+adj.page_size()>=adj.upper()-1.0,"help end unreachable by mouse wheel");
            for status in ["자격 증명 없음","조회 오류","자격 증명 조회 오류"] {
                rows[index].status=status.into(); view.update(&rows,&None); fit_bar(&window,&view,&shell); pump();
                assert!(pop.is_mapped() && view.rows[index].locked.get());
                assert_eq!(view.rows[index].detail.help_status.as_ref().unwrap().text().as_str(),help_status(status,false));
            }
            if index==0 && view.scroll.hadjustment().upper()>view.scroll.hadjustment().page_size() {
                let other=view.rows.last().unwrap().button.clone();
                reach_by_wheel(&window,&view.scroll,&other,&shell); pump();
                assert!(!pop.is_visible() && !view.rows[index].locked.get(),"help must close when its anchor scrolls away");
                reach_by_wheel(&window,&view.scroll,&button,&shell);
                click_widget(&window,&view.scroll,&button,&shell); pump();
                click_popup(&pop,&open,&shell); pump(); assert!(pop.is_mapped());
            }
            click_popup(&pop,view.rows[index].detail.help_back.as_ref().unwrap(),&shell); pump();
            assert_eq!(view.rows[index].detail.stack.visible_child_name().as_deref(),Some("detail"));
            assert!(pop.is_mapped());
            click_popup(&pop,&open,&shell); pump(); assert!(pop.is_mapped());
            // Closing from the anchor while help is open must not restore it.
            click_widget(&window,&view.scroll,&button,&shell); pump();
            assert!(!pop.is_visible() && !view.rows[index].locked.get());
            for _ in 0..3 { pump(); assert!(!pop.is_visible()); }
            println!("HELP_POINTER {} statuses, scroll, refresh and close passed",rows[index].id);
        }
        // A removed provider's open help must never reopen after refresh.
        let last=view.rows.len()-1; let button=view.rows[last].button.clone(); let pop=view.rows[last].pop.clone();
        reach_by_wheel(&window,&view.scroll,&button,&shell); click_widget(&window,&view.scroll,&button,&shell); pump();
        click_popup(&pop,view.rows[last].detail.help_button.as_ref().unwrap(),&shell); pump(); assert!(pop.is_mapped());
        rows.remove(last); view.update(&rows,&None); pump();
        assert!(button.parent().is_none() && !pop.is_visible());
        for _ in 0..3 { pump(); assert!(!pop.is_visible()); }
        assert_eq!(calls.get(),0);
        window.destroy(); pump();
    }

    fn click_popup(pop: &Popover, widget: &impl IsA<gtk::Widget>, shell: &Shell) {
        let rect=widget.as_ref().compute_bounds(pop).unwrap();
        let surface=pop.native().unwrap().surface().unwrap();
        let (x,y)=shell.borrow().x11.as_ref().unwrap().surface_position(&surface).unwrap();
        xtest(&["mousemove",&(x+(rect.x()+rect.width()/2.0) as i32).to_string(),&(y+(rect.y()+rect.height()/2.0) as i32).to_string()]); pump();
        xtest(&["click","1"]);
    }

    // Run explicitly in a private Xvfb/Openbox/D-Bus session; no real URI is launched.
    #[test]
    #[ignore = "requires an isolated GTK display; see DEVELOPMENT.md"]
    fn isolated_refresh_and_billing_interactions() {
        assert_eq!(std::env::var("QUOTRA_TEST_ISOLATED").as_deref(), Ok("1"));
        gtk::init().unwrap();
        let css=gtk::CssProvider::new(); css.load_from_data(CSS);
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(),&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        let app=Application::builder().application_id("io.quotra.Linux.Test").flags(gio_flags()).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window=ApplicationWindow::builder().application(&app).decorated(false).resizable(false).build();
        let bar=GtkBox::new(Orientation::Horizontal,0); bar.add_css_class("bar"); window.set_child(Some(&bar));
        let calls=Rc::new(RefCell::new(Vec::<String>::new()));
        let fail=Rc::new(Cell::new(false));
        let launcher: Launcher = { let calls=calls.clone(); let fail=fail.clone(); Rc::new(move |uri| {
            calls.borrow_mut().push(uri.to_owned());
            if fail.get() { Err("synthetic failure".into()) } else { Ok(()) }
        }) };
        let shell: Shell=Rc::new(RefCell::new(ShellState::default()));
        let mut view=build_bar(&bar,true,Rc::new(Cell::new(true)),&window,shell.clone(),launcher);
        let backend=Backend::start(Mode::Demo).unwrap();
        let mut rows=backend.snapshot(); let mut credit=backend.credit();
        view.update(&rows,&credit); fit_bar(&window,&view,&shell); window.present(); pump();
        shell_tick(&window,&bar,&shell); fit_bar(&window,&view,&shell); pump();
        let monitor=gdk::Display::default().unwrap().monitor_at_surface(&window.surface().unwrap()).unwrap().geometry();
        let area=(monitor.x(),monitor.y(),monitor.width(),monitor.height());
        let (x,y)=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        assert!(fits_area(x,y,window.width(),window.height(),area));
        println!("REFRESH_FIT window={}x{}+{}+{} monitor={}x{}",window.width(),window.height(),x,y,monitor.width(),monitor.height());
        let button=view.rows[0].button.clone(); let pop=view.rows[0].pop.clone();
        let detail_root=view.rows[0].detail.root.clone();
        let detail_value=view.rows[0].detail.windows[0].value.clone();
        println!("REFRESH_STAGE reach row");
        reach_by_wheel(&window,&view.scroll,&button,&shell);
        println!("REFRESH_STAGE click row bounds={:?}",button.compute_bounds(&window));
        click_widget(&window,&view.scroll,&button,&shell); pump();
        println!("REFRESH_STAGE opened");
        assert!(pop.is_visible() && pop.is_mapped() && has_visible_popover(&bar));
        pump(); pump(); assert!(pop.is_visible());
        rows[0].secondary=Some(0.33); rows[0].status="synthetic refresh".into();
        credit=Some("약 $1.23".into());
        println!("REFRESH_STAGE updating");
        view.update(&rows,&credit); fit_bar(&window,&view,&shell); pump();
        println!("REFRESH_STAGE updated");
        assert_eq!(view.rows[0].button,button); assert_eq!(view.rows[0].pop,pop);
        assert_eq!(view.rows[0].detail.root,detail_root); assert_eq!(view.rows[0].detail.windows[0].value,detail_value);
        assert!(pop.is_visible() && pop.is_mapped());
        for _ in 0..6 { pump(); assert!(pop.is_visible() && pop.is_mapped()); }
        assert_popup_in_area(&pop,&shell,area);
        assert_eq!(view.rows[0].value.text().as_str(),"33%");
        assert_eq!(detail_value.text().as_str(),"33%");
        assert_eq!(view.rows[0].detail.windows[0].progress.fraction(),0.33);
        assert!(contains_label(&pop,"synthetic refresh"));
        assert!(contains_label(&pop,"33%"));
        // Lock state, not just GTK visibility, must survive the refresh.
        println!("REFRESH_STAGE toggle");
        assert!(view.rows[0].locked.get());
        click_widget(&window,&view.scroll,&button,&shell); pump(); assert!(!pop.is_visible());
        click_widget(&window,&view.scroll,&button,&shell); pump(); assert!(pop.is_visible());
        println!("REFRESH_STAGE reorder");
        rows.swap(0,1); view.update(&rows,&credit); fit_bar(&window,&view,&shell); pump();
        println!("REFRESH_STAGE reordered");
        assert_eq!(view.rows[1].button,button); assert!(pop.is_visible());
        let scroll_before=view.scroll.hadjustment().value();
        reach_by_wheel(&window,&view.scroll,&view.credit,&shell);
        if (view.scroll.hadjustment().value()-scroll_before).abs()>0.5 {
            assert!(!pop.is_visible() && !view.rows[1].locked.get(),"off-screen anchor must close on scroll");
            println!("REFRESH_SCROLL closed off-screen locked detail safely");
        }
        click_widget(&window,&view.scroll,&view.credit,&shell); pump();
        assert_eq!(&*calls.borrow(), &["https://platform.openai.com/settings/organization/billing/overview"]);
        fail.set(true); click_widget(&window,&view.scroll,&view.credit,&shell); pump();
        assert_eq!(calls.borrow().len(),2);
        assert_eq!(view.credit.tooltip_text().as_deref(),Some("결제 페이지를 열 수 없습니다"));
        if !view.rows[1].locked.get() {
            reach_by_wheel(&window,&view.scroll,&button,&shell);
            click_widget(&window,&view.scroll,&button,&shell); pump();
        }
        assert!(view.rows[1].locked.get() && pop.is_mapped());
        rows.remove(1); view.update(&rows,&credit); pump();
        assert!(button.parent().is_none() && !pop.is_visible());
        for _ in 0..5 { pump(); assert!(!pop.is_visible()); }
        view.update(&[],&None); assert!(!view.credit.is_visible() && view.empty.is_visible());
        window.destroy(); pump();
    }
    // Uses real XTest pointer events rather than emitting GTK signals. Run at
    // multiple isolated Xvfb resolutions (including one wider than the bar).
    #[test]
    #[ignore = "requires isolated Xvfb/Openbox and xdotool; see DEVELOPMENT.md"]
    fn isolated_responsive_pointer_interactions() {
        assert_eq!(std::env::var("QUOTRA_TEST_ISOLATED").as_deref(), Ok("1"));
        gtk::init().unwrap();
        let css=gtk::CssProvider::new(); css.load_from_data(CSS);
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(),&css,gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        let app=Application::builder().application_id("io.quotra.Linux.FitTest").flags(gio_flags()).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let window=ApplicationWindow::builder().application(&app).title("Quotra fit test").decorated(false).resizable(false).build();
        let bar=GtkBox::new(Orientation::Horizontal,0); bar.add_css_class("bar"); window.set_child(Some(&bar));
        let calls=Rc::new(Cell::new(0));
        let launcher: Launcher={ let calls=calls.clone(); Rc::new(move |_| { calls.set(calls.get()+1); Ok(()) }) };
        let shell: Shell=Rc::new(RefCell::new(ShellState::default()));
        let mut view=build_bar(&bar,true,Rc::new(Cell::new(true)),&window,shell.clone(),launcher);
        let backend=Backend::start(Mode::Demo).unwrap();
        view.update(&backend.snapshot(),&backend.credit());
        fit_bar(&window,&view,&shell); window.present(); pump();
        shell_tick(&window,&bar,&shell); fit_bar(&window,&view,&shell); pump();
        let display=gdk::Display::default().unwrap();
        let monitor=display.monitor_at_surface(&window.surface().unwrap()).unwrap().geometry();
        assert_eq!(window.scale_factor(),1,"test expects a one-to-one Xvfb pixel scale");
        let monitor_rect=(monitor.x(),monitor.y(),monitor.width(),monitor.height());
        let area=shell.borrow().x11.as_ref().unwrap().workarea(monitor_rect).unwrap_or(monitor_rect);
        let (x,y)=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        let (w,h)=(window.width(),window.height());
        println!("FIT monitor={}x{} area={area:?} window={}x{}+{}+{} rows={}",monitor.width(),monitor.height(),w,h,x,y,view.rows.len());
        assert!(fits_area(x,y,w,h,area));
        let adj=view.scroll.hadjustment();
        if monitor.width()>=1200 { assert!(adj.upper()<=adj.page_size()); assert_eq!(h,54); }
        else { assert!(adj.upper()>adj.page_size(),"narrow viewport must scroll"); assert!(view.scroll.hscrollbar().is_visible());
            let scrollbar=view.scroll.hscrollbar(); let bounds=scrollbar.compute_bounds(&window).unwrap();
            println!("SCROLLBAR mapped={} bounds={bounds:?}",scrollbar.is_mapped());
            assert!(scrollbar.is_mapped() && bounds.y()>=49.0);
            let (x,y)=shell.borrow().x11.as_ref().unwrap().position().unwrap();
            xtest(&["mousemove",&(x+(bounds.x()+bounds.width()*0.9) as i32).to_string(),&(y+(bounds.y()+bounds.height()/2.0) as i32).to_string()]); pump();
            println!("BAR PICK {:?} adj={} upper={} page={}",window.pick((bounds.x()+bounds.width()*0.9) as f64,(bounds.y()+bounds.height()/2.0) as f64,gtk::PickFlags::DEFAULT).map(|w| w.type_().name().to_string()),adj.value(),adj.upper(),adj.page_size());
            xtest(&["click","1"]); pump();
            println!("BAR AFTER {}",adj.value());
            assert!(adj.value()>0.0,"clicking scrollbar must scroll");
        }
        // Pin is a real window-manager request, confirmed by X11 readback.
        pump(); shell_tick(&window,&bar,&shell);
        if view.pin.is_sensitive() {
            let before=shell.borrow().x11.as_ref().unwrap().above();
            let (x,y)=widget_point(&window,&view.pin,&shell);
            xtest(&["mousemove",&x.to_string(),&y.to_string()]); pump(); xtest(&["click","1"]); pump();
            shell_tick(&window,&bar,&shell);
            assert_ne!(before,shell.borrow().x11.as_ref().unwrap().above());
            println!("PIN toggled by pointer");
        }
        // Drag the real handle vertically; the full-width narrow bar stays on-screen.
        let old=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        let (hx,hy)=widget_point(&window,&view.handle,&shell);
        xtest(&["mousemove",&hx.to_string(),&hy.to_string()]); pump();
        xtest(&["mousedown","1"]); pump();
        xtest(&["mousemove",&hx.to_string(),&(hy+25).to_string()]); pump();
        xtest(&["mouseup","1"]); pump();
        let new=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        assert!(new.1>old.1,"handle drag did not move the window: {old:?} -> {new:?}");
        println!("DRAG {old:?} -> {new:?}");
        for row in &view.rows {
            reach_by_wheel(&window,&view.scroll,&row.button,&shell);
            click_widget(&window,&view.scroll,&row.button,&shell);
            pump();
            if !row.pop.is_mapped() { let mut c=row.detail.root.first_child(); while let Some(w)=c { println!("DETAIL_CHILD {} {:?}",w.type_().name(),w.measure(Orientation::Horizontal,-1)); c=w.next_sibling(); } }
            assert!(row.locked.get() && row.pop.is_visible() && row.pop.is_mapped(),"{} locked={} visible={} mapped={} detail={:?} pop={:?}",row.id,row.locked.get(),row.pop.is_visible(),row.pop.is_mapped(),row.detail.root.measure(Orientation::Horizontal,-1),row.pop.native().and_then(|n| n.surface()).map(|s|(s.width(),s.height())));
            let surface=row.pop.native().unwrap().surface().unwrap();
            let (px,py)=shell.borrow().x11.as_ref().unwrap().surface_position(&surface).unwrap();
            println!("ROW {} popup={}x{}+{}+{} detail={} title={} status={}",row.id,surface.width(),surface.height(),px,py,row.detail.root.measure(Orientation::Horizontal,-1).1,row.detail.title.text(),row.detail.status.text());
            // GDK surface shadows may extend a few pixels past the work area.
            assert!(px>=area.0-4 && py>=area.1-4 && px+surface.width()<=area.0+area.2+4 && py+surface.height()<=area.1+area.3+4);
            click_widget(&window,&view.scroll,&row.button,&shell); pump();
            assert!(!row.locked.get() && !row.pop.is_visible());
        }
        reach_by_wheel(&window,&view.scroll,&view.credit,&shell);
        click_widget(&window,&view.scroll,&view.credit,&shell); pump();
        assert_eq!(calls.get(),1);
        println!("CREDIT_CLICKED rows={} scroll={}/{}",view.rows.len(),adj.value(),adj.upper());
        window.destroy(); pump();
    }
    // Exercise the production UI's actual refresh menu and timer with a fake
    // launcher. Demo refresh is a no-op in the backend, so the separate test
    // above also injects changed snapshots to verify detail continuity.
    #[test]
    #[ignore = "requires isolated Xvfb/Openbox and xdotool; see DEVELOPMENT.md"]
    fn isolated_demo_refresh_pointer() {
        assert_eq!(std::env::var("QUOTRA_TEST_ISOLATED").as_deref(),Ok("1"));
        gtk::init().unwrap();
        let app=Application::builder().application_id("io.quotra.Linux.DemoRefreshTest").flags(gio_flags()).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let backend=Rc::new(RefCell::new(Backend::start(Mode::Demo).unwrap()));
        let calls=Rc::new(RefCell::new(Vec::<String>::new()));
        let launcher: Launcher={ let calls=calls.clone(); Rc::new(move |uri| {calls.borrow_mut().push(uri.into()); Ok(())}) };
        build_ui_with_launcher(&app,backend.clone(),true,launcher); pump(); pump(); pump();
        let window=app.windows().into_iter().next().unwrap().downcast::<ApplicationWindow>().unwrap();
        let bar=window.child().unwrap().downcast::<GtkBox>().unwrap();
        let mut child=bar.first_child(); let (mut menu,mut scroll)=(None,None);
        while let Some(c)=child { child=c.next_sibling();
            if let Some(p)=c.downcast_ref::<Popover>() { menu=Some(p.clone()); }
            if let Some(s)=c.downcast_ref::<ScrolledWindow>() { scroll=Some(s.clone()); }
        }
        let menu=menu.unwrap(); let scroll=scroll.unwrap();
        let scroll_child=scroll.child().unwrap();
        let content=if let Some(viewport)=scroll_child.downcast_ref::<gtk::Viewport>() { viewport.child().unwrap() } else { scroll_child };
        let credit=content.first_child().unwrap().downcast::<Button>().unwrap();
        let rows=content.last_child().unwrap();
        let button=rows.first_child().unwrap().downcast::<Button>().unwrap();
        let mut child=button.first_child(); let mut pop=None;
        while let Some(c)=child { child=c.next_sibling(); if let Ok(p)=c.downcast::<Popover>() {pop=Some(p); break;} }
        let pop=pop.unwrap();
        let shell: Shell=Rc::new(RefCell::new(ShellState { x11: Some(x11::XShell::new(&window).unwrap()), ..Default::default() }));
        let monitor=gdk::Display::default().unwrap().monitor_at_surface(&window.surface().unwrap()).unwrap().geometry();
        let (wx,wy)=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        assert!(fits_area(wx,wy,window.width(),window.height(),(monitor.x(),monitor.y(),monitor.width(),monitor.height())));
        println!("DEMO_FIT {}x{}+{}+{} monitor={}x{}",window.width(),window.height(),wx,wy,monitor.width(),monitor.height());
        reach_by_wheel(&window,&scroll,&button,&shell);
        click_widget(&window,&scroll,&button,&shell); pump();
        assert!(pop.is_visible() && pop.is_mapped());
        let open=find_button(&pop,"연결 도움말").unwrap();
        click_popup(&pop,&open,&shell); pump();
        assert!(pop.is_mapped() && contains_label(&pop,"DEMO / 오프라인 예시"));
        // Right-click the fixed handle, then click the real refresh menu item.
        xtest(&["mousemove",&(wx+12).to_string(),&(wy+20).to_string()]); pump();
        println!("DEMO_BEFORE_MENU detail visible={} mapped={} focus_row={} focus_credit={}",pop.is_visible(),pop.is_mapped(),button.has_focus(),credit.has_focus());
        xtest(&["click","3"]); pump(); assert!(menu.is_mapped());
        println!("DEMO_MENU detail visible={} mapped={}",pop.is_visible(),pop.is_mapped());
        let menu_box=menu.child().unwrap(); let mut child=menu_box.first_child(); let mut refresh=None;
        while let Some(c)=child { child=c.next_sibling(); if let Some(b)=c.downcast_ref::<Button>() {
            if b.label().as_deref()==Some("새로고침") {refresh=Some(b.clone()); break;}
        }}
        let refresh=refresh.unwrap(); let clicked=Rc::new(Cell::new(false));
        { let clicked=clicked.clone(); refresh.connect_clicked(move |_| clicked.set(true)); }
        let rect=refresh.compute_bounds(&menu).unwrap();
        let surface=menu.native().unwrap().surface().unwrap();
        let (mx,my)=shell.borrow().x11.as_ref().unwrap().surface_position(&surface).unwrap();
        xtest(&["mousemove",&(mx+(rect.x()+rect.width()/2.0) as i32).to_string(),&(my+(rect.y()+rect.height()/2.0) as i32).to_string()]); pump();
        println!("DEMO_HOVER_REFRESH detail visible={} mapped={} adj={}",pop.is_visible(),pop.is_mapped(),scroll.hadjustment().value());
        xtest(&["click","1"]); pump(); println!("DEMO_CLICK_REFRESH detail visible={} mapped={} adj={}",pop.is_visible(),pop.is_mapped(),scroll.hadjustment().value()); assert!(clicked.get() && !menu.is_visible());
        for _ in 0..8 { pump(); assert!(pop.is_visible() && pop.is_mapped() && contains_label(&pop,"DEMO / 오프라인 예시"),"help closed after menu refresh"); }
        assert_popup_in_area(&pop,&shell,(monitor.x(),monitor.y(),monitor.width(),monitor.height()));
        println!("DEMO_REFRESH clicked, detail remained mapped through timer ticks");
        reach_by_wheel(&window,&scroll,&credit,&shell);
        click_widget(&window,&scroll,&credit,&shell); pump();
        assert_eq!(&*calls.borrow(), &[OPENAI_BILLING_URI]);
        println!("DEMO_BILLING injected URI verified");
        window.destroy(); backend.borrow_mut().shutdown(); pump();
    }
    #[test]
    #[ignore = "requires an isolated Xvfb/Openbox and D-Bus session; see DEVELOPMENT.md"]
    fn isolated_unmapped_tray_context() {
        assert_eq!(std::env::var("QUOTRA_TEST_ISOLATED").as_deref(),Ok("1"));
        gtk::init().unwrap();
        let app=Application::builder().application_id("io.quotra.Linux.UnmappedTrayTest").flags(gio_flags()).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let backend=Rc::new(RefCell::new(Backend::start(Mode::Demo).unwrap()));
        build_ui(&app,backend.clone(),true); pump(); pump();
        let window=app.windows().into_iter().next().unwrap().downcast::<ApplicationWindow>().unwrap();
        let bar=window.child().unwrap().downcast::<GtkBox>().unwrap();
        let mut child=bar.first_child(); let mut menu=None;
        while let Some(c)=child { child=c.next_sibling(); if let Ok(p)=c.downcast::<Popover>() { menu=Some(p); break; } }
        let menu=menu.unwrap();
        bar.set_visible(false); pump();
        assert!(window.is_mapped() && !bar.is_mapped());
        let conn=gtk::gio::bus_get_sync(gtk::gio::BusType::Session,None::<&gtk::gio::Cancellable>).unwrap();
        let name=conn.unique_name().unwrap();
        let mut call=std::process::Command::new("gdbus").args(["call","--session","--dest",name.as_str(),"--object-path","/StatusNotifierItem","--method","org.kde.StatusNotifierItem.ContextMenu","--","0","0"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        // Run longer than the bounded retry window and prove that a later map
        // does not resurrect the stale request.
        for _ in 0..10 { pump(); assert!(!menu.is_visible() && !menu.is_mapped()); }
        assert!(call.wait().unwrap().success());
        bar.set_visible(true); pump(); pump();
        assert!(bar.is_mapped() && !menu.is_visible() && !menu.is_mapped());
        println!("UNMAPPED_TRAY_CONTEXT safely timed out without a delayed popup");
        window.destroy(); backend.borrow_mut().shutdown(); pump();
    }
    #[test]
    #[ignore = "requires isolated Xvfb/Openbox and xdotool; see DEVELOPMENT.md"]
    fn isolated_context_menu_interactions() {
        assert_eq!(std::env::var("QUOTRA_TEST_ISOLATED").as_deref(),Ok("1"));
        gtk::init().unwrap();
        let app=Application::builder().application_id("io.quotra.Linux.MenuTest").flags(gio_flags()).build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let backend=Rc::new(RefCell::new(Backend::start(Mode::Demo).unwrap()));
        build_ui(&app,backend.clone(),true); pump(); pump(); pump();
        let window=app.windows().into_iter().next().unwrap().downcast::<ApplicationWindow>().unwrap();
        let bar=window.child().unwrap().downcast::<GtkBox>().unwrap();
        let mut child=bar.first_child(); let mut menu=None;
        while let Some(c)=child { child=c.next_sibling(); if let Ok(p)=c.downcast::<Popover>() { menu=Some(p); break; } }
        let menu=menu.unwrap();
        let xshell=x11::XShell::new(&window).unwrap();
        let (wx,wy)=xshell.surface_position(&window.surface().unwrap()).unwrap();
        xtest(&["mousemove",&(wx+12).to_string(),&(wy+20).to_string()]); pump(); pump();
        println!("BEFORE_MENU window={}x{}+{}+{} pick={:?}",window.width(),window.height(),wx,wy,window.pick(12.0,20.0,gtk::PickFlags::DEFAULT).map(|w| w.type_().name().to_string()));
        xtest(&["mousedown","3"]); pump(); println!("MENU pressed visible={} mapped={}",menu.is_visible(),menu.is_mapped()); xtest(&["mouseup","3"]); pump(); println!("MENU released visible={} mapped={}",menu.is_visible(),menu.is_mapped()); assert!(menu.is_mapped(),"right-click menu did not open");
        let surface=menu.native().unwrap().surface().unwrap();
        let (px,py)=xshell.surface_position(&surface).unwrap();
        let monitor=gdk::Display::default().unwrap().monitor_at_surface(&window.surface().unwrap()).unwrap().geometry();
        println!("MENU popup={}x{}+{}+{} monitor={}x{}",surface.width(),surface.height(),px,py,monitor.width(),monitor.height());
        assert!(px>=monitor.x()-4 && py>=monitor.y()-4 && px+surface.width()<=monitor.x()+monitor.width()+4 && py+surface.height()<=monitor.y()+monitor.height()+4);
        let menu_box=menu.child().unwrap(); let mut buttons=Vec::new(); let mut child=menu_box.first_child();
        while let Some(c)=child { child=c.next_sibling(); if let Ok(b)=c.downcast::<Button>() { buttons.push(b); } }
        assert_eq!(buttons.len(),4);
        let click=|button:&Button| {
            let bounds=button.compute_bounds(&menu).unwrap();
            let (px,py)=xshell.surface_position(&menu.native().unwrap().surface().unwrap()).unwrap();
            let x=px+(bounds.x()+bounds.width()/2.0) as i32; let y=py+(bounds.y()+bounds.height()/2.0) as i32;
            xtest(&["mousemove",&x.to_string(),&y.to_string()]); pump(); xtest(&["click","1"]); pump();
        };
        assert!(settings::dark()); click(&buttons[0]); assert!(!settings::dark() && bar.has_css_class("light"));
        click(&buttons[1]); assert!(settings::autostart_enabled(true));
        click(&buttons[1]); assert!(!settings::autostart_enabled(true));
        click(&buttons[2]); assert!(!menu.is_visible());
        let quit_clicked=Rc::new(Cell::new(false));
        { let hit=quit_clicked.clone(); buttons[3].connect_clicked(move |_| hit.set(true)); }
        xtest(&["mousemove",&(wx+12).to_string(),&(wy+20).to_string()]); pump(); pump();
        xtest(&["click","3"]); pump(); assert!(menu.is_mapped());
        click(&buttons[3]); assert!(quit_clicked.get());
        println!("MENU theme persisted, autostart toggled, refresh and quit clicked");
        window.destroy(); pump(); build_ui(&app,backend.clone(),true); pump();
        let second=app.windows().into_iter().find(|w| w.is_visible()).unwrap();
        assert!(second.child().unwrap().has_css_class("light"));
        println!("THEME restored on rebuild");
        second.destroy(); backend.borrow_mut().shutdown(); pump();
    }

    fn assert_popup_in_area(pop: &Popover, shell: &Shell, area: Rect) {
        let surface=pop.native().unwrap().surface().unwrap();
        let (x,y)=shell.borrow().x11.as_ref().unwrap().surface_position(&surface).unwrap();
        println!("DETAIL_BOUNDS {}x{}+{}+{} area={area:?}",surface.width(),surface.height(),x,y);
        // X11 surface shadows may extend a few pixels outside the work area.
        assert!(x>=area.0-4 && y>=area.1-4 && x+surface.width()<=area.0+area.2+4 && y+surface.height()<=area.1+area.3+4);
    }
    fn xtest(args: &[&str]) {
        let status=std::process::Command::new("xdotool").args(args).status().unwrap();
        assert!(status.success(),"xdotool {args:?}");
    }
    fn widget_point(window: &ApplicationWindow, widget: &impl IsA<gtk::Widget>, shell: &Shell) -> (i32,i32) {
        let rect=widget.as_ref().compute_bounds(window).unwrap();
        let (x,y)=shell.borrow().x11.as_ref().unwrap().position().unwrap();
        (x+(rect.x()+rect.width()/2.0) as i32,y+(rect.y()+rect.height()/2.0) as i32)
    }
    fn click_widget(window: &ApplicationWindow, scroll: &ScrolledWindow, widget: &impl IsA<gtk::Widget>, shell: &Shell) {
        let rect=widget.as_ref().compute_bounds(scroll).unwrap();
        assert!(rect.x()+rect.width()/2.0>=0.0 && rect.x()+rect.width()/2.0<=scroll.width() as f32,"button centre outside viewport: {rect:?}");
        let (x,y)=widget_point(window,widget,shell);
        xtest(&["mousemove",&x.to_string(),&y.to_string()]); pump();
        xtest(&["click","1"]);
    }
    fn reach_by_wheel(window: &ApplicationWindow, scroll: &ScrolledWindow, widget: &impl IsA<gtk::Widget>, shell: &Shell) {
        for _ in 0..100 {
            let rect=widget.as_ref().compute_bounds(scroll).unwrap();
            let centre=rect.x()+rect.width()/2.0;
            if centre>=0.0 && centre<scroll.width() as f32 { return; }
            let button=if centre<0.0 {"6"} else {"7"};
            let (x,y)=widget_point(window,scroll,shell);
            xtest(&["mousemove",&x.to_string(),&y.to_string(),"click",button]);
            pump();
        }
        panic!("could not reach widget via horizontal wheel");
    }
    fn pump() {
        let context=glib::MainContext::default();
        let until=Instant::now()+Duration::from_millis(250);
        while Instant::now()<until {
            while context.pending() { context.iteration(false); }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn contains_label(w: &impl IsA<gtk::Widget>, text: &str) -> bool {
        if let Some(l)=w.as_ref().downcast_ref::<Label>() { if l.text().contains(text) { return true; } }
        let mut child=w.as_ref().first_child();
        while let Some(c)=child { if contains_label(&c,text) { return true; } child=c.next_sibling(); }
        false
    }
    fn find_button(w: &impl IsA<gtk::Widget>, text: &str) -> Option<Button> {
        if let Some(button)=w.as_ref().downcast_ref::<Button>() { if button.label().as_deref()==Some(text) { return Some(button.clone()); } }
        let mut child=w.as_ref().first_child();
        while let Some(c)=child { if let Some(button)=find_button(&c,text) { return Some(button); } child=c.next_sibling(); }
        None
    }
}
