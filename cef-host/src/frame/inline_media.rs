//! WebView2 owns only the content rectangle of a regular CEF Views tab.
//! CEF retains the tab, session, omnibox, layout, and cross-site back stack.
//! A blank history entry is usable only with its browser's in-memory record.
//! The address and any login state are never encoded into that entry.
mod engine;
use super::*;
use std::collections::VecDeque;
use std::rc::Rc;

const PREFIX: &str = "about:blank#naru-media-";
static SERIAL: AtomicU64 = AtomicU64::new(1);
fn next() -> u64 {
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    id: i32,
    generation: u64,
}

#[derive(Clone)]
struct Entry {
    marker: String,
    address: String,
    origin: String,
    netflix: bool,
}

fn netflix_host(u: &url::Url) -> bool {
    u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && matches!(u.host_str(), Some("www.netflix.com" | "netflix.com"))
}

fn netflix_entry(raw: &str) -> Option<String> {
    let mut u = url::Url::parse(raw).ok()?;
    if !netflix_host(&u) || !crate::media_window::allows(raw) {
        return None;
    }
    // A fresh navigation must not replay sign-in links, POST bodies or tokens
    // from CEF. Once in this tab, Netflix handles its own redirects normally.
    let parts: Vec<String> = u
        .path()
        .trim_matches('/')
        .split('/')
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut path: Vec<&str> = parts.iter().map(String::as_str).collect();
    let locale = |v: &str| {
        let letters = |x: &str| x.len() == 2 && x.bytes().all(|b| b.is_ascii_alphabetic());
        letters(v)
            || v.split_once('-')
                .is_some_and(|(a, b)| letters(a) && letters(b))
    };
    if path.first().is_some_and(|v| locale(v)) {
        path.remove(0);
    }
    let numeric = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    let keep_search_query = path.as_slice() == ["search"];
    match path.as_slice() {
        [] | [""] | ["browse"] | ["login"] | ["latest"] | ["search"] | ["kids"]
        | ["tvshows"] | ["movies"] | ["profiles"] | ["switchprofile"] | ["profilesgate"] => {}
        ["watch" | "title", id] if numeric(id) => {}
        ["browse", "genre", id] if numeric(id) => {}
        ["browse", "m", "genre", id] if numeric(id) => {}
        ["browse", "my-list" | "original-audio" | "audio" | "subtitles"] => {}
        ["profiles", "manage"] => {}
        _ => return None,
    }
    u.set_fragment(None);
    if !keep_search_query {
        u.set_query(None);
    }
    Some(u.to_string())
}

impl Entry {
    fn new(address: String) -> Option<Self> {
        if !crate::media_window::allows(&address) {
            return None;
        }
        let u = url::Url::parse(&address).ok()?;
        Some(Self {
            marker: format!("{PREFIX}{}", next()),
            address,
            origin: u.origin().ascii_serialization(),
            netflix: netflix_host(&u),
        })
    }

    fn permits(&self, raw: &str) -> bool {
        crate::media_window::allows(raw)
            && url::Url::parse(raw).is_ok_and(|u| {
                if self.netflix {
                    netflix_host(&u)
                } else {
                    self.origin == u.origin().ascii_serialization()
                }
            })
    }
}

struct Active {
    key: Key,
    window: i32,
    entry: Entry,
    surface: Option<Rc<engine::Surface>>,
    starting: bool,
    loading: bool,
    fullscreen: bool,
    window_fullscreen_owned: bool,
    refresh_pending: bool,
}
#[derive(Default)]
struct State {
    live: HashMap<i32, Active>,
    history: HashMap<i32, VecDeque<Entry>>,
    pending: HashMap<i32, u64>,
    fallback: HashSet<i32>,
}
thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static LAYOUT_PENDING: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn active(id: i32) -> bool {
    STATE.with(|s| s.borrow().live.contains_key(&id))
}

fn valid(k: Key) -> bool {
    STATE.with(|s| s.borrow().live.get(&k.id).is_some_and(|a| a.key == k))
}

fn with_current<T>(k: Key, update: impl FnOnce(&mut Active) -> T) -> Option<T> {
    STATE.with(|s| {
        s.borrow_mut()
            .live
            .get_mut(&k.id)
            .filter(|a| a.key == k)
            .map(update)
    })
}

