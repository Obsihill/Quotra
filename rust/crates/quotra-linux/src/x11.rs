//! Small, X11-only shell adapter. Never called for a Wayland GDK display.
//! Xlib is used on a private connection, on the GTK main thread only.
use gtk::{gdk, glib, prelude::*};
use glib::translate::ToGlibPtr;
use std::{ffi::{c_char, c_int, c_long, c_uchar, c_uint, c_ulong, c_void, CString}, ptr, sync::atomic::{AtomicBool, Ordering}};

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
#[repr(C)]
struct ClientMessage { kind: c_int, serial: c_ulong, send_event: c_int, display: *mut Display, window: Window, message_type: Atom, format: c_int, data: [c_long; 5] }
#[repr(C)]
struct KeyEvent { kind:c_int, serial:c_ulong, send_event:c_int, display:*mut Display, window:Window, root:Window, subwindow:Window, time:c_ulong, x:c_int, y:c_int, x_root:c_int, y_root:c_int, state:c_uint, keycode:c_uint, same_screen:c_int }
#[repr(C)]
union Event { kind: c_int, key: std::mem::ManuallyDrop<KeyEvent>, client: std::mem::ManuallyDrop<ClientMessage>, pad: [c_long; 24] }
#[link(name="X11")]
extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut Display;
    fn XCloseDisplay(d: *mut Display) -> c_int;
    fn XDefaultRootWindow(d: *mut Display) -> Window;
    fn XInternAtom(d: *mut Display, name: *const c_char, only: c_int) -> Atom;
    fn XGetWindowProperty(d: *mut Display, w: Window, property: Atom, offset: c_long, length: c_long, delete: c_int, requested: Atom, actual: *mut Atom, format: *mut c_int, count: *mut c_ulong, after: *mut c_ulong, data: *mut *mut c_uchar) -> c_int;
    fn XFree(data: *mut c_void) -> c_int;
    fn XSendEvent(d: *mut Display, w: Window, propagate: c_int, mask: c_long, event: *mut Event) -> c_int;
    fn XFlush(d: *mut Display) -> c_int;
    fn XSync(d: *mut Display, discard: c_int) -> c_int;
    fn XPending(d: *mut Display) -> c_int;
    fn XNextEvent(d: *mut Display, event: *mut Event) -> c_int;
    fn XKeysymToKeycode(d: *mut Display, keysym: c_ulong) -> u8;
    fn XGrabKey(d: *mut Display, code: c_int, modifiers: c_uint, w: Window, owner: c_int, pointer_mode: c_int, keyboard_mode: c_int) -> c_int;
    fn XUngrabKey(d: *mut Display, code: c_int, modifiers: c_uint, w: Window) -> c_int;
    fn XSetErrorHandler(handler: Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>) -> Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>;
    fn XMoveWindow(d: *mut Display, w: Window, x: c_int, y: c_int) -> c_int;
    fn XTranslateCoordinates(d: *mut Display, src: Window, dest: Window, x: c_int, y: c_int, rx: *mut c_int, ry: *mut c_int, child: *mut Window) -> c_int;
    fn XQueryPointer(d: *mut Display, w: Window, root: *mut Window, child: *mut Window, rx: *mut c_int, ry: *mut c_int, wx: *mut c_int, wy: *mut c_int, mask: *mut c_uint) -> c_int;
}
#[link(name="gtk-4")]
extern "C" { fn gdk_x11_surface_get_xid(surface: *mut gdk::ffi::GdkSurface) -> Window; }
static GRAB_ERROR: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn capture_error(_: *mut Display, _: *mut c_void) -> c_int { GRAB_ERROR.store(true, Ordering::SeqCst); 0 }
const MODS: [c_uint; 4] = [4|8, 4|8|2, 4|8|16, 4|8|2|16]; // Ctrl+Alt, Caps Lock and usual Num Lock
fn matches_shortcut(kind: c_int, code: c_uint, state: c_uint, expected: u8) -> bool {
    kind == 2 && expected != 0 && code == expected as c_uint && state & 12 == 12
}

