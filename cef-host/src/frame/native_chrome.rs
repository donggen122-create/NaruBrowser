//! Native CEF Views window chrome (Topbar, Collapsible Sidebar, and Zero-Renderer Start Screen).
//!
//! Eliminates permanent `frame-shell.html` and `newtab.html` extension renderer instances while
//! preserving instant fallback to HTML frame panes when `NARU_HTML_FRAME=1` is set.

use super::{box_layout_settings, CANVAS_GAP_DIP, TOPBAR_HEIGHT_DIP};
use crate::ui_thread;
use cef::*;
use std::cell::RefCell;

pub(crate) fn use_native_chrome() -> bool {
    super::enabled()
        && std::env::var("NARU_NATIVE_CHROME").as_deref() == Ok("1")
        && std::env::var("NARU_HTML_FRAME").as_deref() != Ok("1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeAction {
    ToggleSidebar,
    GoBack,
    GoForward,
    Reload,
    ToggleBookmark,
    ToggleAdblock,
    OpenMediaWindow,
    SleepInactiveTabs,
    CycleMemoryPreset,
    ToggleSidePanel,
    Minimize,
    MaximizeRestore,
    CloseWindow,
    NewTab,
    ActivateTab(i32),
    CloseTab(i32),
    OpenNaruPage(&'static str),
    SetStartMode(bool),
    OpenQuickUrl(&'static str),
}

#[derive(Clone, Copy)]
struct NativePalette {
    frame_bg: u32,
    sidebar_bg: u32,
    surface_bg: u32,
    input_bg: u32,
    ink: u32,
    muted: u32,
    accent: u32,
    accent_ink: u32,
    active_tab_bg: u32,
    subtle_btn_bg: u32,
}

const PALETTE_LIGHT: NativePalette = NativePalette {
    frame_bg: 0xFFE9_EFF5,
    sidebar_bg: 0xFFE9_EFF5,
    surface_bg: 0xFFFF_FFFF,
    input_bg: 0xFFFF_FFFF,
    ink: 0xFF11_1827,
    muted: 0xFF4B_5563,
    accent: 0xFF0F_6B73,
    accent_ink: 0xFFFF_FFFF,
    active_tab_bg: 0xFFFF_FFFF,
    subtle_btn_bg: 0xFFDC_E5EF,
};

const PALETTE_DARK: NativePalette = NativePalette {
    frame_bg: 0xFF14_181F,
    sidebar_bg: 0xFF14_181F,
    surface_bg: 0xFF1E_2530,
    input_bg: 0xFFE8_EDF3,
    ink: 0xFFF1_F5F9,
    muted: 0xFF94_A3B8,
    accent: 0xFF0D_9488,
    accent_ink: 0xFFFF_FFFF,
    active_tab_bg: 0xFF27_3244,
    subtle_btn_bg: 0xFF1E_2634,
};

const PALETTE_PRIVATE: NativePalette = NativePalette {
    frame_bg: 0xFF1A_1426,
    sidebar_bg: 0xFF1A_1426,
    surface_bg: 0xFF24_1C36,
    input_bg: 0xFFF3_E8FF,
    ink: 0xFFF3_E8FF,
    muted: 0xFFC0_84FC,
    accent: 0xFF93_33EA,
    accent_ink: 0xFFFF_FFFF,
    active_tab_bg: 0xFF35_2852,
    subtle_btn_bg: 0xFF2A_2040,
};

fn palette_for(dark: bool, is_private: bool) -> NativePalette {
    if is_private {
        PALETTE_PRIVATE
    } else if dark {
        PALETTE_DARK
    } else {
        PALETTE_LIGHT
    }
}

wrap_panel_delegate! {
    struct SizedPanelDelegate {
        pref_w: i32,
        pref_h: i32,
        min_w: i32,
        min_h: i32,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: self.pref_w,
                height: self.pref_h,
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: self.min_w,
                height: self.min_h,
            }
        }
    }

    impl PanelDelegate {}
}

wrap_panel_delegate! {
    struct DynamicSidebarPanelDelegate {
        window_id: i32,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: super::cached_sidebar_width(self.window_id),
                height: 600,
            }
        }

        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: super::cached_sidebar_width(self.window_id),
                height: 200,
            }
        }
    }

    impl PanelDelegate {}
}

pub(crate) fn make_splitter_panel(width: i32) -> Option<(Panel, Panel)> {
    let mut del = SizedPanelDelegate::new(width, 100, width, 100);
    let outer = panel_create(Some(&mut del))?;
    let pad = ((width - 1) / 2).max(1);
    let right_pad = (width - 1 - pad).max(0);
    let layout = outer.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets {
            top: 0,
            bottom: 0,
            left: pad,
            right: right_pad,
        },
        0,
    )));
    let mut line_del = SizedPanelDelegate::new(1, 100, 1, 100);
    let line = panel_create(Some(&mut line_del))?;
    outer.add_child_view(Some(&mut View::from(&line)));
    if let Some(ref l) = layout {
        l.set_flex_for_view(Some(&mut View::from(&line)), 1);
    }
    Some((outer, line))
}

