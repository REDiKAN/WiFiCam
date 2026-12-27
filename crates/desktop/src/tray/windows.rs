//! Невидимое окно в своём потоке принимает сообщения значка и глобального сочетания клавиш.

use super::{icon, State, ICON_SIZE};
use crate::engine::Action;
use std::cell::RefCell;
use std::sync::{mpsc, Arc, Mutex};
use wificam_core::lang::Lang;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

type Actions = Arc<dyn Fn(Action) + Send + Sync>;

const TRAY_MESSAGE: u32 = WM_APP + 1;
const HOTKEY_MESSAGE: u32 = WM_APP + 2;
const HOTKEY_ID: i32 = 1;

/// Окно трея; 0 — не создано.
static WINDOW: Mutex<isize> = Mutex::new(0);

struct Context {
    act: Actions,
    state: Arc<Mutex<State>>,
    taskbar_created: u32,
    icon: HICON,
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

pub struct Tray {
    window: isize,
    state: Arc<Mutex<State>>,
}

fn data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        ..Default::default()
    }
}

fn copy_text(to: &mut [u16], text: &str) {
    let last = to.len() - 1;
    for (d, c) in to[..last].iter_mut().zip(text.encode_utf16()) {
        *d = c;
    }
}

fn add_icon(window: HWND, icon: HICON, status: &str) -> bool {
    let mut d = data(window);
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = TRAY_MESSAGE;
    d.hIcon = icon;
    copy_text(&mut d.szTip, &format!("WiFiCam — {status}"));
    // SAFETY: структура заполнена и живёт до конца вызова.
    unsafe { Shell_NotifyIconW(NIM_ADD, &d) }.as_bool()
}

fn create_icon() -> HICON {
    let size = ICON_SIZE as i32;
    let mut bgra = icon();
    bgra.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    let mask = [0u8; ICON_SIZE * ICON_SIZE / 8];
    // SAFETY: размеры буферов соответствуют заявленным.
    unsafe { CreateIcon(None, size, size, 1, 32, mask.as_ptr(), bgra.as_ptr()) }.unwrap_or_default()
}

impl Tray {
    pub fn start(act: Actions, state: State) -> Option<Self> {
        let state = Arc::new(Mutex::new(state));
        let shared = state.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || {
                let window = create(act, shared);
                let ok = window.is_ok();
                let _ = tx.send(window);
                if ok {
                    pump();
                }
            })
            .ok()?;
        match rx.recv().ok()? {
            Ok(window) => {
                *WINDOW.lock().unwrap() = window;
                Some(Self { window, state })
            }
            Err(e) => {
                crate::log!("tray: {e}");
                None
            }
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.window as *mut _)
    }

    pub fn update(&mut self, state: State) {
        let mut old = self.state.lock().unwrap();
        if *old != state {
            let mut d = data(self.hwnd());
            d.uFlags = NIF_TIP;
            copy_text(&mut d.szTip, &format!("WiFiCam — {}", state.status));
            *old = state;
            drop(old);
            // SAFETY: значок принадлежит нашему окну.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
            }
        }
    }

    pub fn notify(&self, text: &str) {
        let mut d = data(self.hwnd());
        d.uFlags = NIF_INFO;
        d.dwInfoFlags = NIIF_INFO;
        copy_text(&mut d.szInfoTitle, "WiFiCam");
        copy_text(&mut d.szInfo, text);
        // SAFETY: значок принадлежит нашему окну.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }
}