pub struct XShell { d: *mut Display, root: Window, xid: Window, above: Atom, state: Atom, pub supports_above: bool, pub hotkey: bool, keycode: u8 }
impl XShell {
    pub fn new(window: &gtk::ApplicationWindow) -> Option<Self> {
        let surface = window.surface()?;
        if !surface.display().type_().name().contains("X11") { return None; }
        unsafe {
            let d = XOpenDisplay(ptr::null()); if d.is_null() { return None; }
            let root = XDefaultRootWindow(d);
            let xid = gdk_x11_surface_get_xid(surface.to_glib_none().0);
            let atom = |name: &str| XInternAtom(d, CString::new(name).unwrap().as_ptr(), 0);
            let above=atom("_NET_WM_STATE_ABOVE"); let state=atom("_NET_WM_STATE");
            let mut shell=Self {d,root,xid,above,state,supports_above:false,hotkey:false,keycode:0};
            shell.supports_above=shell.property(root, atom("_NET_SUPPORTED")).contains(&above);
            shell.keycode=XKeysymToKeycode(d, 0xffc6); // XK_F9
            // A successful X grab is not desktop-global through Xwayland, WSLg,
            // or a forwarded display. Require a positively identified local X11
            // session; uncertain environments stay visible rather than get stuck.
            let display=std::env::var("DISPLAY").unwrap_or_default();
            let local_display=display.starts_with(':') || display.starts_with("unix:");
            let native_session=std::env::var("XDG_SESSION_TYPE").as_deref()==Ok("x11")
                && std::env::var_os("WAYLAND_DISPLAY").is_none()
                && std::env::var_os("WSL_DISTRO_NAME").is_none()
                && std::env::var_os("WSL_INTEROP").is_none()
                && local_display;
            if shell.keycode != 0 && native_session {
                // XGrabKey errors are asynchronous. Trap and synchronously check all grabs;
                // restore GDK's process-wide handler immediately, then release partial grabs.
                XSync(d,0); GRAB_ERROR.store(false,Ordering::SeqCst);
                let old=XSetErrorHandler(Some(capture_error));
                for m in MODS { XGrabKey(d,shell.keycode as c_int,m,root,0,1,1); }
                XSync(d,0); XSetErrorHandler(old);
                shell.hotkey=!GRAB_ERROR.load(Ordering::SeqCst);
                if !shell.hotkey { for m in MODS { XUngrabKey(d,shell.keycode as c_int,m,root); } XSync(d,0); }
            }
            Some(shell)
        }
    }
    fn property(&self, window: Window, property: Atom) -> Vec<Atom> { unsafe {
        let (mut actual,mut format,mut count,mut after,mut data)=(0,0,0,0,ptr::null_mut());
        let result=XGetWindowProperty(self.d,window,property,0,4096,0,4, &mut actual,&mut format,&mut count,&mut after,&mut data); // XA_ATOM
        let result=if result==0 && actual==4 && format==32 && !data.is_null() { std::slice::from_raw_parts(data as *const Atom,count as usize).to_vec() } else {Vec::new()};
        if !data.is_null() { XFree(data.cast()); } result
    }}
    fn cardinals(&self, name: &str) -> Vec<u32> { unsafe {
        let atom=XInternAtom(self.d,CString::new(name).unwrap().as_ptr(),1);
        if atom==0 { return Vec::new(); }
        let (mut actual,mut format,mut count,mut after,mut data)=(0,0,0,0,ptr::null_mut());
        let status=XGetWindowProperty(self.d,self.root,atom,0,4096,0,6,&mut actual,&mut format,&mut count,&mut after,&mut data);
        let values=if status==0 && actual==6 && format==32 && !data.is_null() {
            std::slice::from_raw_parts(data as *const c_ulong,count as usize).iter().map(|v| *v as u32).collect()
        } else { Vec::new() };
        if !data.is_null() { XFree(data.cast()); }
        values
    }}
    pub fn workarea(&self, monitor: (i32,i32,i32,i32)) -> Option<(i32,i32,i32,i32)> {
        let desktop=*self.cardinals("_NET_CURRENT_DESKTOP").first()? as usize;
        let areas=self.cardinals("_NET_WORKAREA");
        let start=desktop.checked_mul(4)?;
        let area=areas.get(start..start.checked_add(4)?)?;
        intersection(monitor,(area[0] as i32,area[1] as i32,area[2] as i32,area[3] as i32))
    }
    pub fn above(&self) -> bool { self.property(self.xid,self.state).contains(&self.above) }
    pub fn set_above(&self, enabled: bool) { unsafe {
        let mut ev=Event { client: std::mem::ManuallyDrop::new(ClientMessage { kind:33, serial:0,send_event:1,display:self.d,window:self.xid,message_type:self.state,format:32,data:[if enabled {1} else {0},self.above as c_long,0,1,0] }) };
        XSendEvent(self.d,self.root,0,(1<<19)|(1<<20),&mut ev); XFlush(self.d);
    }}
    pub fn position(&self) -> Option<(i32,i32)> { unsafe {
        let (mut x,mut y,mut child)=(0,0,0);
        if XTranslateCoordinates(self.d,self.xid,self.root,0,0,&mut x,&mut y,&mut child)!=0 {Some((x,y))} else {None}
    }}
    #[cfg(test)]
    pub fn surface_position(&self, surface: &gdk::Surface) -> Option<(i32,i32)> { unsafe {
        let xid=gdk_x11_surface_get_xid(surface.to_glib_none().0);
        let (mut x,mut y,mut child)=(0,0,0);
        if XTranslateCoordinates(self.d,xid,self.root,0,0,&mut x,&mut y,&mut child)!=0 {Some((x,y))} else {None}
    }}
    pub fn move_to(&self, x:i32, y:i32) { unsafe { XMoveWindow(self.d,self.xid,x,y); XFlush(self.d); } }
    pub fn pointer(&self) -> Option<(i32,i32)> { unsafe {
        let (mut root,mut child,mut x,mut y,mut wx,mut wy,mut mask)=(0,0,0,0,0,0,0);
        if XQueryPointer(self.d,self.root,&mut root,&mut child,&mut x,&mut y,&mut wx,&mut wy,&mut mask)!=0 {Some((x,y))} else {None}
    }}
    pub fn hotkey_pressed(&self) -> bool { unsafe {
        let mut found=false;
        while XPending(self.d)>0 {
            let mut ev=Event {pad:[0;24]}; XNextEvent(self.d,&mut ev);
            if ev.kind==2 && matches_shortcut(ev.kind,ev.key.keycode,ev.key.state,self.keycode) { found=true; }
        }
        found
    }}
}
fn intersection(a: (i32,i32,i32,i32), b: (i32,i32,i32,i32)) -> Option<(i32,i32,i32,i32)> {
    let (ax,ay,aw,ah)=(a.0 as i64,a.1 as i64,a.2 as i64,a.3 as i64);
    let (bx,by,bw,bh)=(b.0 as i64,b.1 as i64,b.2 as i64,b.3 as i64);
    if aw<=0 || ah<=0 || bw<=0 || bh<=0 || ay.max(by)>= (ay+ah).min(by+bh) { return None; }
    let (x,y)=(ax.max(bx),ay.max(by));
    let (width,height)=((ax+aw).min(bx+bw)-x,(ay+ah).min(by+bh)-y);
    (width>0 && width<=i32::MAX as i64 && height>0 && height<=i32::MAX as i64)
        .then_some((x as i32,y as i32,width as i32,height as i32))
}
impl Drop for XShell { fn drop(&mut self) { unsafe { XCloseDisplay(self.d); } } }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_f9_keypress_with_control_and_alt_toggles() {
        for mask in MODS { assert!(matches_shortcut(2,75,mask,75)); }
        assert!(!matches_shortcut(3,75,12,75)); // key release
        assert!(!matches_shortcut(2,37,12,75)); // modifier press during active grab
        assert!(!matches_shortcut(2,75,4,75));
        assert!(!matches_shortcut(2,75,8,75));
        assert!(!matches_shortcut(2,0,12,0));
    }
    #[test]
    fn workarea_intersection_handles_panels_and_invalid_rectangles() {
        assert_eq!(intersection((0,0,800,600),(100,20,700,580)),Some((100,20,700,580)));
        assert_eq!(intersection((-800,0,800,600),(-700,0,1500,600)),Some((-700,0,700,600)));
        assert_eq!(intersection((0,0,800,600),(900,0,50,600)),None);
        assert_eq!(intersection((0,0,800,600),(0,700,800,100)),None);
        assert_eq!(intersection((0,0,800,600),(0,0,-1,600)),None);
    }
}