fn controller(id: i32) -> Option<Rc<engine::Surface>> {
    STATE.with(|s| s.borrow().live.get(&id)?.surface.clone())
}

fn normal<T>(id: i32, f: impl FnOnce(&FrameWindow, &FrameTab) -> T) -> Option<T> {
    let (wid, index, _) = normal_content_tab_owner(id)?;
    WINDOWS.with(|w| {
        let map = w.try_borrow().ok()?;
        let fw = map.get(&wid)?;
        let tab = fw.tabs.get(index)?;
        if tab.sleeping || tab.agent_marker.is_some() || tab.agent_popup_opener.is_some() {
            return None;
        }
        Some(f(fw, tab))
    })
}

fn eligible(b: &Browser) -> bool {
    let id = b.identifier();
    !crate::rt_engine::controlled_for_navigation(id)
        && !tabs::is_off_the_record(b)
        && normal(id, |fw, tab| fw.reader_tab_id != Some(tab.id)).unwrap_or(false)
}

/// Called after the agent policy and only for top-level GET requests.
pub(crate) fn intercept(browser: &Browser, raw: &str) -> bool {
    let id = browser.identifier();
    if !raw.starts_with("https://") || STATE.with(|s| s.borrow().fallback.contains(&id)) {
        return false;
    }
    let Some(address) = netflix_entry(raw) else {
        return false;
    };
    if !eligible(browser) {
        return false;
    }
    queue(id, address)
}

fn queue(id: i32, address: String) -> bool {
    let Some(entry) = Entry::new(address) else {
        return false;
    };
    let token = next();
    STATE.with(|s| s.borrow_mut().pending.insert(id, token));
    ui_thread::post(move || {
        if !STATE.with(|s| {
            let mut state = s.borrow_mut();
            if state.pending.get(&id) != Some(&token) {
                return false;
            }
            state.pending.remove(&id);
            true
        }) {
            return;
        }
        let Some(b) = tabs::browser(id).filter(eligible) else {
            return;
        };
        let Some(frame) = b.main_frame() else { return };
        let marker = CefString::from(entry.marker.as_str());
        STATE.with(|s| {
            let mut state = s.borrow_mut();
            let records = state.history.entry(id).or_default();
            if records.len() >= 32 {
                records.pop_front();
            }
            records.push_back(entry);
        });
        frame.load_url(Some(&marker));
    })
}

/// A separate, explicit command for other media sites. The caller supplies
/// no URL. The current live document, the selected tab and its owner must agree.
pub(super) fn request_for_active(wid: i32, tid: i32) {
    let selection = WINDOWS.with(|w| {
        let map = w.try_borrow().ok()?;
        let fw = map.get(&wid)?;
        if fw.active_tab_id != Some(tid) || fw.reader_tab_id.is_some() {
            return None;
        }
        let tab = fw.tabs.iter().find(|t| t.id == tid)?;
        Some((tab.browser()?, tab.url.clone()))
    });
    let Some((browser, address)) = selection else {
        return;
    };
    if !eligible(&browser) || active(browser.identifier()) {
        return;
    }
    let Some(frame) = browser.main_frame() else {
        return;
    };
    if CefString::from(&frame.url()).to_string() != address {
        return;
    }
    let id = browser.identifier();
    STATE.with(|s| s.borrow_mut().fallback.remove(&id));
    queue(id, netflix_entry(&address).unwrap_or(address));
}

