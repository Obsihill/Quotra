//! Explicit, user-controlled XDG integration. Never modify foreign desktop files.
use std::{env, fs::{self, OpenOptions}, io::{self, Write}, os::unix::fs::OpenOptionsExt, path::{Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};

const HEADER: &str = "# Managed by quotra-linux; do not edit\n";
static NEXT: AtomicU64 = AtomicU64::new(0);

fn config_home() -> io::Result<PathBuf> {
    if let Some(p) = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) { return Ok(p); }
    env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join(".config"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not an absolute path"))
}
fn read_owned(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_file() => Err(io::Error::new(io::ErrorKind::AlreadyExists, "not a regular file")),
        Ok(_) => { let text=fs::read_to_string(path)?; if !text.starts_with(HEADER) { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "not a Quotra-managed file")); } Ok(Some(text)) },
        Err(e) if e.kind()==io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn write_owned(path: &Path, content: &str, old: Option<&str>) -> io::Result<()> {
    if read_owned(path)?.as_deref() != old { return Err(io::Error::other("settings changed concurrently")); }
    let parent=path.parent().ok_or_else(|| io::Error::other("missing parent"))?;
    fs::create_dir_all(parent)?;
    let tmp=parent.join(format!(".quotra-{}-{}.tmp",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed)));
    let result=(|| { let mut f=OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(content.as_bytes())?; f.sync_all()?;
        // Publishing a fully written new entry with hard_link never overwrites
        // an existing destination; keep temporary and destination on one FS.
        if old.is_none() { fs::hard_link(&tmp,path)?; fs::remove_file(&tmp)?; return Ok(()); }
        if read_owned(path)?.as_deref() != old { return Err(io::Error::other("settings changed concurrently")); }
        fs::rename(&tmp,path) })();
    if result.is_err() { let _=fs::remove_file(&tmp); } result
}
fn quote_exec(exe: &Path) -> io::Result<String> {
    let s=exe.to_str().filter(|_| exe.is_absolute()).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput,"executable path must be absolute UTF-8"))?;
    // GIO validates the executable before expanding %% in a quoted Exec path,
    // making such entries unusable. Reject rather than create a broken entry.
    if s.chars().any(|c| c.is_control() || c == '=' || c == '%') { return Err(io::Error::new(io::ErrorKind::InvalidInput,"unsupported character in executable path")); }
    let mut out=String::from("\"");
    for c in s.chars() { match c { '\\' => out.push_str("\\\\\\\\"), '"' | '`' | '$' => { out.push_str("\\\\"); out.push(c); }, _ => out.push(c) } }
    out.push('"'); Ok(out)
}
fn desktop(exe: &Path, demo: bool) -> io::Result<String> {
    Ok(format!("{HEADER}[Desktop Entry]\nType=Application\nName=Quotra{}\nExec={}{}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n", if demo {" (Demo)"} else {""}, quote_exec(exe)?, if demo {" --demo"} else {""}))
}
fn autostart_path() -> io::Result<PathBuf> { Ok(config_home()?.join("autostart/quotra-linux.desktop")) }
pub fn autostart_enabled(demo: bool) -> bool {
    let Ok(path)=autostart_path() else { return false }; let Ok(exe)=env::current_exe() else { return false };
    matches!((read_owned(&path),desktop(&exe,demo)), (Ok(Some(a)),Ok(b)) if a==b)
}
pub fn set_autostart(enabled: bool, demo: bool) -> io::Result<()> {
    let path=autostart_path()?; let expected=desktop(&env::current_exe()?,demo)?;
    if enabled {
        // Do not replace a different Quotra entry either: another installation or mode owns it.
        if let Some(existing)=read_owned(&path)? { if existing != expected { return Err(io::Error::new(io::ErrorKind::AlreadyExists,"autostart belongs to a different installation or mode")); } return Ok(()); }
        write_owned(&path,&expected,None)
    } else {
        match read_owned(&path)? { None => Ok(()), Some(existing) if existing==expected => fs::remove_file(path),
            Some(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists,"autostart belongs to a different installation or mode")) }
    }
}
fn theme_path() -> io::Result<PathBuf> { Ok(config_home()?.join("quotra-linux/settings")) }
pub fn dark() -> bool { theme_path().ok().and_then(|p| read_owned(&p).ok().flatten()).is_none_or(|s| s != format!("{HEADER}theme=light\n")) }
pub fn set_dark(dark: bool) -> io::Result<()> {
    let path=theme_path()?;
    let old=read_owned(&path)?;
    if let Some(old)=old.as_ref() {
        if *old!=format!("{HEADER}theme=dark\n") && *old!=format!("{HEADER}theme=light\n") {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists,"unrecognized settings file"));
        }
    }
    write_owned(&path,&format!("{HEADER}theme={}\n",if dark {"dark"} else {"light"}),old.as_deref())
}

