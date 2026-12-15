//! Keyboard shortcut interception and routing for the CEF host.
//!
//! Implements CEF's `KeyboardHandler` to intercept global shortcuts even when
//! web page inputs have focus, while strictly protecting Korean/CJK IME
//! composition (`VK_PROCESSKEY = 0xE5`).

#![allow(dead_code)]

use cef::{sys::MSG, *};
use naru_browser::shortcut_store::ShortcutError;
use naru_browser::shortcut_store::{
    is_reserved_system_chord, KeyChord, Modifiers, ShortcutCommand, ShortcutStore,
};
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

#[link(name = "user32")]
extern "system" {
    fn RegisterHotKey(hwnd: isize, id: i32, modifiers: u32, key: u32) -> i32;
    fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
    fn PeekMessageW(msg: *mut MSG, hwnd: isize, low: u32, high: u32, remove: u32) -> i32;
    fn GetMessageA(msg: *mut MSG, hwnd: isize, low: u32, high: u32) -> i32;
    fn PostThreadMessageW(thread: u32, message: u32, w: usize, l: isize) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

struct Hotkey {
    chord: KeyChord,
    thread: u32,
    worker: Option<std::thread::JoinHandle<()>>,
    live: Arc<AtomicBool>,
}
static HOTKEY: Mutex<Option<Hotkey>> = Mutex::new(None);
impl Hotkey {
    fn reserve(chord: &KeyChord) -> Result<Self, ShortcutError> {
        if is_reserved_system_chord(chord) {
            return Err(ShortcutError::ReservedSystemChord(chord.clone()));
        }
        let vk = crate::frame::key_chord_to_cef_vk(&chord.code)
            .ok_or_else(|| ShortcutError::ReservedSystemChord(chord.clone()))?;
        let mods = 0x4000
            | u32::from(chord.modifiers.alt)
            | (u32::from(chord.modifiers.ctrl) << 1)
            | (u32::from(chord.modifiers.shift) << 2);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let live = Arc::new(AtomicBool::new(false));
        let enabled = live.clone();
        let worker = std::thread::Builder::new()
            .name("naru-mini-hotkey".into())
            .spawn(move || {
                // A thread registration owns its message queue until WM_QUIT. Keep the
                // previous thread alive while acquiring and persisting a replacement.
                if unsafe { RegisterHotKey(0, 1, mods, vk as u32) } == 0 {
                    return;
                }
                let mut msg = std::mem::MaybeUninit::<MSG>::uninit();
                // Create the message queue before another thread can post WM_QUIT.
                unsafe {
                    PeekMessageW(msg.as_mut_ptr(), 0, 0, 0, 0);
                }
                let _ = tx.send(unsafe { GetCurrentThreadId() });
                while unsafe { GetMessageA(msg.as_mut_ptr(), 0, 0, 0) } > 0 {
                    let event = unsafe { msg.assume_init_ref() };
                    if event.message == 0x312
                        && event.wParam == 1
                        && enabled.load(Ordering::Acquire)
                    {
                        let active = enabled.clone();
                        crate::ui_thread::post(move || {
                            if active.load(Ordering::Acquire) {
                                crate::frame::open_mini_popup_window();
                            }
                        });
                    }
                }
                unsafe {
                    UnregisterHotKey(0, 1);
                }
            })
            .map_err(|e| ShortcutError::Io(e.to_string()))?;
        let thread = rx
            .recv()
            .map_err(|_| ShortcutError::GlobalHotkeyUnavailable)?;
        Ok(Self {
            chord: chord.clone(),
            thread,
            worker: Some(worker),
            live,
        })
    }
}
impl Drop for Hotkey {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
        unsafe {
            PostThreadMessageW(self.thread, 0x12, 0, 0);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn change_hotkey<T>(
    next: Option<&KeyChord>,
    save: impl FnOnce() -> Result<T, ShortcutError>,
) -> Result<T, ShortcutError> {
    let mut current = HOTKEY.lock().unwrap_or_else(|e| e.into_inner());
    if current.as_ref().map(|r| &r.chord) == next {
        return save();
    }
    let replacement = next.map(Hotkey::reserve).transpose()?;
    let saved = save()?;
    *current = replacement;
    if let Some(key) = current.as_ref() {
        key.live.store(true, Ordering::Release);
    }
    Ok(saved)
}

pub(crate) fn global_binding() -> Option<KeyChord> {
    HOTKEY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|key| key.chord.clone())
}

pub(crate) fn stop_hotkey() {
    HOTKEY.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// Migrate only the current Windows binding of the pinned shell command.
/// Keep the legacy preference until both registration and persistence succeed.
pub(crate) fn restore_mini_binding(context: &RequestContext, profile: &Path) -> Result<(), String> {
    let _guard = crate::api::SHORTCUTS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _controls_guard = crate::frame::PROFILE_CONTROLS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut store = ShortcutStore::load(&profile.join("naru")).map_err(|e| e.to_string())?;
    let command = ShortcutCommand::OpenMiniPopup;
    let saved = store.get_binding(command).cloned();
    let enabled = naru_browser::settings_controls::read(profile)?.mini_popup_enabled;
    // Always restore the saved binding first. A failed replacement cannot
    // take the previous key away from a running profile.
    change_hotkey(saved.as_ref().filter(|_| enabled), || Ok(())).map_err(|e| e.to_string())?;
    let key = CefString::from("extensions.commands");
    let dictionary = context
        .preference(Some(&key))
        .and_then(|value| value.dictionary());
    let mut legacy = None;
    if let Some(dict) = &dictionary {
        let mut keys = CefStringList::new();
        if dict.keys(Some(&mut keys)) == 0 {
            return Err("확장 단축키를 읽을 수 없습니다.".into());
        }
        for name in keys {
            let Some(shortcut) = name
                .strip_prefix("windows:")
                .and_then(|s| s.split(':').next())
            else {
                continue;
            };
            let Some(entry) = dict.dictionary(Some(&CefString::from(name.as_str()))) else {
                continue;
            };
            let field =
                |k: &str| CefString::from(&entry.string(Some(&CefString::from(k)))).to_string();
            if field("extension") == crate::config::SHELL_EXTENSION_ID
                && field("command_name") == "open-mini-chat"
            {
                let chord = crate::api::parse_extension_shortcut_chord(shortcut)
                    .ok_or("기존 확장 단축키를 이전할 수 없습니다.")?;
                if legacy.replace((name, chord)).is_some() {
                    return Err("기존 확장 단축키가 여러 개입니다.".into());
                }
            }
        }
    }
    let Some((name, chord)) = legacy else {
        return Ok(());
    };
    if context.can_set_preference(Some(&key)) == 0 {
        return Err("기존 확장 단축키가 관리 정책으로 고정되어 있습니다.".into());
    }
    let mut bindings = dictionary
        .and_then(|d| d.copy(0))
        .ok_or("확장 단축키를 읽을 수 없습니다.")?;
    if bindings.remove(Some(&CefString::from(name.as_str()))) == 0 {
        return Err("기존 확장 단축키를 찾을 수 없습니다.".into());
    }
    let mut value = value_create().ok_or("확장 단축키를 이전할 수 없습니다.")?;
    if value.set_dictionary(Some(&mut bindings)) == 0 {
        return Err("확장 단축키를 이전할 수 없습니다.".into());
    }
    let reserved = crate::api::extension_reserved_chords_for_profile(command, Some(profile));
    change_hotkey(enabled.then_some(&chord), || {
        store.set_binding(command, Some(chord.clone()), &reserved)?;
        let mut error = CefString::from("-");
        if context.set_preference(Some(&key), Some(&mut value), Some(&mut error)) == 0 {
            store.set_binding(command, saved.clone(), &[])?;
            return Err(ShortcutError::Io(
                "기존 확장 단축키를 이전하지 못했습니다.".into(),
            ));
        }
        Ok(())
    })
    .map_err(|e| e.to_string())
}

pub(crate) fn set_mini_enabled(profile: &Path, enabled: bool) -> Result<(), String> {
    let _guard = crate::api::SHORTCUTS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _controls_guard = crate::frame::PROFILE_CONTROLS_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let store = ShortcutStore::load(&profile.join("naru")).map_err(|e| e.to_string())?;
    let chord = store
        .get_binding(ShortcutCommand::OpenMiniPopup)
        .filter(|_| enabled);
    let settings = change_hotkey(chord, || {
        naru_browser::settings_controls::update(profile, |s| s.mini_popup_enabled = enabled)
            .map_err(ShortcutError::Io)
    })
    .map_err(|e| e.to_string())?;
    crate::frame::set_profile_controls(settings);
    crate::frame::reload_shortcuts();
    Ok(())
}

/// Windows Virtual Key Code for IME composition character.
pub const VK_PROCESSKEY: i32 = 0xE5;

// Common Windows Virtual Key Codes
pub const VK_TAB: i32 = 0x09;
pub const VK_RETURN: i32 = 0x0D;
pub const VK_ESCAPE: i32 = 0x1B;
pub const VK_SPACE: i32 = 0x20;
pub const VK_LEFT: i32 = 0x25;
pub const VK_UP: i32 = 0x26;
pub const VK_RIGHT: i32 = 0x27;
pub const VK_DOWN: i32 = 0x28;
pub const VK_DELETE: i32 = 0x2E;
pub const VK_F1: i32 = 0x70;
pub const VK_F12: i32 = 0x7B;

// CEF EventFlags bitmasks
pub const EVENTFLAG_SHIFT_DOWN: u32 = 2;
pub const EVENTFLAG_CONTROL_DOWN: u32 = 4;
pub const EVENTFLAG_ALT_DOWN: u32 = 8;
pub const EVENTFLAG_COMMAND_DOWN: u32 = 128; // Win on Windows, Command on macOS

pub fn is_ime_composing(windows_key_code: i32) -> bool {
    windows_key_code == VK_PROCESSKEY
}

/// Converts a CEF `KeyEvent` into a normalized `KeyChord`.
pub fn key_event_to_chord(event: &KeyEvent) -> Option<KeyChord> {
    if is_ime_composing(event.windows_key_code) {
        return None;
    }

    // Exclude Windows / Command key to prevent chords like Win+Ctrl+L from matching Ctrl+L
    if (event.modifiers & EVENTFLAG_COMMAND_DOWN) != 0 {
        return None;
    }

    let modifiers = Modifiers {
        ctrl: (event.modifiers & EVENTFLAG_CONTROL_DOWN) != 0,
        alt: (event.modifiers & EVENTFLAG_ALT_DOWN) != 0,
        shift: (event.modifiers & EVENTFLAG_SHIFT_DOWN) != 0,
    };

    let vk = event.windows_key_code;
    let code = match vk {
        0x41..=0x5A => {
            // 'A' ..= 'Z'
            let ch = (vk as u8) as char;
            format!("Key{ch}")
        }
        0x30..=0x39 => {
            // '0' ..= '9'
            let ch = (vk as u8) as char;
            format!("Digit{ch}")
        }
        VK_F1..=VK_F12 => {
            let f_num = vk - VK_F1 + 1;
            format!("F{f_num}")
        }
        VK_ESCAPE => "Escape".to_string(),
        VK_RETURN => "Enter".to_string(),
        VK_TAB => "Tab".to_string(),
        VK_SPACE => "Space".to_string(),
        VK_DELETE => "Delete".to_string(),
        VK_LEFT => "ArrowLeft".to_string(),
        VK_UP => "ArrowUp".to_string(),
        VK_RIGHT => "ArrowRight".to_string(),
        VK_DOWN => "ArrowDown".to_string(),
        _ => return None,
    };

    Some(KeyChord { modifiers, code })
}

pub type ShortcutHandler = Arc<dyn Fn(ShortcutCommand) + Send + Sync>;

/// Dispatches matched shortcut commands to the host router.
#[derive(Clone, Default)]
pub struct CommandRouter {
    bindings: BTreeMap<ShortcutCommand, Option<KeyChord>>,
    handler: Option<ShortcutHandler>,
}

impl CommandRouter {
    #[allow(dead_code)]
    pub fn new(store: &ShortcutStore) -> Self {
        Self {
            bindings: store.bindings().clone(),
            handler: None,
        }
    }

    pub fn with_defaults() -> Self {
        Self {
            bindings: naru_browser::shortcut_store::default_bindings(),
            handler: None,
        }
    }

    pub fn set_handler<F>(&mut self, handler: F)
    where
        F: Fn(ShortcutCommand) + Send + Sync + 'static,
    {
        self.handler = Some(Arc::new(handler));
    }

    pub fn dispatch(&self, cmd: ShortcutCommand) {
        if let Some(ref h) = self.handler {
            h(cmd);
        }
    }

    pub fn match_chord(&self, chord: &KeyChord) -> Option<ShortcutCommand> {
        for (&cmd, bound) in &self.bindings {
            if let Some(ref c) = bound {
                if c == chord {
                    return Some(cmd);
                }
            }
        }
        None
    }
}

thread_local! {
    static ACTIVE_ROUTER: RefCell<CommandRouter> = RefCell::new(CommandRouter::with_defaults());
}

#[allow(dead_code)]
pub fn set_active_router(router: CommandRouter) {
    ACTIVE_ROUTER.with(|r| *r.borrow_mut() = router);
}

pub fn set_shortcut_handler<F>(handler: F)
where
    F: Fn(ShortcutCommand) + Send + Sync + 'static,
{
    ACTIVE_ROUTER.with(|r| {
        r.borrow_mut().set_handler(handler);
    });
}

wrap_keyboard_handler! {
    pub struct NaruKeyboardHandler;

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut MSG>,
            is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let Some(event) = event else { return 0 };

            // 1. Korean/CJK IME protection: Never intercept VK_PROCESSKEY
            if is_ime_composing(event.windows_key_code) {
                return 0;
            }

            // Only inspect keydown events
            if event.type_ != KeyEventType::RAWKEYDOWN
                && event.type_ != KeyEventType::KEYDOWN
            {
                return 0;
            }

            // 2. Parse key chord
            let Some(chord) = key_event_to_chord(event) else {
                return 0;
            };

            // 3. System reserved chords are untouched (e.g. Alt+F4)
            if is_reserved_system_chord(&chord) {
                return 0;
            }

            // 4. Match against active router: mark accelerator so CEF routes to on_key_event
            let matched = ACTIVE_ROUTER.with(|r| r.borrow().match_chord(&chord));
            if let Some(_cmd) = matched {
                if let Some(flag) = is_keyboard_shortcut {
                    *flag = 1;
                }
                // Return 0 so CEF routes the shortcut to on_key_event instead of swallowing it!
                return 0;
            }

            0
        }

        fn on_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut MSG>,
        ) -> ::std::os::raw::c_int {
            let Some(event) = event else { return 0 };

            if is_ime_composing(event.windows_key_code) {
                return 0;
            }

            if event.type_ != KeyEventType::RAWKEYDOWN && event.type_ != KeyEventType::KEYDOWN {
                return 0;
            }

            let Some(chord) = key_event_to_chord(event) else {
                return 0;
            };

            if is_reserved_system_chord(&chord) {
                return 0;
            }

            let to_dispatch = ACTIVE_ROUTER.with(|r| {
                let router = r.borrow();
                if let Some(cmd) = router.match_chord(&chord) {
                    Some((cmd, router.handler.clone()))
                } else {
                    None
                }
            });

            if let Some((cmd, handler)) = to_dispatch {
                if let Some(h) = handler {
                    h(cmd);
                }
                1 // Consumed and dispatched!
            } else {
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_hotkey_conflict_and_failed_save_preserve_the_previous_registration() {
        let _guard = crate::api::SHORTCUTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut keys = ["F12", "F11", "F10", "F9", "F8", "F7"]
            .into_iter()
            .map(|code| KeyChord {
                modifiers: Modifiers {
                    ctrl: true,
                    shift: true,
                    alt: true,
                },
                code: code.into(),
            });
        // Use two currently available keys, releasing only our own registrations.
        let old = keys
            .find(|key| change_hotkey(Some(key), || Ok(())).is_ok())
            .expect("first free key");
        let blocked = keys
            .find_map(|key| Hotkey::reserve(&key).ok())
            .expect("second free key");
        assert!(matches!(
            change_hotkey(Some(&blocked.chord), || panic!("must not save on conflict")),
            Err::<(), _>(ShortcutError::GlobalHotkeyUnavailable)
        ));
        assert_eq!(global_binding().as_ref(), Some(&old));
        let next = blocked.chord.clone();
        drop(blocked);
        assert!(
            change_hotkey(Some(&next), || Err::<(), _>(ShortcutError::Io(
                "test".into()
            )))
            .is_err()
        );
        assert_eq!(global_binding().as_ref(), Some(&old));
        change_hotkey(Some(&next), || Ok(())).unwrap();
        assert_eq!(global_binding().as_ref(), Some(&next));
        stop_hotkey();
        assert!(global_binding().is_none());
    }

    #[test]
    fn korean_ime_composition_is_never_intercepted() {
        assert!(is_ime_composing(VK_PROCESSKEY));
        let ime_event = KeyEvent {
            size: std::mem::size_of::<KeyEvent>(),
            type_: KeyEventType::RAWKEYDOWN,
            modifiers: 0,
            windows_key_code: VK_PROCESSKEY,
            native_key_code: VK_PROCESSKEY,
            is_system_key: 0,
            character: 0,
            unmodified_character: 0,
            focus_on_editable_field: 1,
        };
        assert_eq!(key_event_to_chord(&ime_event), None);
    }

    #[test]
    fn global_shortcuts_match_even_with_editable_field_focus() {
        let router = CommandRouter::with_defaults();

        // 1. Ctrl+Shift+T (RestoreClosedTab)
        let ctrl_shift_t = KeyChord {
            modifiers: Modifiers::CTRL_SHIFT,
            code: "KeyT".to_string(),
        };
        assert_eq!(
            router.match_chord(&ctrl_shift_t),
            Some(ShortcutCommand::RestoreClosedTab)
        );

        // 2. Alt+Shift+Y (ToggleSidePanel)
        let alt_shift_y = KeyChord {
            modifiers: Modifiers::ALT_SHIFT,
            code: "KeyY".to_string(),
        };
        assert_eq!(
            router.match_chord(&alt_shift_y),
            Some(ShortcutCommand::ToggleSidePanel)
        );

        // 3. Ctrl+L (FocusAddressBar)
        let ctrl_l = KeyChord {
            modifiers: Modifiers::CTRL,
            code: "KeyL".to_string(),
        };
        assert_eq!(
            router.match_chord(&ctrl_l),
            Some(ShortcutCommand::FocusAddressBar)
        );

        // 4. Alt+F4 (System reserved - not in router)
        let alt_f4 = KeyChord {
            modifiers: Modifiers::ALT,
            code: "F4".to_string(),
        };
        assert!(is_reserved_system_chord(&alt_f4));
        assert_eq!(router.match_chord(&alt_f4), None);
    }

    #[test]
    fn win_key_event_is_excluded_from_matching() {
        // Win + Ctrl + L should NOT produce a chord or match Ctrl+L
        let win_ctrl_l = KeyEvent {
            size: std::mem::size_of::<KeyEvent>(),
            type_: KeyEventType::RAWKEYDOWN,
            modifiers: EVENTFLAG_CONTROL_DOWN | EVENTFLAG_COMMAND_DOWN,
            windows_key_code: 0x4C, // 'L'
            native_key_code: 0x4C,
            is_system_key: 0,
            character: 0,
            unmodified_character: 0,
            focus_on_editable_field: 0,
        };
        assert_eq!(key_event_to_chord(&win_ctrl_l), None);

        // Bare Ctrl + L matches KeyL
        let ctrl_l = KeyEvent {
            size: std::mem::size_of::<KeyEvent>(),
            type_: KeyEventType::RAWKEYDOWN,
            modifiers: EVENTFLAG_CONTROL_DOWN,
            windows_key_code: 0x4C, // 'L'
            native_key_code: 0x4C,
            is_system_key: 0,
            character: 0,
            unmodified_character: 0,
            focus_on_editable_field: 0,
        };
        let chord = key_event_to_chord(&ctrl_l).unwrap();
        assert_eq!(chord.modifiers, Modifiers::CTRL);
        assert_eq!(chord.code, "KeyL");
    }

    #[test]
    fn keyboard_handler_accelerator_pipeline_flow() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let handler = NaruKeyboardHandler::new();
        let received = Arc::new(AtomicBool::new(false));
        let rx_clone = received.clone();

        set_shortcut_handler(move |cmd| {
            if cmd == ShortcutCommand::FocusAddressBar {
                rx_clone.store(true, Ordering::SeqCst);
            }
        });

        let ctrl_l = KeyEvent {
            size: std::mem::size_of::<KeyEvent>(),
            type_: KeyEventType::RAWKEYDOWN,
            modifiers: EVENTFLAG_CONTROL_DOWN,
            windows_key_code: 0x4C, // 'L'
            native_key_code: 0x4C,
            is_system_key: 0,
            character: 0,
            unmodified_character: 0,
            focus_on_editable_field: 1,
        };

        // 1. on_pre_key_event must mark is_keyboard_shortcut = 1 and return 0 (not swallow)
        let mut is_shortcut = 0;
        let pre_res = handler.on_pre_key_event(None, Some(&ctrl_l), None, Some(&mut is_shortcut));
        assert_eq!(pre_res, 0, "on_pre_key_event must return 0 to allow on_key_event delivery");
        assert_eq!(is_shortcut, 1, "is_keyboard_shortcut flag must be set to 1");

        // 2. on_key_event executes dispatch and returns 1 (consumed)
        let key_res = handler.on_key_event(None, Some(&ctrl_l), None);
        assert_eq!(key_res, 1, "on_key_event must return 1 when shortcut is dispatched");
        assert!(received.load(Ordering::SeqCst), "shortcut handler must receive the dispatched command");
    }
}