pub(super) fn on_address(id: i32, address: &str) -> bool {
    let entry = STATE.with(|s| {
        s.borrow()
            .history
            .get(&id)?
            .iter()
            .find(|e| e.marker == address)
            .cloned()
    });
    if STATE.with(|s| {
        s.borrow()
            .live
            .get(&id)
            .is_some_and(|a| a.entry.marker == address)
    }) {
        return true;
    }
    detach(id);
    let Some(entry) = entry else {
        // Also catch SPA pushState transitions (e.g. /ProfilesGate -> /watch/<id>)
        // that update the browser address without triggering on_before_browse.
        if let Some(canonical) = netflix_entry(address) {
            let should_queue = !STATE.with(|s| {
                let st = s.borrow();
                st.fallback.contains(&id) || st.pending.contains_key(&id)
            }) && tabs::browser(id).is_some_and(|b| eligible(&b));
            if should_queue {
                queue(id, canonical);
            }
        }
        return false;
    };
    let Some(browser) = tabs::browser(id).filter(eligible) else {
        return false;
    };
    let Some(window) = normal(id, |fw, _| fw.window_id) else {
        return false;
    };
    let key = Key {
        id,
        generation: next(),
    };
    STATE.with(|s| {
        s.borrow_mut().live.insert(
            id,
            Active {
                key,
                window,
                entry: entry.clone(),
                surface: None,
                starting: false,
                loading: true,
                fullscreen: false,
                window_fullscreen_owned: false,
                refresh_pending: false,
            },
        )
    });
    apply_tab_address(id, &entry.address);
    apply_tab_title(
        id,
        if entry.netflix {
            "넷플릭스"
        } else {
            "영상 모드"
        },
    );
    apply_tab_loading(
        id,
        true,
        browser.can_go_back() != 0,
        browser.can_go_forward() != 0,
    );
    // Restored and background tabs do not need a controller until first shown.
    schedule_layout();
    true
}

fn fail(key: Key) {
    ui_thread::post(move || {
        let Some(url) = with_current(key, |a| a.entry.address.clone()) else {
            return;
        };
        detach(key.id);
        STATE.with(|s| s.borrow_mut().fallback.insert(key.id));
        config::host_log("media: inline runtime unavailable; restoring CEF document");
        if let Some(frame) = tabs::browser(key.id).and_then(|b| b.main_frame()) {
            frame.load_url(Some(&CefString::from(url.as_str())));
        }
    });
}

fn ready(k: Key, surface: Rc<engine::Surface>) {
    if with_current(k, |a| a.surface = Some(surface)).is_none() {
        return;
    }
    config::host_log("media: inline controller ready");
    schedule_layout();
    schedule_refresh(k.id);
}

pub(super) fn schedule_layout() {
    if !STATE.with(|s| s.borrow().live.is_empty()) && !LAYOUT_PENDING.with(|c| c.replace(true)) {
        ui_thread::post(|| {
            LAYOUT_PENDING.with(|c| c.set(false));
            relayout_all();
        });
    }
}

pub(super) fn relayout_all() {
    let surfaces: Vec<_> = STATE.with(|s| {
        s.borrow()
            .live
            .values()
            .filter(|a| !a.starting || a.surface.is_some())
            .map(|a| (a.key, a.surface.clone(), a.fullscreen))
            .collect()
    });
    for (key, surface, fullscreen) in surfaces {
        let placement = normal(key.id, |fw, t| {
            let selected = Some(t.id) == fw.active_tab_id && fw.reader_tab_id != Some(t.id);
            let visible = selected || fw.split_tab_id == Some(t.id);
            let deck = if t.in_split_deck {
                &fw.split_deck
            } else {
                &fw.content_deck
            };
            let deck_screen = deck.bounds_in_screen();
            let win_client = fw.window.client_area_bounds_in_screen();
            let left = deck_screen.x - win_client.x;
            let top = deck_screen.y - win_client.y;
            let area = (visible
                && deck_screen.width > 0
                && deck_screen.height > 0
                && win_client.width > 0
                && win_client.height > 0)
                .then_some((
                    left,
                    top,
                    deck_screen.width,
                    deck_screen.height,
                    fw.display_scale_milli,
                    selected && fullscreen,
                ));
            (area, t.muted, fw.window.window_handle().0 as isize)
        })
        .unwrap_or((None, true, 0));
        if let Some(surface) = surface {
            surface.position(placement.0, placement.1);
        } else if placement.0.is_some() && placement.2 != 0 {
            let parent = placement.2;
            let Some(entry) = with_current(key, |a| {
                a.starting = true;
                a.entry.clone()
            }) else {
                continue;
            };
            ui_thread::post(move || {
                if !valid(key) {
                    return;
                }
                let shown = normal(key.id, |fw, tab| {
                    fw.window.window_handle().0 as isize == parent
                        && (Some(tab.id) == fw.active_tab_id || Some(tab.id) == fw.split_tab_id)
                });
                if shown != Some(true) {
                    with_current(key, |a| a.starting = false);
                    return;
                }
                if let Err(err) = engine::start(key, parent, entry) {
                    config::host_log(&format!("media: inline start failed: {err}"));
                    fail(key);
                }
            });
        }
    }
}

