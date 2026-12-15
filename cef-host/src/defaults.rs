//! Naru's Chromium configuration: command-line switches, disabled features and
//! default preference values. Everything Naru changes about stock Chromium
//! behaviour is listed in this file.

use crate::config;

/// Browser UI language (`Settings.locale`): `locales/ko.pak`. Web content
/// language preferences are a separate profile setting.
pub const UI_LOCALE: &str = "ko";

/// Switches appended in the browser process before Chromium reads the command
/// line. `None` = switch without a value.
pub const SWITCHES: &[(&str, Option<&str>)] = &[
    // No crash handler process and no crash upload (CEF also needs a
    // crash_reporter.cfg to enable reporting; none is shipped).
    ("disable-breakpad", None),
    // No Domain Reliability beacons to Google.
    ("disable-domain-reliability", None),
    // No <a ping> hyperlink-auditing requests.
    ("no-pings", None),
    // No Google account sign-in inside the browser and no sync service.
    ("allow-browser-signin", Some("false")),
    ("disable-sync", None),
    // No "make Naru your default browser" prompt, no bundled default apps.
    ("no-default-browser-check", None),
    ("disable-default-apps", None),
    // Disable background Chromium component downloads and Chromium idle networking.
    ("disable-component-update", None),
    ("disable-background-networking", None),
    ("disable-speech-api", None),
];

/// Switches removed from the command line unless a debug flag says otherwise.
pub const REMOVED_SWITCHES: &[&str] = &[
    "no-sandbox",
    "remote-debugging-port",
    "remote-debugging-pipe",
    "remote-debugging-address",
    "remote-allow-origins",
];

/// `--disable-features` entries (base::Feature names).
///
/// `CalculateNativeWinOcclusion`: a window created behind another window (Naru
/// opened while the user focused something else during startup, or launched by
/// a background process) stayed marked as occluded after it was raised to the
/// foreground, so its page was never composited and showed white until real
/// input arrived. Measured 2026-11-12 on the debug bundle: page area 92% white
/// with the tracker, 0% without it.
///
/// `Glic`: Chromium's Gemini integration. Its "Open Gemini in 나루" buttons
/// (toolbar and tab strip) stayed visible with the `glic.*` and
/// `browser.gemini_settings` prefs alone; Naru has its own AI and never
/// contacts Gemini.
///
/// Chromium's generative-AI features, which chrome://settings lists under
/// "AI 혁신" (`chrome://settings/ai`, flag `showAiPage` in settings_ui.cc).
/// Users took that page for Naru's AI settings, which live in the built-in
/// extension. The enterprise policy prefs (GenAiDefaultSettings and friends)
/// only disable these features and leave the pages visible, so the features
/// themselves are switched off. Chromium 156 shows the section when any of
/// them is on:
/// - `SkillsEnabled` (on by default): "나루의 스킬" (chrome://settings/ai/skills)
///   and the Skills entries of the app menu.
/// - `GoogleSearchAiModeWorkspace` (on by default): the AI Mode workspace control.
/// - `Geic`, `HistoryEmbeddings` (AI history search), `Compose` (help me write),
///   `ContextualCueingV2` (AI suggestions), `Indigo`: off by default in this
///   build; listed so that a field-trial or default change cannot bring the
///   section back.
pub const DISABLED_FEATURES: &[&str] = &[
    "CalculateNativeWinOcclusion",
    "Glic",
    "SkillsEnabled",
    "GoogleSearchAiModeWorkspace",
    "Geic",
    "HistoryEmbeddings",
    "Compose",
    "ContextualCueingV2",
    "Indigo",
    "SpareRendererForSitePerProcess",
    "OptimizationHints",
    "OptimizationGuideModelDownloading",
    "MediaRouter",
    "PreloadMediaEngagementData",
    "Translate",
    "AutofillServerCommunication",
];

pub const ENABLED_FEATURES: &[&str] = &[
    "MemoryPurgeInBackground",
    "QuickIntensiveWakeUpThrottlingAfterLoading",
    "UrgentPageDiscarding",
];

pub enum PrefValue {
    Bool(bool),
    Int(i32),
    Text(String),
    Strings(&'static [&'static str]),
}

/// Default values installed with `CefPreferenceRegistrar::SetDefaultPreference`
/// (CEF API 15600) while Chromium registers its preferences. They are defaults,
/// not user values: nothing is written to the profile, and a choice the user
/// makes in chrome://settings wins and persists.
pub fn default_prefs() -> Vec<(&'static str, PrefValue)> {
    use PrefValue::*;
    vec![
        // Layout.
        ("vertical_tabs.enabled", Bool(true)),
        ("side_panel.is_right_aligned", Bool(true)),
        ("browser.show_home_button", Bool(false)),
        ("bookmark_bar.show_on_all_tabs", Bool(false)),
        // The colour of the window frame, the tab strip and the toolbar: grey
        // instead of Chromium's blue tint, so the frame and the sidebar of
        // Naru's pages read as one surface (docs/CEF_UI_OVERHAUL.md 6.8).
        ("browser.theme.is_grayscale2", Bool(true)),
        // chrome://newtab/ (Ctrl+T, new window, home) opens the built-in page.
        ("newtab_page_location_override", Text(config::shell_new_tab_url())),
        // 1 = restore the last session.
        ("session.restore_on_startup", Int(1)),
        // New tab footer ("Customize Chromium" bar, extension attribution).
        ("NewTabPage.FooterVisible", Bool(false)),
        ("ntp_footer.settings.extension_attribution", Bool(false)),
        // Google AI Mode entry points in the address bar (policy AIModeSettings: 1 = off).
        ("omnibox.ai_mode_settings", Int(1)),
        ("omnibox.show_ai_mode_omnibox_button", Bool(false)),
        ("omnibox_everywhere.show_ai_mode", Bool(false)),
        // Gemini in Chrome / glic (policy GeminiSettings: 1 = off).
        ("browser.gemini_settings", Int(1)),
        ("glic.pinned_to_tabstrip", Bool(false)),
        // Chrome Labs toolbar button (policy BrowserLabsEnabled) and its default pin.
        ("browser_labs_enabled", Bool(false)),
        ("toolbar.pinned_actions", Strings(&[])),
        // Extensions registered by other programs (registry
        // Software\Google\Chrome\Extensions, external_extensions.json):
        // policy BlockExternalExtensions.
        ("extensions.block_external_extensions", Bool(true)),
        // Google promotions, "send feedback to Google", error-page suggestions.
        ("browser.promotions_enabled", Bool(false)),
        ("feedback_allowed", Bool(false)),
        ("alternate_error_pages.enabled", Bool(false)),
        // Usage statistics stay off (already the default of this build).
        ("user_experience_metrics.reporting_enabled", Bool(false)),
        ("url_keyed_anonymized_data_collection.enabled", Bool(false)),
        ("safebrowsing.scout_reporting_enabled", Bool(false)),
    ]
}
