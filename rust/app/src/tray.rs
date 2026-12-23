use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

pub struct TrayShared {
    pub discord: Arc<scrcpybar_discord::DiscordService>,
    pub translate: Arc<crate::TranslateSettings>,
    pub cancel: CancellationToken,
}

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
}

struct TrayApp {
    shared: Arc<TrayShared>,
    tray: Option<TrayIcon>,
    status_item: Option<MenuItem>,
    autorun_item: Option<CheckMenuItem>,
    discord_item: Option<CheckMenuItem>,
    translate_item: Option<CheckMenuItem>,
    last_ping: Instant,
    reasserts: u32,
}

pub fn run_tray(shared: Arc<TrayShared>) {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("tray event loop failed: {e}");
            return;
        }
    };
    let proxy = event_loop.create_proxy();
    {
        let proxy = proxy.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            let _ = proxy.send_event(UserEvent::Tray(event));
        }));
    }
    {
        let proxy = proxy.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event| {
            let _ = proxy.send_event(UserEvent::Menu(event));
        })));
    }
    let mut app = TrayApp {
        shared,
        tray: None,
        status_item: None,
        autorun_item: None,
        discord_item: None,
        translate_item: None,
        last_ping: Instant::now(),
        reasserts: 0,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("tray loop exited with error: {e}");
    }
}

fn fallback_icon() -> Icon {
    // 32x32 green circle on dark disc (mirrors the C# BuildIcon roughly).
    let size = 32u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let dx = x as i32 - 16;
            let dy = y as i32 - 16;
            let i = ((y * size + x) * 4) as usize;
            if dx * dx + dy * dy <= 15 * 15 {
                rgba[i] = 48;
                rgba[i + 1] = 209;
                rgba[i + 2] = 88;
                rgba[i + 3] = 255;
            } else if dx * dx + dy * dy <= 16 * 16 {
                rgba[i] = 11;
                rgba[i + 1] = 15;
                rgba[i + 2] = 25;
                rgba[i + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, size, size).expect("fallback icon")
}

fn tray_icon_image() -> Icon {
    if let Some(png) = crate::payloads::applogo_png() {
        if let Ok(img) = image::load_from_memory(png) {
            let (w, h) = (img.width(), img.height());
            let rgba = img.to_rgba8().into_raw();
            if let Ok(icon) = Icon::from_rgba(rgba, w, h) {
                return icon;
            }
        }
    }
    fallback_icon()
}

fn open_dashboard() {
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", "http://127.0.0.1:39281"])
        .spawn();
}

fn launch_setup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--setup").spawn();
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "ScrcpyBar";

pub fn is_autorun_on() -> bool {
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };
    unsafe {
        let subkey_w: Vec<u16> = RUN_KEY.encode_utf16().chain(std::iter::once(0)).collect();
        let name_w: Vec<u16> = RUN_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, windows::core::PCWSTR(subkey_w.as_ptr()), None, KEY_QUERY_VALUE, &mut key) != WIN32_ERROR(0) {
            return false;
        }
        let mut buf = vec![0u8; 2048];
        let mut size = buf.len() as u32;
        let mut ty = windows::Win32::System::Registry::REG_SZ;
        let res = RegQueryValueExW(key, windows::core::PCWSTR(name_w.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut size));
        let _ = RegCloseKey(key);
        res == WIN32_ERROR(0)
    }
}

pub fn set_autorun(on: bool) {
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_ALL_ACCESS, REG_SZ,
    };
    unsafe {
        let subkey_w: Vec<u16> = RUN_KEY.encode_utf16().chain(std::iter::once(0)).collect();
        let name_w: Vec<u16> = RUN_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, windows::core::PCWSTR(subkey_w.as_ptr()), None, KEY_ALL_ACCESS, &mut key) != WIN32_ERROR(0) {
            return;
        }
        if on {
            if let Ok(exe) = std::env::current_exe() {
                let wide: Vec<u16> = format!("\"{}\"", exe.display())
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();
                let _ = RegSetValueExW(key, windows::core::PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(&bytes[..]));
            }
        } else {
            let _ = RegDeleteValueW(key, windows::core::PCWSTR(name_w.as_ptr()));
        }
        let _ = RegCloseKey(key);
    }
}

fn ping_bridge_ok() -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(
        &"127.0.0.1:39281".parse().unwrap(),
        Duration::from_secs(3),
    ) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    if stream.write_all(b"GET /api/track HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    match stream.read(&mut buf) {
        Ok(_) => String::from_utf8_lossy(&buf).contains("200"),
        Err(_) => false,
    }
}

#[cfg(windows)]
fn force_dark_menu(menu: &tray_icon::menu::Menu) {
    use tray_icon::menu::MenuTheme;
    // Best effort: muda Dark theme for owner-drawn items + Win32 dark-mode
    // theme class on the tray owner window so TrackPopupMenu renders dark.
    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowTheme(hwnd: *mut std::ffi::c_void, sub_app_name: *const u16, sub_id_list: *const u16) -> i32;
    }
    unsafe {
        let class_w: Vec<u16> = "tray_icon_app\0".encode_utf16().collect();
        let Ok(hwnd) = windows::Win32::UI::WindowsAndMessaging::FindWindowW(
            windows::core::PCWSTR(class_w.as_ptr()),
            windows::core::PCWSTR::null(),
        ) else {
            return;
        };
        if hwnd.0.is_null() {
            return;
        }
        let _ = menu.set_theme_for_hwnd(hwnd.0 as isize, MenuTheme::Dark);
        let theme_w: Vec<u16> = "DarkMode_Explorer\0".encode_utf16().collect();
        let _ = SetWindowTheme(hwnd.0, theme_w.as_ptr(), std::ptr::null());
    }
}