pub(super) fn focus(id: i32) -> bool {
    if let Some(surface) = controller(id) {
        surface.focus();
        return true;
    }
    false
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    Back,
    Forward,
    Reload,
}

pub(super) fn command(id: i32, cmd: Command) -> bool {
    controller(id).is_some_and(|surface| surface.command(cmd))
}

fn queue_key(k: Key, command: i32) {
    ui_thread::post(move || {
        if !valid(k) {
            return;
        }
        if let Some(wid) = normal(k.id, |fw, tab| {
            (fw.active_tab_id == Some(tab.id)).then_some(fw.window_id)
        })
        .flatten()
        {
            execute_accelerator(wid, command);
        }
    });
}

fn page_event(k: Key, loading: Option<bool>) {
    if with_current(k, |a| {
        if let Some(loading) = loading {
            a.loading = loading;
        }
    })
    .is_some()
    {
        schedule_refresh(k.id);
    }
}

pub(super) fn schedule_refresh(id: i32) {
    let key = STATE.with(|s| {
        let mut st = s.borrow_mut();
        let a = st.live.get_mut(&id)?;
        if a.refresh_pending || a.surface.is_none() {
            return None;
        }
        a.refresh_pending = true;
        Some(a.key)
    });
    let Some(k) = key else {
        return;
    };
    ui_thread::post(move || {
        let Some((loading, entry)) = with_current(k, |a| {
            a.refresh_pending = false;
            (a.loading, a.entry.clone())
        }) else {
            return;
        };
        let Some(surface) = controller(k.id) else {
            return;
        };
        let Some(info) = surface.read() else {
            return;
        };
        if !entry.permits(&info.address) || !valid(k) {
            return;
        }
        let Some(browser) = tabs::browser(k.id) else {
            return;
        };
        let address = if entry.netflix {
            let Ok(mut url) = url::Url::parse(&info.address) else {
                return;
            };
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        } else {
            info.address
        };
        if address != entry.address {
            STATE.with(|s| {
                let mut state = s.borrow_mut();
                if let Some(a) = state.live.get_mut(&k.id) {
                    a.entry.address = address.clone();
                }
                if let Some(record) = state
                    .history
                    .get_mut(&k.id)
                    .and_then(|h| h.iter_mut().find(|r| r.marker == entry.marker))
                {
                    record.address = address.clone();
                }
            });
            apply_tab_address(k.id, &address);
        }
        if !info.title.is_empty() {
            apply_tab_title(k.id, &info.title);
        }
        apply_tab_loading(
            k.id,
            loading,
            info.back || browser.can_go_back() != 0,
            info.forward || browser.can_go_forward() != 0,
        );
        let prev_fullscreen =
            with_current(k, |a| std::mem::replace(&mut a.fullscreen, info.fullscreen));
        if prev_fullscreen != Some(info.fullscreen) {
            let toggle_window = if info.fullscreen {
                normal(k.id, |fw, tab| {
                    (fw.active_tab_id == Some(tab.id) && fw.window.is_fullscreen() == 0)
                        .then(|| fw.window.clone())
                })
                .flatten()
                .map(|w| (w, true))
            } else {
                let owned =
                    with_current(k, |a| std::mem::replace(&mut a.window_fullscreen_owned, false))
                        .unwrap_or(false);
                if owned {
                    WINDOWS
                        .with(|w| {
                            let map = w.try_borrow().ok()?;
                            let wid = with_current(k, |a| a.window)?;
                            let fw = map.get(&wid)?;
                            (fw.window.is_fullscreen() != 0).then(|| fw.window.clone())
                        })
                        .map(|w| (w, false))
                } else {
                    None
                }
            };
            if let Some((win, enter)) = toggle_window {
                if enter {
                    with_current(k, |a| a.window_fullscreen_owned = true);
                }
                win.set_fullscreen(i32::from(enter));
            }
            schedule_layout();
        }
        WINDOWS.with(|w| {
            let Ok(mut map) = w.try_borrow_mut() else {
                return;
            };
            for fw in map.values_mut() {
                if let Some(t) = fw.tabs.iter_mut().find(|t| t.browser_id == Some(k.id)) {
                    if t.audible != info.audible {
                        t.audible = info.audible;
                        publish_window_snapshot(fw);
                    }
                    break;
                }
            }
        });
    });
}