wrap_button_delegate! {
    struct NativeButtonDelegate {
        window_id: i32,
        action: NativeAction,
    }

    impl ViewDelegate {}

    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let wid = self.window_id;
            let action = self.action;
            let _ = ui_thread::post(move || super::handle_native_action(wid, action));
        }
    }
}

wrap_textfield_delegate! {
    struct NativeTextfieldDelegate {
        window_id: i32,
        is_start_box: bool,
    }

    impl ViewDelegate {
        fn on_blur(&self, _view: Option<&mut View>) {
            if !self.is_start_box {
                let wid = self.window_id;
                let _ = ui_thread::post(move || super::force_sync_native_chrome(wid));
            }
        }
    }

    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> ::std::os::raw::c_int {
            const VK_RETURN: i32 = 0x0D;
            const VK_ESCAPE: i32 = 0x1B;
            const VK_PROCESSKEY: i32 = 0xE5;

            let Some(ev) = event else {
                return 0;
            };
            // Never intercept active Korean/IME composition events.
            if ev.windows_key_code == VK_PROCESSKEY {
                return 0;
            }
            if ev.type_ != KeyEventType::RAWKEYDOWN {
                return 0;
            }
            if ev.windows_key_code == VK_RETURN {
                let text = textfield
                    .map(|tf| CefString::from(&tf.text()).to_string())
                    .unwrap_or_default();
                let wid = self.window_id;
                let is_start = self.is_start_box;
                let _ = ui_thread::post(move || {
                    super::handle_native_submit(wid, is_start, text);
                });
                return 1;
            }
            if ev.windows_key_code == VK_ESCAPE {
                let wid = self.window_id;
                let _ = ui_thread::post(move || super::escape_native_textfield(wid));
                return 1;
            }
            0
        }
    }
}

fn make_button(
    window_id: i32,
    action: NativeAction,
    label: &str,
    tooltip: &str,
    font: &str,
    min_size: Size,
    align: HorizontalAlignment,
) -> Option<LabelButton> {
    let mut delegate = NativeButtonDelegate::new(window_id, action);
    let btn = label_button_create(Some(&mut delegate), Some(&CefString::from(label)))?;
    btn.set_font_list(Some(&CefString::from(font)));
    btn.set_horizontal_alignment(align);
    btn.set_minimum_size(Some(&min_size));
    btn.set_ink_drop_enabled(1);
    if !tooltip.is_empty() {
        btn.set_tooltip_text(Some(&CefString::from(tooltip)));
        btn.set_accessible_name(Some(&CefString::from(tooltip)));
    } else {
        btn.set_accessible_name(Some(&CefString::from(label)));
    }
    Some(btn)
}