impl Drop for Tray {
    /// Без этого значок остаётся в трее, пока на него не наведут мышь.
    fn drop(&mut self) {
        *WINDOW.lock().unwrap() = 0;
        // SAFETY: значок и окно созданы нами; окно уничтожит его поток по WM_CLOSE.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(self.hwnd()));
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Трей есть в любой Windows.
pub fn available() -> bool {
    true
}

/// Занимает сочетание клавиш для шторки; `None` — оно занято другой программой.
pub fn register_hotkey() -> Option<&'static str> {
    let window = *WINDOW.lock().unwrap();
    if window == 0 {
        return None;
    }
    // SAFETY: SendMessage выполнит регистрацию в потоке окна.
    let shortcut =
        unsafe { SendMessageW(HWND(window as *mut _), HOTKEY_MESSAGE, Some(WPARAM(0)), Some(LPARAM(0))) };
    match shortcut.0 {
        1 => Some("Ctrl+Alt+S"),
        2 => Some("Ctrl+Alt+Shift+S"),
        _ => None,
    }
}

fn create(act: Actions, state: Arc<Mutex<State>>) -> windows::core::Result<isize> {
    // SAFETY: обычное создание окна; строки статические.
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: w!("WiFiCamTray"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("WiFiCamTray"),
            w!("WiFiCam"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        let icon = create_icon();
        let status = state.lock().unwrap().status;
        CONTEXT.set(Some(Context {
            act,
            state,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            icon,
        }));
        add_icon(window, icon, status);
        Ok(window.0 as isize)
    }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: обычный цикл сообщений потока.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn with_context<T>(f: impl FnOnce(&Context) -> T) -> Option<T> {
    CONTEXT.with(|c| c.try_borrow().ok()?.as_ref().map(f))
}

fn act(action: Action) {
    if let Some(act) = with_context(|c| c.act.clone()) {
        act(action);
    }
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        TRAY_MESSAGE => match l.0 as u32 {
            WM_LBUTTONUP | NIN_BALLOONUSERCLICK => act(Action::Open),
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                if let Some(state) = with_context(|c| c.state.lock().unwrap().clone()) {
                    if let Some(action) = show_menu(window, &state) {
                        act(action);
                    }
                }
            }
            _ => {}
        },
        HOTKEY_MESSAGE => {
            let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
            for (i, mods) in [mods, mods | MOD_SHIFT].into_iter().enumerate() {
                if RegisterHotKey(Some(window), HOTKEY_ID, mods, b'S' as u32).is_ok() {
                    return LRESULT(i as isize + 1);
                }
            }
        }
        WM_HOTKEY => act(Action::Shutter),
        WM_CLOSE => {
            let _ = DestroyWindow(window);
        }
        WM_DESTROY => PostQuitMessage(0),
        // Проводник перезапустился — значок нужно добавить заново
        _ if with_context(|c| c.taskbar_created) == Some(msg) => {
            with_context(|c| add_icon(window, c.icon, c.state.lock().unwrap().status));
        }
        _ => return DefWindowProcW(window, msg, w, l),
    }
    LRESULT(0)
}

fn menu_items(l: Lang, s: &State) -> [Option<(&'static str, bool, Action)>; 8] {
    [
        Some((l.pick("Открыть WiFiCam", "Open WiFiCam"), false, Action::Open)),
        None,
        Some((l.pick("Шторка", "Shutter"), s.shutter, Action::Shutter)),
        Some((l.pick("Зеркало", "Mirror"), s.mirror, Action::Mirror)),
        Some((l.pick("Снимок в буфер обмена", "Copy a snapshot"), false, Action::Snapshot)),
        Some((l.pick("Настройки…", "Settings…"), false, Action::OpenSettings)),
        None,
        Some((l.pick("Выход", "Quit"), false, Action::Quit)),
    ]
}

fn show_menu(window: HWND, state: &State) -> Option<Action> {
    let items = menu_items(state.lang, state);
    // SAFETY: меню создаётся и уничтожается здесь же; строки живут до конца вызова.
    let chosen = unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, item) in items.iter().enumerate() {
            let _ = match item {
                Some((text, checked, _)) => {
                    let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                    AppendMenuW(menu, flags, i + 1, &HSTRING::from(*text))
                }
                None => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // иначе меню не закроется по щелчку мимо него
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            p.x,
            p.y,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    items.into_iter().nth(chosen.checked_sub(1)?)?.map(|(_, _, action)| action)
}
