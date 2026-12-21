//! StatusNotifierItem and DBusMenu. The window is never hidden by tray actions:
//! watcher/host presence is not proof that the user can actually see an icon.
use gtk::{gio, glib, prelude::*};
use glib::{variant::ObjectPath, Variant};
use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Duration};

const SNI: &str = r#"<node><interface name='org.kde.StatusNotifierItem'>
<method name='Activate'><arg type='i' direction='in'/><arg type='i' direction='in'/></method>
<method name='SecondaryActivate'><arg type='i' direction='in'/><arg type='i' direction='in'/></method>
<method name='ContextMenu'><arg type='i' direction='in'/><arg type='i' direction='in'/></method>
<method name='Scroll'><arg type='i' direction='in'/><arg type='s' direction='in'/></method>
<property name='Category' type='s' access='read'/><property name='Id' type='s' access='read'/><property name='Title' type='s' access='read'/><property name='Status' type='s' access='read'/><property name='WindowId' type='u' access='read'/><property name='IconName' type='s' access='read'/><property name='IconPixmap' type='a(iiay)' access='read'/><property name='IconThemePath' type='s' access='read'/><property name='ItemIsMenu' type='b' access='read'/><property name='Menu' type='o' access='read'/>
</interface></node>"#;
const MENU: &str = r#"<node><interface name='com.canonical.dbusmenu'>
<method name='GetLayout'><arg type='i' direction='in'/><arg type='i' direction='in'/><arg type='as' direction='in'/><arg type='u' direction='out'/><arg type='(ia{sv}av)' direction='out'/></method>
<method name='GetGroupProperties'><arg type='ai' direction='in'/><arg type='as' direction='in'/><arg type='a(ia{sv})' direction='out'/></method>
<method name='GetProperty'><arg type='i' direction='in'/><arg type='s' direction='in'/><arg type='v' direction='out'/></method>
<method name='Event'><arg type='i' direction='in'/><arg type='s' direction='in'/><arg type='v' direction='in'/><arg type='u' direction='in'/></method>
<method name='AboutToShow'><arg type='i' direction='in'/><arg type='b' direction='out'/></method>
<property name='Version' type='u' access='read'/><property name='TextDirection' type='s' access='read'/><property name='Status' type='s' access='read'/><property name='IconThemePath' type='as' access='read'/>
<signal name='LayoutUpdated'><arg type='u'/><arg type='i'/></signal>
</interface></node>"#;
// Straight-alpha RGBA frames extracted from quotra-widget/assets/Quotra.ico.
// Embedded in the executable: no icon theme or source tree is needed at runtime.
const ICONS: &[(i32, i32, &[u8])] = &[
    (16, 16, include_bytes!("../assets/quotra-16.rgba")),
    (32, 32, include_bytes!("../assets/quotra-32.rgba")),
    (48, 48, include_bytes!("../assets/quotra-48.rgba")),
    (64, 64, include_bytes!("../assets/quotra-64.rgba")),
];

// SNI specifies ARGB32 in network byte order, i.e. bytes A, R, G, B,
// independently of host endianness. Do not premultiply the color channels.
fn icon_pixmap(width: i32, height: i32, rgba: &[u8]) -> Option<(i32, i32, Vec<u8>)> {
    const MAX_DIMENSION: i32 = 256;
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return None;
    }
    let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if rgba.len() != len { return None; }
    let mut argb = Vec::with_capacity(len);
    for px in rgba.chunks_exact(4) {
        argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    Some((width, height, argb))
}