#[cfg(not(windows))]
fn force_dark_menu(_menu: &tray_icon::menu::Menu) {}

impl TrayApp {
    fn sync_checks(&self) {
        if let Some(item) = &self.autorun_item {
            item.set_checked(is_autorun_on());
        }
        if let Some(item) = &self.discord_item {
            item.set_checked(self.shared.discord.enabled());
            item.set_enabled(self.shared.discord.configured());
        }
        if let Some(item) = &self.translate_item {
            item.set_checked(self.shared.translate.enabled());
        }
    }

    fn ensure_tray(&mut self) {
        if self.tray.is_some() {
            return;
        }
        let status = MenuItem::new("Запуск…", false, None);
        let open = MenuItem::new("Открыть пульт", true, None);
        let setup = MenuItem::new("Первоначальная настройка…", true, None);
        let autorun = CheckMenuItem::new("Запускать при входе в Windows", true, is_autorun_on(), None);
        let discord_item = CheckMenuItem::new(
            "Discord Rich Presence",
            self.shared.discord.configured(),
            self.shared.discord.enabled(),
            None,
        );
        let translate_item = CheckMenuItem::new(
            "Переводить слова",
            true,
            self.shared.translate.enabled(),
            None,
        );
        let exit = MenuItem::new("Выход", true, None);

        let menu = Menu::new();
        let _ = menu.append(&status);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&open);
        let _ = menu.append(&setup);
        let _ = menu.append(&autorun);
        let _ = menu.append(&discord_item);
        let _ = menu.append(&translate_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&exit);

        OTHER_IDS.with(|c| {
            *c.borrow_mut() = Some((open.id().clone(), setup.id().clone(), exit.id().clone()));
        });
        self.status_item = Some(status);
        self.autorun_item = Some(autorun);
        self.discord_item = Some(discord_item);
        self.translate_item = Some(translate_item);
        let menu_for_theme = menu.clone();

        match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(tray_icon_image())
            .with_tooltip("ScrcpyBar")
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(false)
            .build()
        {
            Ok(tray) => {
                self.tray = Some(tray);
                force_dark_menu(&menu_for_theme);
            }
            Err(e) => eprintln!("tray icon build failed: {e}"),
        }
    }
}

impl ApplicationHandler<UserEvent> for TrayApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        self.ensure_tray();
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _window_id: WindowId, _event: WindowEvent) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Tray(TrayIconEvent::DoubleClick { .. }) => open_dashboard(),
            UserEvent::Tray(TrayIconEvent::Click { button: tray_icon::MouseButton::Right, .. }) => {
                self.sync_checks();
                if let Some(tray) = &self.tray {
                    tray.show_menu();
                }
            }
            UserEvent::Tray(_) => {}
            UserEvent::Menu(ev) => {
                let id = ev.id().clone();
                let is_discord = self.discord_item.as_ref().map(|i| i.id() == &id).unwrap_or(false);
                let is_translate = self.translate_item.as_ref().map(|i| i.id() == &id).unwrap_or(false);
                let is_autorun = self.autorun_item.as_ref().map(|i| i.id() == &id).unwrap_or(false);
                if is_translate {
                    let want = self.translate_item.as_ref().map(|i| i.is_checked()).unwrap_or(false);
                    self.shared.translate.set_enabled(want);
                    self.sync_checks();
                } else if is_discord {
                    // muda toggles the checkmark before the event: apply that state.
                    let want = self.discord_item.as_ref().map(|i| i.is_checked()).unwrap_or(false);
                    self.shared.discord.set_enabled(want);
                    self.sync_checks();
                } else if is_autorun {
                    let want = self.autorun_item.as_ref().map(|i| i.is_checked()).unwrap_or(false);
                    set_autorun(want);
                    self.sync_checks();
                } else {
                    // Identify other items by their current text (ids not retained):
                    // fall through to text-based dispatch via menu re-read is not
                    // available, so dispatch uses stored references below.
                    self.handle_other_menu_id(&id);
                }
            }
        }
        let _ = event_loop;
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.last_ping.elapsed() >= Duration::from_secs(4) {
            self.last_ping = Instant::now();
            let ok = ping_bridge_ok();
            if let Some(status) = &self.status_item {
                status.set_text(if ok { "Работает — http://127.0.0.1:39281" } else { "Офлайн — http://127.0.0.1:39281" });
            }
            if let Some(tray) = &self.tray {
                let _ = tray.set_tooltip(Some(if ok { "ScrcpyBar — работает" } else { "ScrcpyBar — офлайн" }));
            }
            if self.reasserts < 4 {
                self.reasserts += 1;
                // Logon race: the shell may drop the registration silently.
                if let Some(tray) = &self.tray {
                    let _ = tray.set_visible(false);
                    let _ = tray.set_visible(true);
                }
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.last_ping + Duration::from_secs(4)));
    }
}

impl TrayApp {
    fn handle_other_menu_id(&mut self, id: &tray_icon::menu::MenuId) {
        // Dispatch by matching stored ids captured at build time.
        let ids = OTHER_IDS.with(|c| c.borrow().clone());
        match ids {
            Some((open_id, setup_id, exit_id)) => {
                if id == &open_id {
                    open_dashboard();
                } else if id == &setup_id {
                    launch_setup();
                } else if id == &exit_id {
                    self.shared.cancel.cancel();
                    std::process::exit(0);
                }
            }
            None => {}
        }
    }
}

thread_local! {
    static OTHER_IDS: std::cell::RefCell<Option<(tray_icon::menu::MenuId, tray_icon::menu::MenuId, tray_icon::menu::MenuId)>> =
        const { std::cell::RefCell::new(None) };
}