fn detach(id: i32) {
    let old = STATE.with(|s| s.borrow_mut().live.remove(&id));
    if let Some(active) = old {
        config::host_log("media: inline controller detached");
        if active.window_fullscreen_owned {
            let win = WINDOWS.with(|w| {
                w.try_borrow()
                    .ok()
                    .and_then(|map| map.get(&active.window).map(|fw| fw.window.clone()))
            });
            if let Some(win) = win {
                if win.is_fullscreen() != 0 {
                    win.set_fullscreen(0);
                }
            }
        }
    }
}

pub(super) fn close(id: i32) {
    detach(id);
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        state.pending.remove(&id);
        state.history.remove(&id);
        state.fallback.remove(&id);
    });
}

pub(super) fn close_window(window_id: i32) {
    let ids: Vec<_> = STATE.with(|s| {
        s.borrow()
            .live
            .values()
            .filter(|a| a.window == window_id)
            .map(|a| a.key.id)
            .collect()
    });
    for id in ids {
        close(id);
    }
}

pub(crate) fn shutdown() {
    let state = STATE.with(|s| s.take());
    drop(state);
    engine::shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_media_netflix_entry_only_accepts_public_player_and_browse_addresses() {
        for url in [
            "https://www.netflix.com/",
            "https://netflix.com/kr",
            "https://www.netflix.com/kr-en/login",
            "https://www.netflix.com/browse",
            "https://www.netflix.com/title/123",
            "https://netflix.com/browse/genre/12",
            "https://www.netflix.com/browse/original-audio",
            "https://www.netflix.com/browse/audio",
            "https://www.netflix.com/browse/subtitles",
            "https://www.netflix.com/browse/m/genre/34399",
            "https://www.netflix.com/kr/tvshows",
            "https://www.netflix.com/kr/movies",
            "https://www.netflix.com/SwitchProfile",
            "https://www.netflix.com/ProfilesGate",
            "https://www.netflix.com/profiles/manage",
            "https://www.netflix.com/kr/search?q=squid",
        ] {
            assert!(netflix_entry(url).is_some(), "{url}");
        }
        assert_eq!(
            netflix_entry("https://www.netflix.com/kr/search?q=squid#top").as_deref(),
            Some("https://www.netflix.com/kr/search?q=squid")
        );
        assert_eq!(
            netflix_entry("https://www.netflix.com/watch/123?trackId=42#abc").as_deref(),
            Some("https://www.netflix.com/watch/123")
        );
        for url in [
            "http://www.netflix.com/watch/123",
            "https://www.netflix.com.evil.test/watch/123",
            "https://www.netflix.com@elsewhere.example/watch/1",
            "https://netflix.com:4433/watch/1",
            "https://example.com/?url=https://netflix.com/watch/123",
            "https://netflix.com/watch/not-a-title",
            "https://www.netflix.com/account",
            "https://www.netflix.com/loginhelp",
            "https://www.netflix.com/oauth/callback",
        ] {
            assert_eq!(netflix_entry(url), None, "{url}");
        }
    }

    #[test]
    fn inline_media_history_is_opaque_and_manual_pages_stay_on_origin() {
        let page = Entry::new("https://video.example.org/watch?x=1".to_string()).unwrap();
        assert!(page.marker.starts_with(PREFIX) && !page.marker.contains("example"));
        assert!(page.permits("https://video.example.org/film"));
        assert!(!page.permits("https://other.example.org/film"));
        assert!(!page.permits("file:///tmp/demo.mp4"));
        let nf = Entry::new("https://netflix.com/".to_string()).unwrap();
        assert!(nf.permits("https://www.netflix.com/browse"));
        assert!(!nf.permits("https://other.netflix.com/browse"));
        assert!(!nf.permits("https://www.netflix.com.evil.test/watch/1"));
    }
}