fn icon_name(pixmaps: &[(i32, i32, Vec<u8>)]) -> &'static str {
    // Hosts may prefer IconName over IconPixmap, so only use the generic
    // fallback if no embedded frame could be supplied.
    if pixmaps.is_empty() { "utilities-system-monitor" } else { "" }
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn icon_bytes_bounds_and_fallback() {
        let rgba = [10, 20, 30, 0, 200, 150, 100, 128];
        let pixmap = icon_pixmap(2, 1, &rgba).unwrap();
        assert_eq!(pixmap, (2, 1, vec![0, 10, 20, 30, 128, 200, 150, 100]));
        assert_eq!(icon_name(&[pixmap]), "");
        assert_eq!(icon_name(&[]), "utilities-system-monitor");
        for (w, h) in [(0, 1), (-1, 1), (1, 0), (257, 1), (1, 257), (i32::MAX, i32::MAX)] {
            assert!(icon_pixmap(w, h, &rgba).is_none());
        }
        assert!(icon_pixmap(1, 1, &rgba).is_none());
        assert!(icon_pixmap(2, 1, &rgba[..7]).is_none());
        for &(w, h, data) in ICONS {
            assert!(icon_pixmap(w, h, data).is_some());
        }
    }
}

fn properties(id:i32) -> HashMap<String, Variant> {
    let mut m=HashMap::new();
    if id==0 { m.insert("children-display".into(),"submenu".to_variant()); }
    else if let Some(text)=match id { 1=>Some("Show Quotra"),2=>Some("Refresh"),3=>Some("Quit"),_=>None } {
        m.insert("label".into(),text.to_variant()); m.insert("enabled".into(),true.to_variant()); m.insert("visible".into(),true.to_variant());
    } m
}
fn layout(id:i32, depth:i32) -> Variant {
    let children: Vec<Variant>=if id==0 && depth!=0 { (1..=3).map(|i| layout(i,0)).collect() } else { vec![] };
    (id,properties(id),children).to_variant()
}
fn get_sync(conn:&gio::DBusConnection, name:&str,path:&str,iface:&str,method:&str,args:Option<&Variant>) -> Result<Variant,glib::Error> {
    conn.call_sync(Some(name),path,iface,method,args,None,gio::DBusCallFlags::NONE,300,None::<&gio::Cancellable>)
}
pub fn install(window:&gtk::ApplicationWindow, app:&gtk::Application, refresh:impl Fn()+'static, context_menu:impl Fn()+'static, status:&gtk::Label) {
    let Ok(conn)=gio::bus_get_sync(gio::BusType::Session,None::<&gio::Cancellable>) else { status.set_text("트레이: 세션 버스 없음"); return };
    let refresh=Rc::new(refresh);
    let Ok(sni)=gio::DBusNodeInfo::for_xml(SNI) else { return }; let Ok(menu)=gio::DBusNodeInfo::for_xml(MENU) else { return };
    let Some(si)=sni.lookup_interface("org.kde.StatusNotifierItem") else {return}; let Some(mi)=menu.lookup_interface("com.canonical.dbusmenu") else {return};
    let weak=window.downgrade(); let refresh2=refresh.clone();
    let pixmaps: Vec<_> = ICONS.iter().filter_map(|&(w,h,rgba)| icon_pixmap(w,h,rgba)).collect();
    let name = icon_name(&pixmaps);
    if let Err(e)=conn.register_object("/StatusNotifierItem",&si).method_call(move |_,_,_,_,method,_,inv| {
        match method { "Activate" => if let Some(w)=weak.upgrade() { w.present(); }, "ContextMenu" => context_menu(), "SecondaryActivate" => refresh2(), _=>{} }
        inv.return_value(None);
    }).property(move |_,_,_,_,property| match property {
        "Category"=>"ApplicationStatus".to_variant(),"Id"=>"quotra-linux".to_variant(),"Title"=>"Quotra".to_variant(),"Status"=>"Active".to_variant(),
        "WindowId"=>0u32.to_variant(),"IconName"=>name.to_variant(),"IconPixmap"=>pixmaps.to_variant(),"IconThemePath"=>"".to_variant(),"ItemIsMenu"=>false.to_variant(),
        "Menu"=>ObjectPath::try_from("/MenuBar").unwrap().to_variant(), _=>"".to_variant()
    }).build() { eprintln!("Tray item registration failed: {e}"); status.set_text("트레이: 사용 불가"); return; }
    let weak=window.downgrade(); let app=app.clone();
    if let Err(e)=conn.register_object("/MenuBar",&mi).method_call(move |_,_,_,_,method,args,inv| {
        match method {
            "GetLayout" => { let (id,depth,_):(i32,i32,Vec<String>)=args.get().unwrap(); if !(0..=3).contains(&id) { inv.return_dbus_error("com.canonical.dbusmenu.Error.InvalidMenu","Unknown menu item"); return; } let result=Variant::tuple_from_iter([1u32.to_variant(),layout(id,depth)]); inv.return_value(Some(&result)); },
            "GetGroupProperties" => { let (ids,_):(Vec<i32>,Vec<String>)=args.get().unwrap(); let values:Vec<_>=ids.into_iter().filter(|id|(0..=3).contains(id)).map(|id|(id,properties(id))).collect(); inv.return_value(Some(&(values,).to_variant())); },
            "GetProperty" => { let (id,name):(i32,String)=args.get().unwrap(); if let Some(v)=properties(id).get(&name) { inv.return_value(Some(&(v,).to_variant())); } else { inv.return_dbus_error("com.canonical.dbusmenu.Error.InvalidProperty","Unknown property"); } },
            "Event" => { let (id,event,_,_):(i32,String,Variant,u32)=args.get().unwrap(); if event=="clicked" { match id {1=>if let Some(w)=weak.upgrade(){w.present()}, 2=>refresh(),3=>app.quit(),_=>{} } } inv.return_value(None); },
            "AboutToShow" => inv.return_value(Some(&(false,).to_variant())),
            _=>inv.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod","Unknown method")
        }
    }).property(|_,_,_,_,name| match name {"Version"=>3u32.to_variant(),"TextDirection"=>"ltr".to_variant(),"Status"=>"normal".to_variant(),"IconThemePath"=>Vec::<String>::new().to_variant(),_=>"".to_variant()}).build() { eprintln!("Tray menu registration failed: {e}"); status.set_text("트레이: 사용 불가"); return; }
    // Watcher ownership and host registration can change while the app runs. Poll
    // bounded calls and retry after watcher restarts; never use this as permission to hide.
    let state=Rc::new(RefCell::new(String::new())); let weak_status=status.downgrade();
    let tick=move || {
        let Some(status)=weak_status.upgrade() else {return glib::ControlFlow::Break};
        let owner=get_sync(&conn,"org.freedesktop.DBus","/org/freedesktop/DBus","org.freedesktop.DBus","GetNameOwner",Some(&("org.kde.StatusNotifierWatcher",).to_variant())).ok().and_then(|v| v.get::<(String,)>().map(|x| x.0));
        if let Some(owner)=owner {
            if *state.borrow()!=owner {
                let result=get_sync(&conn,&owner,"/StatusNotifierWatcher","org.kde.StatusNotifierWatcher","RegisterStatusNotifierItem",Some(&("/StatusNotifierItem",).to_variant()));
                if result.is_ok() { *state.borrow_mut()=owner.clone(); } else { state.borrow_mut().clear(); }
            }
            let host=get_sync(&conn,&owner,"/StatusNotifierWatcher","org.freedesktop.DBus.Properties","Get",Some(&("org.kde.StatusNotifierWatcher","IsStatusNotifierHostRegistered").to_variant())).ok().and_then(|v|v.get::<(Variant,)>()?.0.get::<bool>()).unwrap_or(false);
            status.set_text(if host && *state.borrow()==owner {"트레이: 호스트 등록됨"} else {"트레이: 호스트 없음 / 등록 대기"});
        } else { state.borrow_mut().clear(); status.set_text("트레이: 호스트 없음"); }
        glib::ControlFlow::Continue
    };
    tick(); glib::timeout_add_local(Duration::from_secs(5),tick);
}