fn style_btn(btn: &LabelButton, bg: u32, fg: u32, hover_fg: u32) {
    View::from(btn).set_background_color(bg);
    btn.set_enabled_text_colors(fg);
    btn.set_text_color(ButtonState::HOVERED, hover_fg);
    btn.set_text_color(ButtonState::PRESSED, hover_fg);
    btn.set_text_color(ButtonState::DISABLED, fg & 0x7FFF_FFFF);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeTabItem {
    pub(crate) id: i32,
    pub(crate) title: String,
    pub(crate) active: bool,
    pub(crate) sleeping: bool,
    pub(crate) pinned: bool,
    pub(crate) audible: bool,
    pub(crate) loading: bool,
    pub(crate) is_agent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeSyncState {
    pub(crate) is_private: bool,
    pub(crate) is_app_window: bool,
    pub(crate) dark_theme: bool,
    pub(crate) active_url: String,
    pub(crate) active_is_start: bool,
    pub(crate) active_loading: bool,
    pub(crate) can_go_back: bool,
    pub(crate) can_go_forward: bool,
    pub(crate) bookmarked: bool,
    pub(crate) adblock_enabled: bool,
    pub(crate) adblock_blocked: u64,
    pub(crate) sleeping_tabs: usize,
    pub(crate) preset_label: &'static str,
    pub(crate) preset_tooltip: String,
    pub(crate) sidepanel_open: bool,
    pub(crate) start_ask_mode: bool,
    pub(crate) tabs: Vec<NativeTabItem>,
}

pub(crate) struct NativeChromeUi {
    window_id: i32,
    sidebar_width: i32,
    pub(crate) topbar_panel: Panel,
    pub(crate) sidebar_panel: Panel,
    pub(crate) start_panel: Panel,
    pub(crate) omnibox: Textfield,
    pub(crate) start_input: Textfield,
    drag_spacer: Panel,

    sidebar_btn: LabelButton,
    back_btn: LabelButton,
    fwd_btn: LabelButton,
    reload_btn: LabelButton,
    bookmark_btn: LabelButton,
    adblock_btn: LabelButton,
    media_btn: LabelButton,
    sleep_btn: LabelButton,
    preset_btn: LabelButton,
    sidepanel_btn: LabelButton,
    min_btn: LabelButton,
    max_btn: LabelButton,
    close_btn: LabelButton,

    side_head: Panel,
    brand_btn: LabelButton,
    new_tab_btn: LabelButton,
    collapse_btn: LabelButton,
    tab_scroll: ScrollView,
    tab_list_panel: Panel,
    sidebar_footer_row: Panel,
    footer_buttons: Vec<LabelButton>,

    start_brand_btn: LabelButton,
    start_hint_btn: LabelButton,
    start_search_btn: LabelButton,
    start_ask_btn: LabelButton,
    start_quick_buttons: Vec<LabelButton>,

    last_tabs_sig: String,
    last_omnibox_url: String,
    last_theme: Option<(bool, bool)>,
    sleep_flash_active: RefCell<bool>,
}

impl NativeChromeUi {
    pub(crate) fn force_omnibox_url(&mut self, url: &str) {
        self.omnibox.set_text(Some(&CefString::from(url)));
        self.last_omnibox_url = url.to_string();
    }

    pub(crate) fn set_sidebar_width(&mut self, width: i32) {
        if self.sidebar_width != width {
            self.sidebar_width = width;
            self.last_tabs_sig.clear();
        }
        View::from(&self.sidebar_panel).invalidate_layout();
    }

    pub(crate) fn apply_theme(&mut self, dark: bool, is_private: bool) {
        self.last_theme = Some((dark, is_private));
        self.last_tabs_sig.clear();
        let p = palette_for(dark, is_private);
        View::from(&self.topbar_panel).set_background_color(p.frame_bg);
        View::from(&self.drag_spacer).set_background_color(p.frame_bg);
        View::from(&self.sidebar_panel).set_background_color(p.sidebar_bg);
        View::from(&self.side_head).set_background_color(p.sidebar_bg);
        View::from(&self.tab_scroll).set_background_color(p.sidebar_bg);
        View::from(&self.tab_list_panel).set_background_color(p.sidebar_bg);
        View::from(&self.sidebar_footer_row).set_background_color(p.sidebar_bg);
        View::from(&self.start_panel).set_background_color(p.surface_bg);
        View::from(&self.omnibox).set_background_color(p.input_bg);
        View::from(&self.start_input).set_background_color(p.input_bg);

        for btn in [
            &self.sidebar_btn,
            &self.back_btn,
            &self.fwd_btn,
            &self.reload_btn,
            &self.bookmark_btn,
            &self.adblock_btn,
            &self.media_btn,
            &self.sleep_btn,
            &self.preset_btn,
            &self.sidepanel_btn,
            &self.min_btn,
            &self.max_btn,
        ] {
            style_btn(btn, p.frame_bg, p.ink, p.accent);
        }
        style_btn(&self.close_btn, p.frame_bg, p.ink, 0xFFDC_2626);
        style_btn(&self.brand_btn, p.sidebar_bg, p.ink, p.accent);
        style_btn(&self.new_tab_btn, p.subtle_btn_bg, p.ink, p.accent);
        style_btn(&self.collapse_btn, p.sidebar_bg, p.muted, p.ink);
        for btn in &self.footer_buttons {
            style_btn(btn, p.subtle_btn_bg, p.muted, p.ink);
        }
        style_btn(&self.start_brand_btn, p.surface_bg, p.ink, p.accent);
        style_btn(&self.start_hint_btn, p.surface_bg, p.muted, p.muted);
        for btn in &self.start_quick_buttons {
            style_btn(btn, p.subtle_btn_bg, p.ink, p.accent);
        }
    }

    pub(crate) fn flash_sleep_done(&self, window_id: i32) {
        *self.sleep_flash_active.borrow_mut() = true;
        self.sleep_btn.set_text(Some(&CefString::from("✓ 절전")));
        ui_thread::post_delayed(1500, move || {
            super::clear_native_sleep_flash(window_id);
        });
    }

    pub(crate) fn clear_sleep_flash(&self, sleeping_tabs: usize) {
        *self.sleep_flash_active.borrow_mut() = false;
        let label = format!("⚡ {sleeping_tabs}");
        self.sleep_btn.set_text(Some(&CefString::from(label.as_str())));
    }

    pub(crate) fn relayout_tab_list(&self, tab_count: usize) {
        let viewport_w = View::from(&self.tab_scroll).size().width;
        let base_w = if viewport_w > 40 {
            viewport_w
        } else {
            (self.sidebar_width - CANVAS_GAP_DIP * 2).max(180)
        };
        let pref = View::from(&self.tab_list_panel).preferred_size();
        let row_min_h = (tab_count as i32) * 34;
        let target_h = pref.height.max(row_min_h).max(34);
        let scroll_h = View::from(&self.tab_scroll).size().height;
        let scrollbar_pad = if scroll_h > 0 && target_h > scroll_h { 14 } else { 0 };
        let content_w = (base_w - scrollbar_pad).max(140);
        View::from(&self.tab_list_panel).set_size(Some(&Size {
            width: content_w,
            height: target_h,
        }));
        self.tab_list_panel.layout();
        View::from(&self.tab_scroll).invalidate_layout();
        self.sidebar_panel.layout();
    }

    pub(crate) fn compute_drag_regions(&self, window: &Window) -> Vec<DraggableRegion> {
        let win_rect = window.bounds_in_screen();
        let grip_rect = View::from(&self.drag_spacer).bounds_in_screen();
        if grip_rect.width <= 0 || grip_rect.height <= 0 {
            return Vec::new();
        }
        vec![DraggableRegion {
            bounds: Rect {
                x: grip_rect.x - win_rect.x,
                y: grip_rect.y - win_rect.y,
                width: grip_rect.width,
                height: grip_rect.height,
            },
            draggable: 1,
        }]
    }

    pub(crate) fn sync(&mut self, state: &NativeSyncState) {
        let p = palette_for(state.dark_theme, state.is_private);
        if self.last_theme != Some((state.dark_theme, state.is_private)) {
            self.apply_theme(state.dark_theme, state.is_private);
        }

        View::from(&self.back_btn).set_enabled(i32::from(state.can_go_back));
        View::from(&self.fwd_btn).set_enabled(i32::from(state.can_go_forward));
        self.reload_btn
            .set_text(Some(&CefString::from(if state.active_loading { "✕" } else { "↻" })));
        self.bookmark_btn
            .set_text(Some(&CefString::from(if state.bookmarked { "★" } else { "☆" })));
        let ab_text = if state.adblock_enabled {
            format!("🛡 {}", state.adblock_blocked)
        } else {
            "🛡 꺼짐".to_string()
        };
        self.adblock_btn.set_text(Some(&CefString::from(ab_text.as_str())));
        View::from(&self.adblock_btn).set_enabled(i32::from(!state.is_private));
        if !*self.sleep_flash_active.borrow() {
            let sleep_text = format!("⚡ {}", state.sleeping_tabs);
            self.sleep_btn
                .set_text(Some(&CefString::from(sleep_text.as_str())));
        }
        self.preset_btn
            .set_text(Some(&CefString::from(state.preset_label)));
        if !state.preset_tooltip.is_empty() {
            self.preset_btn
                .set_tooltip_text(Some(&CefString::from(state.preset_tooltip.as_str())));
        }

        let hide_normal_only = state.is_private || state.is_app_window;
        View::from(&self.media_btn).set_visible(i32::from(cfg!(windows) && !hide_normal_only));
        View::from(&self.media_btn).set_enabled(i32::from(
            !hide_normal_only && crate::media_window::allows(&state.active_url),
        ));
        View::from(&self.sidepanel_btn).set_visible(i32::from(!hide_normal_only));
        if state.sidepanel_open {
            style_btn(&self.sidepanel_btn, p.accent, p.accent_ink, p.accent_ink);
        } else {
            style_btn(&self.sidepanel_btn, p.frame_bg, p.ink, p.accent);
        }
        View::from(&self.sidebar_footer_row).set_visible(i32::from(!hide_normal_only));
        View::from(&self.preset_btn).set_visible(i32::from(!hide_normal_only));
        View::from(&self.sleep_btn).set_visible(i32::from(!state.is_app_window));

        // Update omnibox only when active URL changed and user is not editing it.
        let desired_omni = if state.active_is_start {
            ""
        } else {
            state.active_url.as_str()
        };
        if View::from(&self.omnibox).has_focus() == 0 && self.last_omnibox_url != desired_omni {
            self.omnibox.set_text(Some(&CefString::from(desired_omni)));
            self.last_omnibox_url = desired_omni.to_string();
        }

        // Update Start Screen mode pill
        if state.start_ask_mode {
            style_btn(&self.start_search_btn, p.subtle_btn_bg, p.muted, p.ink);
            style_btn(&self.start_ask_btn, p.accent, p.accent_ink, p.accent_ink);
            self.start_input.set_placeholder_text(Some(&CefString::from(
                "나루 AI에게 무엇이든 물어보세요 (대화 화면에서 실행)",
            )));
        } else {
            style_btn(&self.start_search_btn, p.accent, p.accent_ink, p.accent_ink);
            style_btn(&self.start_ask_btn, p.subtle_btn_bg, p.muted, p.ink);
            self.start_input.set_placeholder_text(Some(&CefString::from(
                "검색어 또는 웹 주소를 입력하세요",
            )));
        }

        // Rebuild sidebar tab rows only when tab signature changes.
        let sig = state
            .tabs
            .iter()
            .map(|t| {
                format!(
                    "{}:{}:{}:{}:{}:{}:{}:{}",
                    t.id, t.title, t.active as u8, t.sleeping as u8, t.pinned as u8, t.audible as u8, t.loading as u8, t.is_agent as u8
                )
            })
            .collect::<Vec<_>>()
            .join("|");
        if sig != self.last_tabs_sig {
            self.last_tabs_sig = sig;
            self.tab_list_panel.remove_all_child_views();
            let row_font = "Segoe UI Variable Text, Malgun Gothic, 12px";
            let viewport_w = View::from(&self.tab_scroll).size().width;
            let row_w = if viewport_w > 40 {
                viewport_w.saturating_sub(4)
            } else {
                (self.sidebar_width - CANVAS_GAP_DIP * 2 - 4).max(160)
            };
            for t in &state.tabs {
                let mut prefix = String::new();
                if t.is_agent {
                    prefix.push_str("🤖 ");
                }
                if t.pinned {
                    prefix.push_str("📌 ");
                }
                if t.sleeping {
                    prefix.push_str("💤 ");
                } else if t.audible {
                    prefix.push_str("🔊 ");
                } else if t.loading {
                    prefix.push_str("⋯ ");
                }
                let raw_title = if t.title.trim().is_empty() {
                    "새 탭"
                } else {
                    t.title.trim()
                };
                let short: String = raw_title.chars().take(24).collect();
                let label = format!("{prefix}{short}");

                let row_bg = if t.active { p.active_tab_bg } else { p.sidebar_bg };
                let row_fg = if t.sleeping {
                    p.muted
                } else if t.active {
                    p.accent
                } else {
                    p.ink
                };

                let mut row_del = SizedPanelDelegate::new(row_w, 32, 120, 32);
                if let (Some(tab_btn), Some(close_btn), Some(row)) = (
                    make_button(
                        self.window_id,
                        NativeAction::ActivateTab(t.id),
                        &label,
                        raw_title,
                        row_font,
                        Size { width: 80, height: 30 },
                        HorizontalAlignment::LEFT,
                    ),
                    make_button(
                        self.window_id,
                        NativeAction::CloseTab(t.id),
                        "×",
                        "탭 닫기",
                        row_font,
                        Size { width: 24, height: 30 },
                        HorizontalAlignment::CENTER,
                    ),
                    panel_create(Some(&mut row_del)),
                ) {
                    style_btn(&tab_btn, row_bg, row_fg, p.accent);
                    style_btn(&close_btn, row_bg, p.muted, 0xFFDC_2626);
                    View::from(&row).set_background_color(row_bg);
                    let row_layout = row.set_to_box_layout(Some(&box_layout_settings(
                        true,
                        Insets {
                            top: 1,
                            bottom: 1,
                            left: 6,
                            right: 2,
                        },
                        2,
                    )));
                    row.add_child_view(Some(&mut View::from(&tab_btn)));
                    row.add_child_view(Some(&mut View::from(&close_btn)));
                    if let Some(ref rl) = row_layout {
                        rl.set_flex_for_view(Some(&mut View::from(&tab_btn)), 1);
                        rl.set_flex_for_view(Some(&mut View::from(&close_btn)), 0);
                    }
                    self.tab_list_panel
                        .add_child_view(Some(&mut View::from(&row)));
                }
            }
            self.relayout_tab_list(state.tabs.len());
        }
    }
}

pub(crate) fn build_native_chrome(
    window_id: i32,
    sidebar_width: i32,
    is_private: bool,
    dark: bool,
) -> Option<NativeChromeUi> {
    let icon_font = "Segoe UI Variable Text, Malgun Gothic, 12px";
    let input_font = "Segoe UI Variable Text, Malgun Gothic, 13px";
    let brand_font = "Segoe UI Variable Text, Malgun Gothic, 24px";

    // ---- Topbar ----------------------------------------------------------------
    let mut topbar_del = SizedPanelDelegate::new(800, TOPBAR_HEIGHT_DIP, 280, TOPBAR_HEIGHT_DIP);
    let topbar_panel = panel_create(Some(&mut topbar_del))?;
    let top_layout = topbar_panel.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets {
            top: 4,
            bottom: 4,
            left: 6,
            right: 6,
        },
        4,
    )));

    let sidebar_btn = make_button(
        window_id,
        NativeAction::ToggleSidebar,
        "☰",
        "사이드바 열기/접기 (Ctrl+B)",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let back_btn = make_button(
        window_id,
        NativeAction::GoBack,
        "←",
        "뒤로",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let fwd_btn = make_button(
        window_id,
        NativeAction::GoForward,
        "→",
        "앞으로",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let reload_btn = make_button(
        window_id,
        NativeAction::Reload,
        "↻",
        "새로고침 (F5)",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;

    let mut omni_del = NativeTextfieldDelegate::new(window_id, false);
    let omnibox = textfield_create(Some(&mut omni_del))?;
    omnibox.set_font_list(Some(&CefString::from(input_font)));
    omnibox.set_placeholder_text(Some(&CefString::from("검색어 또는 웹 주소를 입력하세요 (Ctrl+L)")));
    omnibox.set_accessible_name(Some(&CefString::from("주소창")));

    let mut spacer_del = SizedPanelDelegate::new(56, 30, 32, 30);
    let drag_spacer = panel_create(Some(&mut spacer_del))?;

    let bookmark_btn = make_button(
        window_id,
        NativeAction::ToggleBookmark,
        "☆",
        "현재 페이지 북마크",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let adblock_btn = make_button(
        window_id,
        NativeAction::ToggleAdblock,
        "🛡 0",
        "광고 차단 켜기/끄기",
        icon_font,
        Size { width: 48, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let media_btn = make_button(
        window_id,
        NativeAction::OpenMediaWindow,
        "영상",
        "현재 페이지를 영상 창에서 열기 · WebView2에서 별도로 로그인합니다",
        icon_font,
        Size { width: 42, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let sleep_btn = make_button(
        window_id,
        NativeAction::SleepInactiveTabs,
        "⚡ 0",
        "비활성 탭 즉시 절전",
        icon_font,
        Size { width: 46, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let preset_btn = make_button(
        window_id,
        NativeAction::CycleMemoryPreset,
        "균형",
        "메모리 절전 프리셋 전환 (균형 / 초절전 / 여유)",
        icon_font,
        Size { width: 52, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let sidepanel_btn = make_button(
        window_id,
        NativeAction::ToggleSidePanel,
        "AI",
        "AI 사이드 패널 열기/닫기",
        icon_font,
        Size { width: 34, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let min_btn = make_button(
        window_id,
        NativeAction::Minimize,
        "─",
        "최소화",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let max_btn = make_button(
        window_id,
        NativeAction::MaximizeRestore,
        "□",
        "최대화/복원",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let close_btn = make_button(
        window_id,
        NativeAction::CloseWindow,
        "✕",
        "창 닫기",
        icon_font,
        Size { width: 28, height: 30 },
        HorizontalAlignment::CENTER,
    )?;

    for v in [
        View::from(&sidebar_btn),
        View::from(&back_btn),
        View::from(&fwd_btn),
        View::from(&reload_btn),
        View::from(&omnibox),
        View::from(&drag_spacer),
        View::from(&bookmark_btn),
        View::from(&adblock_btn),
        View::from(&media_btn),
        View::from(&sleep_btn),
        View::from(&preset_btn),
        View::from(&sidepanel_btn),
        View::from(&min_btn),
        View::from(&max_btn),
        View::from(&close_btn),
    ] {
        let mut v = v;
        topbar_panel.add_child_view(Some(&mut v));
    }
    if let Some(ref tl) = top_layout {
        tl.set_flex_for_view(Some(&mut View::from(&omnibox)), 1);
    }

    // ---- Sidebar ---------------------------------------------------------------
    let mut side_del = DynamicSidebarPanelDelegate::new(window_id);
    let sidebar_panel = panel_create(Some(&mut side_del))?;
    let side_layout = sidebar_panel.set_to_box_layout(Some(&box_layout_settings(
        false,
        Insets {
            top: CANVAS_GAP_DIP,
            bottom: CANVAS_GAP_DIP,
            left: CANVAS_GAP_DIP,
            right: CANVAS_GAP_DIP,
        },
        6,
    )));

    let side_head = panel_create(None)?;
    let side_head_layout = side_head.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets { top: 0, bottom: 0, left: 0, right: 0 },
        4,
    )));
    let brand_btn = make_button(
        window_id,
        NativeAction::OpenNaruPage("settings.html"),
        if is_private { "나루 · 비공개" } else { "나루" },
        "나루 설정 열기",
        "Segoe UI Variable Text, Malgun Gothic, 14px",
        Size { width: 56, height: 30 },
        HorizontalAlignment::LEFT,
    )?;
    let new_tab_btn = make_button(
        window_id,
        NativeAction::NewTab,
        "+ 새 탭",
        "새 탭 열기 (Ctrl+T)",
        icon_font,
        Size { width: 58, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let collapse_btn = make_button(
        window_id,
        NativeAction::ToggleSidebar,
        "‹",
        "사이드바 접기",
        icon_font,
        Size { width: 26, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    side_head.add_child_view(Some(&mut View::from(&brand_btn)));
    side_head.add_child_view(Some(&mut View::from(&new_tab_btn)));
    side_head.add_child_view(Some(&mut View::from(&collapse_btn)));
    if let Some(ref hl) = side_head_layout {
        hl.set_flex_for_view(Some(&mut View::from(&brand_btn)), 1);
    }

    let tab_scroll = scroll_view_create(None)?;
    let tab_list_panel = panel_create(None)?;
    let _ = tab_list_panel.set_to_box_layout(Some(&box_layout_settings(
        false,
        Insets { top: 0, bottom: 0, left: 0, right: 0 },
        2,
    )));
    tab_scroll.set_content_view(Some(&mut View::from(&tab_list_panel)));

    let sidebar_footer_row = panel_create(None)?;
    let foot_layout = sidebar_footer_row.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets { top: 2, bottom: 0, left: 0, right: 0 },
        4,
    )));
    let mut footer_buttons = Vec::new();
    for (label, page) in [
        ("대화", "conversation.html"),
        ("Vault", "vault.html"),
        ("작업", "tasks.html"),
        ("설정", "settings.html"),
    ] {
        let btn = make_button(
            window_id,
            NativeAction::OpenNaruPage(page),
            label,
            label,
            icon_font,
            Size { width: 40, height: 28 },
            HorizontalAlignment::CENTER,
        )?;
        sidebar_footer_row.add_child_view(Some(&mut View::from(&btn)));
        if let Some(ref fl) = foot_layout {
            fl.set_flex_for_view(Some(&mut View::from(&btn)), 1);
        }
        footer_buttons.push(btn);
    }

    sidebar_panel.add_child_view(Some(&mut View::from(&side_head)));
    sidebar_panel.add_child_view(Some(&mut View::from(&tab_scroll)));
    sidebar_panel.add_child_view(Some(&mut View::from(&sidebar_footer_row)));
    if let Some(ref sl) = side_layout {
        sl.set_flex_for_view(Some(&mut View::from(&tab_scroll)), 1);
    }

    // ---- Zero-Renderer Start Screen -------------------------------------------
    let start_panel = panel_create(None)?;
    let start_vlayout = start_panel.set_to_box_layout(Some(&box_layout_settings(
        false,
        Insets { top: 24, bottom: 24, left: 24, right: 24 },
        0,
    )));
    let top_gap = panel_create(None)?;
    let bottom_gap = panel_create(None)?;

    let center_row = panel_create(None)?;
    let center_hlayout = center_row.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets { top: 0, bottom: 0, left: 0, right: 0 },
        0,
    )));
    let left_gap = panel_create(None)?;
    let right_gap = panel_create(None)?;

    let mut card_del = SizedPanelDelegate::new(540, 260, 340, 220);
    let card = panel_create(Some(&mut card_del))?;
    let _ = card.set_to_box_layout(Some(&box_layout_settings(
        false,
        Insets { top: 12, bottom: 12, left: 16, right: 16 },
        12,
    )));

    let start_brand_btn = make_button(
        window_id,
        NativeAction::OpenNaruPage("settings.html"),
        if is_private { "나루 · 비공개" } else { "나루" },
        "나루 시작 화면",
        brand_font,
        Size { width: 120, height: 38 },
        HorizontalAlignment::CENTER,
    )?;
    let start_hint_btn = make_button(
        window_id,
        NativeAction::CycleMemoryPreset,
        "초경량 네이티브 모드 · 유휴 탭 자동 절전",
        "절전 모드 전환",
        icon_font,
        Size { width: 280, height: 22 },
        HorizontalAlignment::CENTER,
    )?;

    let mut start_input_del = NativeTextfieldDelegate::new(window_id, true);
    let start_input = textfield_create(Some(&mut start_input_del))?;
    start_input.set_font_list(Some(&CefString::from(input_font)));
    start_input.set_placeholder_text(Some(&CefString::from("검색어 또는 웹 주소를 입력하세요")));
    start_input.set_accessible_name(Some(&CefString::from("새 탭 검색 또는 주소 입력")));

    let mut start_in_box_del = SizedPanelDelegate::new(500, 40, 280, 40);
    let start_in_box = panel_create(Some(&mut start_in_box_del))?;
    let _ = start_in_box.set_to_fill_layout();
    start_in_box.add_child_view(Some(&mut View::from(&start_input)));

    let mode_row = panel_create(None)?;
    let mode_layout = mode_row.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets { top: 0, bottom: 0, left: 0, right: 0 },
        8,
    )));
    let start_search_btn = make_button(
        window_id,
        NativeAction::SetStartMode(false),
        "검색",
        "웹 검색 및 URL 이동",
        icon_font,
        Size { width: 88, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let start_ask_btn = make_button(
        window_id,
        NativeAction::SetStartMode(true),
        "AI 질문",
        "나루 대화 열기",
        icon_font,
        Size { width: 88, height: 30 },
        HorizontalAlignment::CENTER,
    )?;
    let mode_pad_l = panel_create(None)?;
    let mode_pad_r = panel_create(None)?;
    mode_row.add_child_view(Some(&mut View::from(&mode_pad_l)));
    mode_row.add_child_view(Some(&mut View::from(&start_search_btn)));
    mode_row.add_child_view(Some(&mut View::from(&start_ask_btn)));
    mode_row.add_child_view(Some(&mut View::from(&mode_pad_r)));
    if let Some(ref ml) = mode_layout {
        ml.set_flex_for_view(Some(&mut View::from(&mode_pad_l)), 1);
        ml.set_flex_for_view(Some(&mut View::from(&mode_pad_r)), 1);
    }

    let quick_row = panel_create(None)?;
    let quick_layout = quick_row.set_to_box_layout(Some(&box_layout_settings(
        true,
        Insets { top: 4, bottom: 0, left: 0, right: 0 },
        6,
    )));
    let mut start_quick_buttons = Vec::new();
    for (label, url) in [
        ("GitHub", "https://github.com"),
        ("YouTube", "https://www.youtube.com"),
        ("Naver", "https://www.naver.com"),
        ("Google", "https://www.google.com"),
    ] {
        let btn = make_button(
            window_id,
            NativeAction::OpenQuickUrl(url),
            label,
            url,
            icon_font,
            Size { width: 64, height: 30 },
            HorizontalAlignment::CENTER,
        )?;
        quick_row.add_child_view(Some(&mut View::from(&btn)));
        if let Some(ref ql) = quick_layout {
            ql.set_flex_for_view(Some(&mut View::from(&btn)), 1);
        }
        start_quick_buttons.push(btn);
    }

    card.add_child_view(Some(&mut View::from(&start_brand_btn)));
    card.add_child_view(Some(&mut View::from(&start_hint_btn)));
    card.add_child_view(Some(&mut View::from(&start_in_box)));
    card.add_child_view(Some(&mut View::from(&mode_row)));
    card.add_child_view(Some(&mut View::from(&quick_row)));

    center_row.add_child_view(Some(&mut View::from(&left_gap)));
    center_row.add_child_view(Some(&mut View::from(&card)));
    center_row.add_child_view(Some(&mut View::from(&right_gap)));
    if let Some(ref chl) = center_hlayout {
        chl.set_flex_for_view(Some(&mut View::from(&left_gap)), 1);
        chl.set_flex_for_view(Some(&mut View::from(&right_gap)), 1);
    }

    start_panel.add_child_view(Some(&mut View::from(&top_gap)));
    start_panel.add_child_view(Some(&mut View::from(&center_row)));
    start_panel.add_child_view(Some(&mut View::from(&bottom_gap)));
    if let Some(ref svl) = start_vlayout {
        svl.set_flex_for_view(Some(&mut View::from(&top_gap)), 1);
        svl.set_flex_for_view(Some(&mut View::from(&bottom_gap)), 1);
    }

    let ui = NativeChromeUi {
        window_id,
        sidebar_width,
        topbar_panel,
        sidebar_panel,
        start_panel,
        omnibox,
        start_input,
        drag_spacer,
        sidebar_btn,
        back_btn,
        fwd_btn,
        reload_btn,
        bookmark_btn,
        adblock_btn,
        media_btn,
        sleep_btn,
        preset_btn,
        sidepanel_btn,
        min_btn,
        max_btn,
        close_btn,
        side_head,
        brand_btn,
        new_tab_btn,
        collapse_btn,
        tab_scroll,
        tab_list_panel,
        sidebar_footer_row,
        footer_buttons,
        start_brand_btn,
        start_hint_btn,
        start_search_btn,
        start_ask_btn,
        start_quick_buttons,
        last_tabs_sig: String::new(),
        last_omnibox_url: String::new(),
        last_theme: None,
        sleep_flash_active: RefCell::new(false),
    };
    let mut ui = ui;
    ui.apply_theme(dark, is_private);
    Some(ui)
}