// Kept separate from theme/autostart. Exact monitor and work-area matching
// avoids restoring stale coordinates after a display topology change.
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Position {
    pub x: i32, pub y: i32,
    pub monitor: (i32,i32,i32,i32), pub area: (i32,i32,i32,i32),
    pub topology: Vec<(i32,i32,i32,i32)>,
}
fn parse_position(text: &str) -> Option<Position> {
    let values: Vec<i32>=text.strip_prefix(HEADER)?.strip_prefix("position=")?.trim_end_matches('\n')
        .split(',').map(str::parse).collect::<Result<_,_>>().ok()?;
    if values.len()<15 { return None; }
    let count=usize::try_from(values[10]).ok()?;
    if count==0 || count>32 || values.len()!=11+4*count { return None; }
    let rect=|i:usize| (values[i],values[i+1],values[i+2],values[i+3]);
    let monitor=rect(2); let area=rect(6);
    let topology: Vec<_>=(0..count).map(|i| rect(11+i*4)).collect();
    let positive=|r:(i32,i32,i32,i32)| r.2>0 && r.3>0;
    if !positive(monitor) || !positive(area) || topology.iter().any(|r| !positive(*r)) || !topology.contains(&monitor) { return None; }
    Some(Position { x:values[0],y:values[1],monitor,area,topology })
}
fn position_path() -> io::Result<PathBuf> { Ok(config_home()?.join("quotra-linux/position")) }
pub fn position() -> Option<Position> { parse_position(&read_owned(&position_path().ok()?).ok()??) }
pub fn set_position(p: &Position) -> io::Result<()> {
    let path=position_path()?; let old=read_owned(&path)?;
    if old.as_ref().is_some_and(|s| parse_position(s).is_none()) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists,"unrecognized position file"));
    }
    let mut values=vec![p.x,p.y,p.monitor.0,p.monitor.1,p.monitor.2,p.monitor.3,p.area.0,p.area.1,p.area.2,p.area.3,p.topology.len() as i32];
    for &(x,y,w,h) in &p.topology { values.extend([x,y,w,h]); }
    let text=format!("{HEADER}position={}\n",values.iter().map(i32::to_string).collect::<Vec<_>>().join(","));
    if parse_position(&text).as_ref()!=Some(p) { return Err(io::Error::new(io::ErrorKind::InvalidInput,"invalid position")); }
    write_owned(&path,&text,old.as_deref())
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn desktop_exec_quotes_and_demo() { let s=desktop(Path::new("/tmp/a b$\\\"`"),true).unwrap(); assert!(s.contains("Exec=\"/tmp/a b\\\\$\\\\\\\\\\\\\"\\\\`\" --demo\n"),"{s}"); assert!(desktop(Path::new("relative"),false).is_err()); assert!(desktop(Path::new("/bad\npath"),false).is_err()); assert!(desktop(Path::new("/bad=path"),false).is_err()); assert!(desktop(Path::new("/bad%path"),false).is_err()); }
    #[test] fn managed_write_refuses_foreign_and_symlinks() {
        use std::os::unix::fs::symlink;
        let root=env::temp_dir().join(format!("quotra-settings-test-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::Relaxed))); fs::create_dir(&root).unwrap();
        let p=root.join("settings"); fs::write(&p,"foreign").unwrap(); assert!(write_owned(&p,&format!("{HEADER}x"),None).is_err()); assert_eq!(fs::read_to_string(&p).unwrap(),"foreign"); fs::remove_file(&p).unwrap();
        let target=root.join("target"); fs::write(&target,format!("{HEADER}keep")).unwrap(); symlink(&target,&p).unwrap(); assert!(write_owned(&p,&format!("{HEADER}other"),None).is_err()); assert_eq!(fs::read_to_string(&target).unwrap(),format!("{HEADER}keep")); fs::remove_file(&p).unwrap();
        let one=format!("{HEADER}one"); let two=format!("{HEADER}two");
        write_owned(&p,&one,None).unwrap(); assert!(write_owned(&p,&two,None).is_err()); assert!(write_owned(&p,&two,Some("stale")).is_err());
        write_owned(&p,&two,Some(&one)).unwrap(); assert_eq!(read_owned(&p).unwrap().unwrap(),two); fs::remove_dir_all(root).unwrap();
    }
    #[test] fn position_parser_rejects_incomplete_and_invalid_records() {
        let text=format!("{HEADER}position=10,20,0,0,800,600,0,30,800,570,1,0,0,800,600\n");
        let p=parse_position(&text).unwrap(); assert_eq!(p.x,10); assert_eq!(p.area,(0,30,800,570));
        assert!(parse_position(&text.replace(",1,0,0,800,600",",2,0,0,800,600")).is_none());
        assert!(parse_position(&text.replace(",800,570",",-1,570")).is_none());
        assert!(parse_position("position=10,20").is_none());
    }
}
