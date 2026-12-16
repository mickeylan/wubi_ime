//! Native editor for AI instruction templates.
use crate::ui;
use std::{cell::RefCell, ffi::c_void, fs, path::PathBuf};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetSysColorBrush, COLOR_WINDOW};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::WindowsAndMessaging::*;
use wubi_ai_proto::commands::{load_catalog, save_catalog, Command, CommandCatalog};

const CLASS: PCWSTR = w!("WubiAiCommandEditor");
const LIST:i32=401; const ID:i32=402; const NAME:i32=403; const TEMPLATE:i32=404;
const ENABLED:i32=405; const ADD:i32=406; const SAVE:i32=407; const DELETE:i32=408;
const IMPORT:i32=409; const EXPORT:i32=410;
thread_local! { static CATALOG: RefCell<Option<CommandCatalog>> = const { RefCell::new(None) }; }
fn item(h:HWND,id:i32)->HWND { unsafe{GetDlgItem(Some(h),id)}.unwrap_or_default() }
fn text(h:HWND,id:i32)->String { let c=item(h,id); let n=unsafe{GetWindowTextLengthW(c)}.max(0) as usize; let mut b=vec![0u16;n+1]; unsafe{GetWindowTextW(c,&mut b)}; String::from_utf16_lossy(&b[..n]) }
fn set(h:HWND,id:i32,s:&str){unsafe{let _=SetWindowTextW(item(h,id),&HSTRING::from(s));}}
fn selected(h:HWND)->Option<usize>{let n=unsafe{SendMessageW(item(h,LIST),LB_GETCURSEL,None,None)}.0;(n>=0).then_some(n as usize)}
fn message(h:HWND,s:impl std::fmt::Display){unsafe{MessageBoxW(Some(h),&HSTRING::from(s.to_string()),w!("AI 指令"),MB_OK|MB_ICONWARNING);}}
fn refresh(h:HWND){CATALOG.with(|c|if let Some(c)=c.borrow().as_ref(){unsafe{SendMessageW(item(h,LIST),LB_RESETCONTENT,None,None);for x in c.commands(){let label=HSTRING::from(format!("{}  {}{}",x.id(),x.name(),if x.enabled(){""}else{"  [停用]"}));SendMessageW(item(h,LIST),LB_ADDSTRING,None,Some(LPARAM(label.as_ptr() as isize)));}}});}
fn fill(h:HWND){if let Some(i)=selected(h){CATALOG.with(|c|if let Some(x)=c.borrow().as_ref().and_then(|c|c.commands().get(i)){set(h,ID,x.id());set(h,NAME,x.name());set(h,TEMPLATE,x.template());unsafe{SendMessageW(item(h,ENABLED),BM_SETCHECK,Some(WPARAM(if x.enabled(){BST_CHECKED.0}else{BST_UNCHECKED.0} as usize)),None);}})}}
fn persist(h:HWND){let result=CATALOG.with(|c|save_catalog(c.borrow().as_ref().unwrap()));if let Err(e)=result{message(h,e)}else{refresh(h)}}
fn act(h:HWND,id:i32){
 let result=CATALOG.with(|slot|->Result<(),String>{let mut b=slot.borrow_mut();let c=b.as_mut().unwrap();match id{
 ADD=>{let command=Command::new(&text(h,ID),&text(h,NAME),&text(h,TEMPLATE),checked(h)).map_err(|e|e.to_string())?;c.insert(command).map_err(|e|e.to_string())?},
 SAVE=>{let cmd=Command::new(&text(h,ID),&text(h,NAME),&text(h,TEMPLATE),checked(h)).map_err(|e|e.to_string())?;c.update(cmd).map_err(|e|e.to_string())?},
 DELETE=>{let i=selected(h).ok_or("请先选择指令")?;let key=c.commands()[i].id().to_owned();c.remove(&key).map_err(|e|e.to_string())?;},
 IMPORT=>if let Some(p)=choose(h,false){let bytes=fs::read(p).map_err(|e|e.to_string())?;*c=CommandCatalog::import(&bytes).map_err(|e|e.to_string())?},
 EXPORT=>if let Some(p)=choose(h,true){fs::write(p,c.export()).map_err(|e|e.to_string())?}, _=>{} } Ok(())});
 match result{Ok(())=>persist(h),Err(e)=>message(h,e)}
}
fn checked(h:HWND)->bool{unsafe{SendMessageW(item(h,ENABLED),BM_GETCHECK,None,None)}.0==BST_CHECKED.0 as isize}
fn choose(h:HWND,save:bool)->Option<PathBuf>{let mut b=[0u16;32768];let mut f:Vec<u16>="AI 指令 (*.txt)\0*.txt\0所有文件\0*.*\0\0".encode_utf16().collect();let mut d=OPENFILENAMEW{lStructSize:size_of::<OPENFILENAMEW>() as u32,hwndOwner:h,lpstrFilter:PCWSTR(f.as_mut_ptr()),lpstrFile:PWSTR(b.as_mut_ptr()),nMaxFile:b.len() as u32,lpstrDefExt:w!("txt"),Flags:OFN_PATHMUSTEXIST|if save{OFN_OVERWRITEPROMPT}else{OFN_FILEMUSTEXIST},..Default::default()};let ok=unsafe{if save{GetSaveFileNameW(&mut d)}else{GetOpenFileNameW(&mut d)}}.as_bool();ok.then(||{let n=b.iter().position(|x|*x==0).unwrap_or(b.len());PathBuf::from(String::from_utf16_lossy(&b[..n]))})}
fn control(h:HWND,class:PCWSTR,label:&str,style:WINDOW_STYLE,id:i32,x:i32,y:i32,wid:i32,hei:i32,font:windows::Win32::Graphics::Gdi::HFONT){let c=unsafe{CreateWindowExW(WINDOW_EX_STYLE(0),class,&HSTRING::from(label),WS_CHILD|WS_VISIBLE|style,x,y,wid,hei,Some(h),Some(HMENU(id as isize as *mut c_void)),None,None)}.unwrap_or_default();unsafe{SendMessageW(c,WM_SETFONT,Some(WPARAM(font.0 as usize)),Some(LPARAM(1)));}}
fn create(h:HWND){let f=ui::Fonts::for_scale(1.0);control(h,w!("LISTBOX"),"",WS_TABSTOP|WS_VSCROLL|WINDOW_STYLE(LBS_NOTIFY as u32),LIST,20,20,260,450,f.body);for(id,label,y)in[(ID,"标识（小写英文）",25),(NAME,"名称",85),(TEMPLATE,"模板（必须且仅可含一个 {{text}}）",145)]{control(h,w!("STATIC"),label,WINDOW_STYLE(0),0,300,y,430,22,f.body);control(h,w!("EDIT"),"",WS_BORDER|WS_TABSTOP|if id==TEMPLATE{WS_VSCROLL|WINDOW_STYLE((ES_MULTILINE|ES_AUTOVSCROLL|ES_WANTRETURN)as u32)}else{WINDOW_STYLE(ES_AUTOHSCROLL as u32)},id,300,y+24,430,if id==TEMPLATE{180}else{30},f.body);}control(h,w!("BUTTON"),"启用",WINDOW_STYLE(BS_AUTOCHECKBOX as u32)|WS_TABSTOP,ENABLED,300,355,100,28,f.body);for(id,s,x)in[(ADD,"新增",300),(SAVE,"保存修改",380),(DELETE,"删除",480),(IMPORT,"导入…",560),(EXPORT,"导出…",650)]{control(h,w!("BUTTON"),s,WS_TABSTOP,id,x,410,if id==SAVE{95}else{75},32,f.body);}refresh(h)}
unsafe extern "system" fn proc(h:HWND,m:u32,w:WPARAM,l:LPARAM)->LRESULT{match m{WM_CREATE=>{create(h);LRESULT(0)},WM_COMMAND=>{let id=(w.0&0xffff)as i32;let code=((w.0>>16)&0xffff)as u32;if id==LIST&&code==LBN_SELCHANGE{fill(h)}else if code==BN_CLICKED{act(h,id)}LRESULT(0)},WM_DESTROY=>{CATALOG.with(|c|*c.borrow_mut()=None);LRESULT(0)},_=>DefWindowProcW(h,m,w,l)}}
pub fn open(owner:HWND){unsafe{if let Ok(h)=FindWindowW(CLASS,PCWSTR::null()){if !h.is_invalid(){let _=SetForegroundWindow(h);return;}}}match load_catalog(){Err(e)=>message(owner,e),Ok(c)=>{CATALOG.with(|x|*x.borrow_mut()=Some(c));unsafe{let module=GetModuleHandleW(None).unwrap_or_default();RegisterClassExW(&WNDCLASSEXW{cbSize:size_of::<WNDCLASSEXW>()as u32,lpfnWndProc:Some(proc),hInstance:HINSTANCE(module.0),hCursor:LoadCursorW(None,IDC_ARROW).unwrap_or_default(),hbrBackground:GetSysColorBrush(COLOR_WINDOW),lpszClassName:CLASS,..Default::default()});let h=CreateWindowExW(WINDOW_EX_STYLE(0),CLASS,w!("AI 指令管理"),WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU|WS_MINIMIZEBOX|WS_CLIPCHILDREN,CW_USEDEFAULT,CW_USEDEFAULT,770,530,Some(owner),None,Some(HINSTANCE(module.0)),None);if let Ok(h)=h{let _=ShowWindow(h,SW_SHOW);let _=SetForegroundWindow(h);}}}}}
