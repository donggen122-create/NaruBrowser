//! Native Rust zero-crate EasyList + Cosmetic CSS ad/tracker blocker (`Phase 3 P3-3`).
//!
//! Design & Security invariants:
//! - Pure Rust (`0` external crates added to `Cargo.toml`): inverted token/domain hash index,
//!   `||domain^` anchored domain suffix matching, `@@` exception rules, `$third-party` and
//!   resource-type filters, plus strictly sanitized cosmetic selectors (`##selector`).
//! - Never blocks internal Naru hosts (`naru-api.localhost`, `naru.localhost`), loopback
//!   (`localhost`, `127.0.0.1`, `[::1]`), or `chrome-extension://` / `chrome://` / `devtools://`.
//! - Cosmetic CSS selector sanitizer rejects `url(`, `@import`, `expression(`, `{`, `}`, `;`,
//!   `<`, `>`, `javascript:` so filter lists cannot inject arbitrary CSS rules or exfiltrate data.

use crate::channels::{is_bidi_or_format_char, resolve_and_verify_public_https_url, validate_public_https_url};
use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use reqwest::tls::Version as TlsVersion;
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const ADBLOCK_PREFS_FILE: &str = "adblock.json";
pub const ADBLOCK_LISTS_DIR: &str = "adblock_lists";
pub const MAX_CUSTOM_RULES: usize = 4096;
pub const MAX_RULE_LEN: usize = 512;
pub const MAX_PREFS_BYTES: usize = 512 * 1024;
pub const MAX_COSMETIC_SELECTORS_PER_PAGE: usize = 2048;
pub const MAX_SUBSCRIPTIONS: usize = 8;
pub const MAX_SUBSCRIPTION_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SUBSCRIPTION_RULES_PER_LIST: usize = 150_000;
pub const MAX_TOTAL_SUBSCRIPTION_RULES: usize = 400_000;
pub const MAX_COSMETIC_INJECT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Document,
    SubDocument,
    Script,
    Stylesheet,
    Image,
    Font,
    Media,
    Xhr,
    Ping,
    Object,
    WebSocket,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurrogateKind {
    NoopJs,
    NoopCss,
    NoopTxt,
    NoopJson,
    NoopHtml,
    BlankGif,
    BlankPng,
    AdsByGoogle,
    GoogleTagServicesGpt,
    GoogleAnalytics,
}

impl SurrogateKind {
    /// Maps allowlisted uBO / Adblock `$redirect=` token names to static local surrogate kinds.
    pub fn from_redirect_token(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        let without_abp = lower.strip_prefix("abp-resource:").unwrap_or(lower.as_str());
        let name = without_abp.split(':').next().unwrap_or(without_abp).trim();
        match name {
            "noopjs" | "noop.js" | "blank-js" => Some(Self::NoopJs),
            "noopcss" | "noop.css" | "blank-css" => Some(Self::NoopCss),
            "nooptxt" | "noop.txt" | "nooptext" | "blank-text" | "empty" => Some(Self::NoopTxt),
            "noopjson" | "noop.json" | "blank-json" => Some(Self::NoopJson),
            "noophtml" | "noop.html" | "blank-html" | "noopframe" => Some(Self::NoopHtml),
            "1x1.gif" | "1x1-transparent.gif" => Some(Self::BlankGif),
            "2x2.png" | "2x2-transparent.png" | "3x2.png" | "3x2-transparent.png" | "32x32.png"
            | "32x32-transparent.png" => Some(Self::BlankPng),
            "googlesyndication_adsbygoogle.js" | "adsbygoogle.js" => Some(Self::AdsByGoogle),
            "googletagservices_gpt.js" | "gpt.js" => Some(Self::GoogleTagServicesGpt),
            "google-analytics_analytics.js" | "google-analytics_ga.js" | "googletagmanager_gtm.js" => {
                Some(Self::GoogleAnalytics)
            }
            _ => None,
        }
    }

    /// Returns static `(mime_type, body)` bytes for a safe local 200 OK surrogate response.
    pub fn payload(self) -> (&'static str, &'static [u8]) {
        match self {
            Self::NoopJs => ("application/javascript; charset=utf-8", b"/* naru-adblock noop */\n"),
            Self::NoopCss => ("text/css; charset=utf-8", b"/* naru-adblock noop */\n"),
            Self::NoopTxt => ("text/plain; charset=utf-8", b""),
            Self::NoopJson => ("application/json; charset=utf-8", b"{}"),
            Self::NoopHtml => (
                "text/html; charset=utf-8",
                b"<!doctype html><html><head></head><body></body></html>",
            ),
            Self::BlankGif => (
                "image/gif",
                &[
                    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00,
                    0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00,
                    0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02,
                    0x44, 0x01, 0x00, 0x3b,
                ],
            ),
            Self::BlankPng => (
                "image/png",
                &[
                    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49,
                    0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06,
                    0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44,
                    0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d,
                    0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42,
                    0x60, 0x82,
                ],
            ),
            Self::AdsByGoogle => (
                "application/javascript; charset=utf-8",
                b"(() => { try { const noop = () => 0; const q = Array.isArray(window.adsbygoogle) ? window.adsbygoogle : []; q.loaded = true; q.push = noop; window.adsbygoogle = q; } catch (_) {} })();\n",
            ),
            Self::GoogleTagServicesGpt => (
                "application/javascript; charset=utf-8",
                b"(() => { try { const noop = () => {}; const chain = new Proxy(noop, { get: (_, k) => k === 'then' ? undefined : chain, apply: () => chain }); const g = window.googletag && typeof window.googletag === 'object' ? window.googletag : {}; const prevCmd = Array.isArray(g.cmd) ? g.cmd : []; g.apiReady = true; g.pubadsReady = true; g.cmd = { push: (fn) => { try { if (typeof fn === 'function') fn(); } catch (_) {} return 0; } }; for (const m of ['pubads','companionAds','content','defineSlot','defineOutOfPageSlot','destroySlots','display','enableServices','sizeMapping','setAdIframeTitle']) { if (typeof g[m] !== 'function') g[m] = () => chain; } window.googletag = g; for (const fn of prevCmd) { try { if (typeof fn === 'function') fn(); } catch (_) {} } } catch (_) {} })();\n",
            ),
            Self::GoogleAnalytics => (
                "application/javascript; charset=utf-8",
                b"(() => { try { const noop = () => {}; const gaName = typeof window.GoogleAnalyticsObject === 'string' && window.GoogleAnalyticsObject ? window.GoogleAnalyticsObject : 'ga'; const gaFn = function () { const last = arguments[arguments.length - 1]; if (typeof last === 'function') { try { last(); } catch (_) {} } }; gaFn.q = []; gaFn.l = Date.now(); gaFn.getAll = () => []; gaFn.getByName = () => ({ get: noop, set: noop, send: noop }); gaFn.create = noop; window[gaName] = window[gaName] || gaFn; window.dataLayer = Array.isArray(window.dataLayer) ? window.dataLayer : []; } catch (_) {} })();\n",
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterVerdict {
    Allow,
    AllowByException { rule: String },
    Block { rule: String, surrogate: Option<SurrogateKind> },
}

#[derive(Debug, Clone)]
struct CompiledRule {
    raw: Box<str>,
    extras: Option<Box<RuleExtras>>,
    pattern_start: u16,
    pattern_end: u16,
    domain_anchored: bool,
    start_anchor: bool,
    match_case: bool,
    important: bool,
    surrogate: Option<SurrogateKind>,
    third_party_only: Option<bool>,
    allowed_kinds: u16,
    denied_kinds: u16,
}

// Most domain rules only need the raw string and two offsets. Keep the
// optional strings and slices off the hot path for those rules.
#[derive(Debug, Clone)]
struct RuleExtras {
    normalized_pattern: Option<Box<str>>,
    restrict_domains: Box<[String]>,
    exclude_domains: Box<[String]>,
}

impl CompiledRule {
    fn literal_pattern(&self) -> &str {
        self.extras.as_ref().and_then(|e| e.normalized_pattern.as_deref()).unwrap_or_else(|| {
            &self.raw[usize::from(self.pattern_start)..usize::from(self.pattern_end)]
        })
    }

    fn permits_initiator(&self, host: Option<&str>) -> bool {
        let Some(extra) = self.extras.as_ref() else { return true };
        let Some(host) = host else { return extra.restrict_domains.is_empty() };
        !extra.exclude_domains.iter().any(|d| host_matches_domain(host, d))
            && (extra.restrict_domains.is_empty()
                || extra.restrict_domains.iter().any(|d| host_matches_domain(host, d)))
    }

    // A cancellation key is needed only when the same rule category contains a badfilter directive.
    fn badfilter_key(&self) -> String {
        let is_exception = self.raw.starts_with("@@");
        let pattern_end = usize::from(self.pattern_end);
        let pattern_part = &self.raw[usize::from(is_exception) * 2..pattern_end];
        let options_part = self.raw[pattern_end..].strip_prefix('$');
        build_badfilter_key(is_exception, pattern_part, options_part)
    }
}

struct ParsedCompiled {
    rule: CompiledRule,
    domain_anchor: Option<Box<str>>,
    index_token: Option<Box<str>>,
}

enum ParsedNetworkEntry {
    Block(ParsedCompiled),
    Exception(ParsedCompiled),
    BadFilter { is_exception: bool, key: String },
    DocumentException(ParsedCompiled),
    ElemHideException(ParsedCompiled),
    GenericHideException(ParsedCompiled),
}

#[derive(Debug, Clone, Default)]
struct RuleBucket {
    domain_map: HashMap<Box<str>, Vec<u32>>,
    token_map: HashMap<Box<str>, Vec<u32>>,
    fallback: Vec<u32>,
    rules: Vec<CompiledRule>,
}

impl RuleBucket {
    fn insert(&mut self, parsed: ParsedCompiled) {
        let Ok(id) = u32::try_from(self.rules.len()) else {
            return;
        };
        if let Some(dom) = parsed.domain_anchor {
            self.domain_map.entry(dom).or_default().push(id);
        } else if let Some(tok) = parsed.index_token {
            self.token_map.entry(tok).or_default().push(id);
        } else {
            self.fallback.push(id);
        }
        self.rules.push(parsed.rule);
    }

    fn shrink_to_fit(&mut self) {
        self.rules.shrink_to_fit();
        self.fallback.shrink_to_fit();
        self.domain_map.shrink_to_fit();
        for ids in self.domain_map.values_mut() {
            ids.shrink_to_fit();
        }
        self.token_map.shrink_to_fit();
        for ids in self.token_map.values_mut() {
            ids.shrink_to_fit();
        }
    }

    fn find_match(
        &self,
        url_trimmed: &str,
        url_lower: &str,
        req_host: &str,
        initiator_host: Option<&str>,
        kind: ResourceKind,
        prefer_surrogate: bool,
    ) -> Option<&CompiledRule> {
        let candidates = RuleSetIndex::collect_candidates(
            &self.domain_map,
            &self.token_map,
            &self.fallback,
            url_lower,
            req_host,
        );
        let mut best: Option<&CompiledRule> = None;
        for id in candidates {
            let Some(rule) = self.rules.get(id as usize) else {
                continue;
            };
            if let Some(prev) = best {
                if (!prefer_surrogate || prev.surrogate.is_some()) && rule.surrogate.is_none() {
                    continue;
                }
            }
            if RuleSetIndex::matches_rule(rule, url_trimmed, url_lower, req_host, initiator_host, kind) {
                if !prefer_surrogate || rule.surrogate.is_some() {
                    return Some(rule);
                }
                if best.is_none() {
                    best = Some(rule);
                }
            }
        }
        best
    }

    fn matches_page_url(&self, page_url_trimmed: &str, page_url_lower: &str, page_host: &str) -> bool {
        let candidates = RuleSetIndex::collect_candidates(
            &self.domain_map,
            &self.token_map,
            &self.fallback,
            page_url_lower,
            page_host,
        );
        for id in candidates {
            if let Some(rule) = self.rules.get(id as usize) {
                if RuleSetIndex::matches_page_exception_rule(
                    rule,
                    page_url_trimmed,
                    page_url_lower,
                    page_host,
                ) {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, Default)]
struct RuleSetIndex {
    block: RuleBucket,
    important_block: RuleBucket,
    exception: RuleBucket,
    important_exception: RuleBucket,
    document_exceptions: RuleBucket,
    elemhide_exceptions: RuleBucket,
    generichide_exceptions: RuleBucket,
    global_cosmetic: Vec<String>,
    domain_cosmetic: HashMap<String, Vec<String>>,
    domain_cosmetic_exceptions: HashMap<String, Vec<String>>,
}

/// Built-in comprehensive privacy/tracker/ad filter baseline (offline, deterministic, zero external fetches).
/// Covers major global + Korean ad networks, tracking beacons, SDK surrogates, YouTube ads, and common ad containers.
pub const BUILTIN_EASYLIST_BASELINE: &str = "\
! === Global Ad Networks & Safe Script Surrogates ===
||doubleclick.net^
||ad.doubleclick.net^
||googleads.g.doubleclick.net^
||pubads.g.doubleclick.net^
||securepubads.g.doubleclick.net^
||stats.g.doubleclick.net^
||cm.g.doubleclick.net^
||static.doubleclick.net^
||googlesyndication.com^
||pagead2.googlesyndication.com^
||tpc.googlesyndication.com^
||googleadservices.com^
||adservice.google.com^
||adservice.google.co.kr^
||2mdn.net^
||s0.2mdn.net^
||pagead2.googlesyndication.com/pagead/js/adsbygoogle.js$script,redirect=googlesyndication_adsbygoogle.js
/pagead/js/adsbygoogle.js$script,redirect=googlesyndication_adsbygoogle.js
||securepubads.g.doubleclick.net/tag/js/gpt.js$script,redirect=googletagservices_gpt.js
||googletagservices.com/tag/js/gpt.js$script,redirect=googletagservices_gpt.js
||imasdk.googleapis.com/js/sdkloader/ima3.js$script,redirect=noopjs
||google-analytics.com^$third-party
||www.google-analytics.com/analytics.js$script,third-party,redirect=google-analytics_analytics.js
||ssl.google-analytics.com/ga.js$script,third-party,redirect=google-analytics_analytics.js
||googletagmanager.com/gtag/js$script,third-party,redirect=noopjs
||googletagmanager.com/gtm.js$script,third-party,redirect=noopjs
||googletagmanager.com^$script,third-party
||ads.pubmatic.com^
||hbopenbid.pubmatic.com^
||adnxs.com^$third-party
||ib.adnxs.com^
||criteo.com^$third-party
||criteo.net^$third-party
||static.criteo.net/js/ld/publishertag.js$script,third-party,redirect=noopjs
||taboola.com^$third-party
||cdn.taboola.com/libtrc/$script,third-party,redirect=noopjs
||outbrain.com^$third-party
||widgets.outbrain.com/outbrain.js$script,third-party,redirect=noopjs
||scorecardresearch.com^
||sb.scorecardresearch.com^
||hotjar.com^$third-party
||static.hotjar.com^$third-party
||clarity.ms^$third-party
||fullstory.com^$third-party
||mixpanel.com^$third-party
||cdn.mxpnl.com^$third-party
||amplitude.com^$third-party
||cdn.amplitude.com^$third-party
||segment.io^$third-party
||cdn.segment.com^$third-party
||api.segment.io^$third-party
||connect.facebook.net/signals/$script,third-party
||connect.facebook.net/en_US/fbevents.js$script,third-party,redirect=noopjs
||an.facebook.com^$third-party
||amazon-adsystem.com^$third-party
||aax.amazon-adsystem.com^
||c.amazon-adsystem.com^
||rubiconproject.com^$third-party
||openx.net^$third-party
||casalemedia.com^$third-party
||js-sec.indexww.com^$third-party
||indexww.com^$third-party
||media.net^$third-party
||contextual.media.net^
||3lift.com^$third-party
||tlx.3lift.com^
||sharethrough.com^$third-party
||smartadserver.com^$third-party
||adform.net^$third-party
||teads.tv^$third-party
||a.teads.tv^
||mgid.com^$third-party
||jsc.mgid.com^
||revcontent.com^$third-party
||trends.revcontent.com^
||bidswitch.net^$third-party
||lijit.com^$third-party
||sovrn.com^$third-party
||demdex.net^$third-party
||omtrdc.net^$third-party
||adroll.com^$third-party
||quantserve.com^$third-party
||moatads.com^$third-party
||adsafeprotected.com^$third-party
||doubleverify.com^$third-party
||gumgum.com^$third-party
||mediavine.com^$third-party
||scripts.mediavine.com^$third-party,redirect=noopjs
||adthrive.com^$third-party
||ads.adthrive.com^$third-party,redirect=noopjs
||ezoic.net^$third-party
||popads.net^$third-party
||popcash.net^$third-party
||propellerads.com^$third-party
||exoclick.com^$third-party
||adsterra.com^$third-party
||bat.bing.com^$third-party
||analytics.tiktok.com^$third-party
||ads-twitter.com^$third-party
||static.ads-twitter.com^$third-party
||px.ads.linkedin.com^$third-party
||snap.licdn.com^$third-party
||sc-static.net/scevent.min.js$script,third-party,redirect=noopjs
||ct.pinterest.com^$third-party
||onesignal.com^$third-party
/prebid.js$script,third-party,redirect=noopjs
/pbjs.js$script,third-party,redirect=noopjs
! === Korean Ad Networks & Portals ===
||siape.veta.naver.com^
||gfa.naver.com^
||glad.naver.com^
||adcr.naver.com^
||ad.naver.com^
||nv.veta.naver.com^
||nam.veta.naver.com^
||tvetamovie.pstatic.net^
||ssl.pstatic.net/tveta/
||ssl.pstatic.net/melona/libs/gfp-nac-module/
||adpost.naver.com^$third-party
||wcs.naver.net/wcslog.js$script,third-party,redirect=noopjs
||t1.daumcdn.net/kas/static/ba.min.js$script,redirect=noopjs
||t1.daumcdn.net/kas/
||t1.daumcdn.net/adfit/
||display.ad.daum.net^
||ad.daum.net^
||analytics.ad.daum.net^
||track.tiara.kakao.com^
||ads-partners.coupang.com^
||ads.coupang.com^
||ljc.coupang.com^
||mercury.coupang.com^
||api.dable.io^
||static.dable.io/dist/plugin.min.js$script,redirect=noopjs
||static.dable.io^$third-party
||mobon.net^$third-party
||mediacategory.com^$third-party
||realclick.co.kr^$third-party
||tenping.kr^$third-party
||widerplanet.com^$third-party
||targetinggates.com^$third-party
||acecounter.com^$third-party
||adop.cc^$third-party
||compass.adop.cc^
||adpies.com^$third-party
||cauly.co.kr^$third-party
||buzzvil.com^$third-party
||mezzo.co.kr^$third-party
||manplus.co.kr^$third-party
||adbay.co.kr^$third-party
||ad4989.co.kr^$third-party
||nsmartad.com^$third-party
||interworksmedia.co.kr^$third-party
||dawin.tv^$third-party
||ad.dcinside.com^
||addc.dcinside.com^
||ad.ruliweb.com^
||ad.ppomppu.co.kr^
||ad.fmkorea.com^
||ad.inven.co.kr^
||ad.clien.net^
||ad.nate.com^
||ad.chosun.com^
||ad.hani.co.kr^
||ad.joongang.co.kr^
||ad.donga.com^
||ad.mk.co.kr^
||ad.hankyung.com^
||ad.mt.co.kr^
! === YouTube Ad Endpoints ===
||youtube.com/youtubei/v1/ad_break^$xhr,redirect=noopjson
||m.youtube.com/youtubei/v1/ad_break^$xhr,redirect=noopjson
||music.youtube.com/youtubei/v1/ad_break^$xhr,redirect=noopjson
||youtube.com/api/stats/ads^$redirect=nooptxt
||youtube.com/api/stats/atr^$redirect=nooptxt
||youtube.com/pagead/^
||youtube.com/ptracking^$redirect=nooptxt
||youtube.com/get_midroll_info^$redirect=noopjson
! === Global & Korean Cosmetic Selectors ===
##.ad-banner
##.ad-container
##.sponsored-slot
##ins.adsbygoogle
##ins.kakao_ad_area
##.kakao_ad_area
##div[id^=\"google_ads_iframe_\"]
##div[id^=\"div-gpt-ad-\"]
##iframe[id^=\"google_ads_iframe_\"]
##iframe[src*=\"doubleclick.net\"]
##iframe[src*=\"googlesyndication.com\"]
##iframe[src*=\"adfit.kakao.com\"]
##iframe[src*=\"ads-partners.coupang.com\"]
##[data-ad-slot]
##[data-google-query-id]
##.dable-widget
##div[id^=\"dablewidget_\"]
##.taboola-container
##div[id^=\"taboola-\"]
##.OUTBRAIN
##.ob-widget
youtube.com##ytd-ad-slot-renderer
youtube.com##ytd-promoted-sparkles-web-renderer
youtube.com##ytd-promoted-video-renderer
youtube.com##ytd-display-ad-renderer
youtube.com##ytd-in-feed-ad-layout-renderer
youtube.com##ytd-banner-promo-renderer
youtube.com##ytd-action-companion-ad-renderer
youtube.com###player-ads
youtube.com###masthead-ad
youtube.com##.ytp-ad-overlay-container
youtube.com##.ytp-ad-text-overlay
youtube.com##.video-ads
naver.com###veta_top
naver.com###veta_branding
naver.com##.veta_bd
naver.com##.da_wrap
naver.com##.power_link
naver.com##.ad_section
naver.com##div[data-da-position]
daum.net##.box_ad
daum.net##.ad_box\n";

const ALL_RESOURCE_KINDS_MASK: u16 = 0x0FFF;

fn resource_bit(kind: ResourceKind) -> u16 {
    match kind {
        ResourceKind::Document => 1 << 0,
        ResourceKind::SubDocument => 1 << 1,
        ResourceKind::Script => 1 << 2,
        ResourceKind::Stylesheet => 1 << 3,
        ResourceKind::Image => 1 << 4,
        ResourceKind::Font => 1 << 5,
        ResourceKind::Media => 1 << 6,
        ResourceKind::Xhr => 1 << 7,
        ResourceKind::Other => 1 << 8,
        ResourceKind::Ping => 1 << 9,
        ResourceKind::Object => 1 << 10,
        ResourceKind::WebSocket => 1 << 11,
    }
}

#[inline]
fn host_matches_domain(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

fn next_temp_suffix() -> String {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
    format!("{}-{}", unix_ms(), TEMP_SEQ.fetch_add(1, Ordering::Relaxed))
}

fn is_loopback_or_internal_host(host: &str) -> bool {
    let bare = host
        .trim_end_matches('.')
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim_end_matches('.'));
    if bare.is_empty()
        || bare == "naru-api.localhost"
        || bare == "naru.localhost"
        || bare == "localhost"
        || bare.ends_with(".localhost")
    {
        return true;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified() || v4.is_link_local())
            }
        };
    }
    false
}

/// Returns true if a URL MUST NEVER be blocked by the adblocker (host API, loopback, extension UI, special schemes).
pub fn is_never_blocked_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("chrome-extension://")
        || lower.starts_with("chrome-untrusted://")
        || lower.starts_with("chrome://")
        || lower.starts_with("devtools://")
        || lower.starts_with("view-source:")
        || lower.starts_with("about:")
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("javascript:")
        || lower.starts_with("file:")
        || lower.starts_with("filesystem:")
    {
        return true;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return true;
        }
        let Some(h) = parsed.host_str() else {
            return true;
        };
        return is_loopback_or_internal_host(&h.to_ascii_lowercase());
    }
    let Some(host) = extract_url_host(&lower) else {
        return true;
    };
    is_loopback_or_internal_host(host)
}

/// Strict allowlist for web frames eligible for cosmetic CSS injection (`http://` / `https://` public/normal hosts only).
pub fn is_http_or_https_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    let scheme = parsed.scheme();
    (scheme == "http" || scheme == "https")
        && parsed.host_str().is_some()
        && !is_never_blocked_url(trimmed)
}

fn extract_url_host(url_lower: &str) -> Option<&str> {
    let after = url_lower.split_once("://")?.1;
    let auth = after.split(['/', '?', '#']).next()?;
    let host_port = auth.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(auth);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next()?.trim_start_matches('[')
    } else {
        host_port.split(':').next()?
    };
    let clean = host.trim_end_matches('.');
    (!clean.is_empty()).then_some(clean)
}

/// Public suffix approximation (eTLD+1) sufficient for same-site vs third-party detection.
fn registrable_site(host: &str) -> &str {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return host;
    }
    let last = parts[parts.len() - 1];
    let second = parts[parts.len() - 2];
    if last.len() == 2 && matches!(second, "co" | "or" | "ne" | "ac" | "go" | "kr" | "jp" | "uk") && parts.len() >= 3 {
        let start = parts[..parts.len() - 3].iter().map(|p| p.len() + 1).sum::<usize>();
        &host[start..]
    } else {
        let start = parts[..parts.len() - 2].iter().map(|p| p.len() + 1).sum::<usize>();
        &host[start..]
    }
}

fn is_high_frequency_index_token(tok: &str) -> bool {
    matches!(
        tok,
        "http" | "https" | "www" | "com" | "net" | "org" | "html" | "htm" | "php" | "asp"
            | "jsp" | "cdn" | "static" | "img" | "js" | "css"
    )
}

fn extract_delimited_index_token(pattern: &str) -> Option<String> {
    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    let mut best_non_stop: Option<String> = None;
    let mut best_any: Option<String> = None;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if i - start >= 3 {
                let left_ok = start > 0 && bytes[start - 1] != b'*';
                let right_ok = i < bytes.len() && bytes[i] != b'*';
                if left_ok && right_ok {
                    let tok = pattern[start..i].to_ascii_lowercase();
                    if best_any.as_ref().is_none_or(|b| tok.len() > b.len()) {
                        best_any = Some(tok.clone());
                    }
                    if !is_high_frequency_index_token(&tok)
                        && best_non_stop.as_ref().is_none_or(|b| tok.len() > b.len())
                    {
                        best_non_stop = Some(tok);
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    best_non_stop.or(best_any)
}

fn has_balanced_quotes_and_parens(s: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    for ch in s.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' => paren_depth += 1,
            ')' => {
                if paren_depth == 0 {
                    return false;
                }
                paren_depth -= 1;
            }
            '[' => bracket_depth += 1,
            ']' => {
                if bracket_depth == 0 {
                    return false;
                }
                bracket_depth -= 1;
            }
            _ => {}
        }
    }
    quote.is_none() && paren_depth == 0 && bracket_depth == 0
}

/// Validates and sanitizes an EasyList CSS cosmetic selector, preventing CSS/style injection.
pub fn sanitize_cosmetic_selector(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 240 {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || is_bidi_or_format_char(c)) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with(['+', '~', '>']) || trimmed.ends_with(['+', '~', '>']) {
        return None;
    }
    for forbidden in [
        "{",
        "}",
        ";",
        "<",
        "/*",
        "*/",
        "@",
        "url(",
        "@import",
        "expression(",
        "javascript:",
        "\\",
        "+js(",
        ":has-text(",
        ":style(",
        ":upward(",
        ":remove(",
        ":matches-",
        ":watch-attr(",
        ":nth-ancestor(",
        ":not-text(",
        ":-abp-",
        ":xpath(",
    ] {
        if lower.contains(forbidden) {
            return None;
        }
    }
    if !has_balanced_quotes_and_parens(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

fn build_badfilter_key(is_exception: bool, pattern_part: &str, options_part: Option<&str>) -> String {
    let mut norm_opts: Vec<String> = options_part
        .into_iter()
        .flat_map(|opts| opts.split(','))
        .map(str::trim)
        .filter(|opt| !opt.is_empty() && !opt.eq_ignore_ascii_case("badfilter"))
        .map(str::to_ascii_lowercase)
        .collect();
    norm_opts.sort_unstable();
    let prefix = if is_exception { "@@" } else { "" };
    if norm_opts.is_empty() {
        format!("{prefix}{}", pattern_part.to_ascii_lowercase())
    } else {
        format!(
            "{prefix}{}${}",
            pattern_part.to_ascii_lowercase(),
            norm_opts.join(",")
        )
    }
}

fn parse_network_rule(raw_line: &str) -> Option<ParsedNetworkEntry> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('!')
        || trimmed.starts_with('[')
        || trimmed.len() > MAX_RULE_LEN
    {
        return None;
    }
    let (is_exception, body) = if let Some(rest) = trimmed.strip_prefix("@@") {
        (true, rest)
    } else {
        (false, trimmed)
    };
    if body.is_empty() || body.contains("##") || body.contains("#@#") {
        return None;
    }

    let (pattern_part, options_part) = match body.rsplit_once('$') {
        Some((p, o)) if !p.is_empty() => (p, Some(o)),
        _ => (body, None),
    };
    // Skip regex literal rules (/.../) to guarantee linear-time matching.
    if pattern_part.starts_with('/') && pattern_part.ends_with('/') && pattern_part.len() >= 2 {
        return None;
    }

    let mut third_party_only = None;
    let mut match_case = false;
    let mut important = false;
    let mut is_badfilter = false;
    let mut is_document = false;
    let mut is_elemhide = false;
    let mut is_generichide = false;
    let mut surrogate = None;
    let mut allowed_kinds = 0u16;
    let mut denied_kinds = 0u16;
    let mut restrict_domains = Vec::new();
    let mut exclude_domains = Vec::new();

    if let Some(opts) = options_part {
        for raw_opt in opts.split(',') {
            let opt = raw_opt.trim().to_ascii_lowercase();
            if opt.is_empty() {
                continue;
            }
            match opt.as_str() {
                "third-party" | "3p" => third_party_only = Some(true),
                "~third-party" | "1p" | "first-party" => third_party_only = Some(false),
                "script" => allowed_kinds |= resource_bit(ResourceKind::Script),
                "~script" => denied_kinds |= resource_bit(ResourceKind::Script),
                "image" => allowed_kinds |= resource_bit(ResourceKind::Image),
                "~image" => denied_kinds |= resource_bit(ResourceKind::Image),
                "stylesheet" | "css" => allowed_kinds |= resource_bit(ResourceKind::Stylesheet),
                "~stylesheet" | "~css" => denied_kinds |= resource_bit(ResourceKind::Stylesheet),
                "subdocument" | "frame" => allowed_kinds |= resource_bit(ResourceKind::SubDocument),
                "~subdocument" | "~frame" => denied_kinds |= resource_bit(ResourceKind::SubDocument),
                "xmlhttprequest" | "xhr" | "fetch" => {
                    allowed_kinds |= resource_bit(ResourceKind::Xhr);
                }
                "~xmlhttprequest" | "~xhr" | "~fetch" => {
                    denied_kinds |= resource_bit(ResourceKind::Xhr);
                }
                "font" => allowed_kinds |= resource_bit(ResourceKind::Font),
                "~font" => denied_kinds |= resource_bit(ResourceKind::Font),
                "media" => allowed_kinds |= resource_bit(ResourceKind::Media),
                "~media" => denied_kinds |= resource_bit(ResourceKind::Media),
                "ping" | "beacon" => allowed_kinds |= resource_bit(ResourceKind::Ping),
                "~ping" | "~beacon" => denied_kinds |= resource_bit(ResourceKind::Ping),
                "object" => allowed_kinds |= resource_bit(ResourceKind::Object),
                "~object" => denied_kinds |= resource_bit(ResourceKind::Object),
                "websocket" => allowed_kinds |= resource_bit(ResourceKind::WebSocket),
                "~websocket" => denied_kinds |= resource_bit(ResourceKind::WebSocket),
                "other" => allowed_kinds |= resource_bit(ResourceKind::Other),
                "~other" => denied_kinds |= resource_bit(ResourceKind::Other),
                "all" => allowed_kinds |= ALL_RESOURCE_KINDS_MASK,
                "match-case" => match_case = true,
                "~match-case" => match_case = false,
                "important" => important = true,
                "badfilter" => is_badfilter = true,
                "empty" => {
                    if !is_exception {
                        surrogate = Some(SurrogateKind::NoopTxt);
                    }
                }
                "document" | "doc" => {
                    if !is_exception {
                        return None;
                    }
                    is_document = true;
                }
                "elemhide" | "ehide" => {
                    if !is_exception {
                        return None;
                    }
                    is_elemhide = true;
                }
                "generichide" | "ghide" => {
                    if !is_exception {
                        return None;
                    }
                    is_generichide = true;
                }
                _ if opt.starts_with("redirect=") => {
                    if !is_exception {
                        let target = &opt["redirect=".len()..];
                        if let Some(kind) = SurrogateKind::from_redirect_token(target) {
                            surrogate = Some(kind);
                        }
                    }
                }
                _ if opt.starts_with("domain=") || opt.starts_with("from=") => {
                    let list = opt
                        .strip_prefix("domain=")
                        .or_else(|| opt.strip_prefix("from="))
                        .unwrap_or("");
                    for d in list.split('|') {
                        let d = d.trim();
                        if let Some(ex) = d.strip_prefix('~') {
                            if !ex.is_empty() {
                                exclude_domains.push(ex.to_string());
                            }
                        } else if !d.is_empty() {
                            restrict_domains.push(d.to_string());
                        }
                    }
                }
                // Fail-closed: discard rules carrying unsupported modifiers ($popup, $csp, $removeparam, $redirect-rule, etc.)
                // rather than degrading into broad blocking rules.
                _ => return None,
            }
        }
    }

    if is_badfilter {
        return Some(ParsedNetworkEntry::BadFilter {
            is_exception,
            key: build_badfilter_key(is_exception, pattern_part, options_part),
        });
    }

    let (domain_anchor, start_anchor, literal) = if let Some(rest) = pattern_part.strip_prefix("||") {
        let host_end = rest.find(['^', '/', '?', ':']).unwrap_or(rest.len());
        let host = rest[..host_end].trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() || host.contains('*') {
            // Fail-closed: wildcard in the domain anchor would become broad substring matching.
            return None;
        }
        (Some(host.into_boxed_str()), true, &rest[host_end..])
    } else if let Some(rest) = pattern_part.strip_prefix('|') {
        (None, true, rest)
    } else {
        (None, false, pattern_part)
    };

    // The literal is a suffix of the bounded pattern. Reuse the original text unless it needs case folding.
    let pattern_end = usize::from(is_exception) * 2 + pattern_part.len();
    let pattern_start = pattern_end - literal.len();
    let normalized_pattern = (!match_case && literal.bytes().any(|b| b.is_ascii_uppercase()))
        .then(|| literal.to_ascii_lowercase().into_boxed_str());
    let index_token = if domain_anchor.is_none() {
        extract_delimited_index_token(normalized_pattern.as_deref().unwrap_or(literal))
            .map(String::into_boxed_str)
    } else {
        None
    };
    let extras = (normalized_pattern.is_some() || !restrict_domains.is_empty() || !exclude_domains.is_empty())
        .then(|| Box::new(RuleExtras {
            normalized_pattern,
            restrict_domains: restrict_domains.into_boxed_slice(),
            exclude_domains: exclude_domains.into_boxed_slice(),
        }));
    let parsed = ParsedCompiled {
        rule: CompiledRule {
            raw: trimmed.into(),
            extras,
            pattern_start: u16::try_from(pattern_start).ok()?,
            pattern_end: u16::try_from(pattern_end).ok()?,
            domain_anchored: domain_anchor.is_some(),
            start_anchor,
            match_case,
            important,
            surrogate,
            third_party_only,
            allowed_kinds,
            denied_kinds,
        },
        domain_anchor,
        index_token,
    };

    if is_document {
        Some(ParsedNetworkEntry::DocumentException(parsed))
    } else if is_elemhide {
        Some(ParsedNetworkEntry::ElemHideException(parsed))
    } else if is_generichide {
        Some(ParsedNetworkEntry::GenericHideException(parsed))
    } else if is_exception {
        Some(ParsedNetworkEntry::Exception(parsed))
    } else {
        Some(ParsedNetworkEntry::Block(parsed))
    }
}

impl RuleSetIndex {
    fn compile<'a>(lines: impl Iterator<Item = &'a str>) -> Self {
        let mut idx = Self::default();
        let max_total = MAX_TOTAL_SUBSCRIPTION_RULES + MAX_CUSTOM_RULES + 1024;
        let mut pending_blocks: Vec<ParsedCompiled> = Vec::new();
        let mut pending_exceptions: Vec<ParsedCompiled> = Vec::new();
        let mut badfilter_blocks: HashSet<String> = HashSet::new();
        let mut badfilter_exceptions: HashSet<String> = HashSet::new();

        for raw in lines.take(max_total) {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('[') {
                continue;
            }
            if trimmed.contains("#?#")
                || trimmed.contains("#@?#")
                || trimmed.contains("#$#")
                || trimmed.contains("#@$#")
                || trimmed.contains("#%#")
                || trimmed.contains("#@%#")
            {
                continue;
            }
            if let Some((domains_part, sel_part)) = trimmed.split_once("#@#") {
                if let Some(selector) = sanitize_cosmetic_selector(sel_part) {
                    for d in domains_part.split(',').map(str::trim).filter(|d| !d.is_empty()) {
                        idx.domain_cosmetic_exceptions
                            .entry(d.to_ascii_lowercase())
                            .or_default()
                            .push(selector.clone());
                    }
                }
                continue;
            }
            if let Some((domains_part, sel_part)) = trimmed.split_once("##") {
                if let Some(selector) = sanitize_cosmetic_selector(sel_part) {
                    if domains_part.trim().is_empty() {
                        idx.global_cosmetic.push(selector);
                    } else {
                        let mut has_positive = false;
                        let mut has_negative = false;
                        for d in domains_part.split(',').map(str::trim).filter(|d| !d.is_empty()) {
                            if let Some(ex) = d.strip_prefix('~') {
                                if !ex.is_empty() {
                                    has_negative = true;
                                    idx.domain_cosmetic_exceptions
                                        .entry(ex.to_ascii_lowercase())
                                        .or_default()
                                        .push(selector.clone());
                                }
                            } else {
                                has_positive = true;
                                idx.domain_cosmetic
                                    .entry(d.to_ascii_lowercase())
                                    .or_default()
                                    .push(selector.clone());
                            }
                        }
                        if !has_positive && has_negative {
                            idx.global_cosmetic.push(selector);
                        }
                    }
                }
                continue;
            }
            let Some(entry) = parse_network_rule(trimmed) else {
                continue;
            };
            match entry {
                ParsedNetworkEntry::BadFilter { is_exception, key } => {
                    if is_exception {
                        badfilter_exceptions.insert(key);
                    } else {
                        badfilter_blocks.insert(key);
                    }
                }
                ParsedNetworkEntry::Block(item) => pending_blocks.push(item),
                ParsedNetworkEntry::Exception(item) => pending_exceptions.push(item),
                ParsedNetworkEntry::DocumentException(item) => idx.document_exceptions.insert(item),
                ParsedNetworkEntry::ElemHideException(item) => idx.elemhide_exceptions.insert(item),
                ParsedNetworkEntry::GenericHideException(item) => {
                    idx.generichide_exceptions.insert(item);
                }
            }
        }

        for item in pending_blocks {
            if !badfilter_blocks.is_empty() && badfilter_blocks.contains(&item.rule.badfilter_key())
            {
                continue;
            }
            if item.rule.important {
                idx.important_block.insert(item);
            } else {
                idx.block.insert(item);
            }
        }
        for item in pending_exceptions {
            if !badfilter_exceptions.is_empty()
                && badfilter_exceptions.contains(&item.rule.badfilter_key())
            {
                continue;
            }
            if item.rule.important {
                idx.important_exception.insert(item);
            } else {
                idx.exception.insert(item);
            }
        }
        idx.block.shrink_to_fit();
        idx.important_block.shrink_to_fit();
        idx.exception.shrink_to_fit();
        idx.important_exception.shrink_to_fit();
        idx.document_exceptions.shrink_to_fit();
        idx.elemhide_exceptions.shrink_to_fit();
        idx.generichide_exceptions.shrink_to_fit();
        idx.global_cosmetic.shrink_to_fit();
        idx.domain_cosmetic.shrink_to_fit();
        for v in idx.domain_cosmetic.values_mut() {
            v.shrink_to_fit();
        }
        idx.domain_cosmetic_exceptions.shrink_to_fit();
        for v in idx.domain_cosmetic_exceptions.values_mut() {
            v.shrink_to_fit();
        }
        idx
    }

    fn matches_rule(
        rule: &CompiledRule,
        url_trimmed: &str,
        url_lower: &str,
        req_host: &str,
        initiator_host: Option<&str>,
        kind: ResourceKind,
    ) -> bool {
        let bit = resource_bit(kind);
        if rule.allowed_kinds != 0 && (rule.allowed_kinds & bit) == 0 {
            return false;
        }
        if (rule.denied_kinds & bit) != 0 {
            return false;
        }
        if let Some(want_tp) = rule.third_party_only {
            let is_tp = initiator_host
                .map(|init| registrable_site(init) != registrable_site(req_host))
                .unwrap_or(false);
            if is_tp != want_tp {
                return false;
            }
        }
        if !rule.permits_initiator(initiator_host) {
            return false;
        }

        let hay_src = if rule.match_case { url_trimmed } else { url_lower };
        let literal = rule.literal_pattern();
        if rule.domain_anchored {
            if literal.is_empty() {
                return true;
            }
            let after_host = extract_after_host(hay_src).unwrap_or("");
            return adblock_pattern_matches(after_host, literal, true);
        }
        adblock_pattern_matches(hay_src, literal, rule.start_anchor)
    }

    fn matches_page_exception_rule(
        rule: &CompiledRule,
        page_url_trimmed: &str,
        page_url_lower: &str,
        page_host: &str,
    ) -> bool {
        if !rule.permits_initiator(Some(page_host)) {
            return false;
        }
        let hay_src = if rule.match_case {
            page_url_trimmed
        } else {
            page_url_lower
        };
        let literal = rule.literal_pattern();
        if rule.domain_anchored {
            if literal.is_empty() {
                return true;
            }
            let after_host = extract_after_host(hay_src).unwrap_or("");
            return adblock_pattern_matches(after_host, literal, true);
        }
        adblock_pattern_matches(hay_src, literal, rule.start_anchor)
    }

    fn collect_candidates(
        domain_map: &HashMap<Box<str>, Vec<u32>>,
        token_map: &HashMap<Box<str>, Vec<u32>>,
        fallback: &[u32],
        url_lower: &str,
        req_host: &str,
    ) -> Vec<u32> {
        let mut ids = Vec::new();
        // Domain-anchored rules enter only through exact or dot-delimited suffix lookups.
        let mut rem = req_host;
        loop {
            if let Some(v) = domain_map.get(rem) {
                ids.extend_from_slice(v);
            }
            match rem.split_once('.') {
                Some((_, rest)) => rem = rest,
                None => break,
            }
        }
        for tok in extract_url_tokens_all(url_lower) {
            if let Some(v) = token_map.get(tok) {
                ids.extend_from_slice(v);
            }
        }
        ids.extend_from_slice(fallback);
        ids
    }
}

fn extract_after_host(url_lower: &str) -> Option<&str> {
    let after = url_lower.split_once("://")?.1;
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let auth = &after[..auth_end];
    let host_offset = auth.rfind('@').map(|idx| idx + 1).unwrap_or(0);
    let host_port = &after[host_offset..auth_end];
    let port_or_end = if host_port.starts_with('[') {
        host_port.find(']').map(|i| host_offset + i + 1).unwrap_or(auth_end)
    } else {
        host_port.find(':').map(|i| host_offset + i).unwrap_or(auth_end)
    };
    Some(&after[port_or_end..])
}

fn extract_url_tokens_all(url_lower: &str) -> impl Iterator<Item = &str> {
    url_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| tok.len() >= 3)
}

#[inline]
fn is_easylist_separator(b: u8) -> bool {
    !b.is_ascii_alphanumeric() && !matches!(b, b'_' | b'-' | b'.' | b'%')
}

fn match_segment_at(hay: &[u8], start: usize, seg: &[u8]) -> Option<usize> {
    let mut pos = start;
    for (idx, &p) in seg.iter().enumerate() {
        if p == b'^' {
            if pos == hay.len() {
                if idx + 1 == seg.len() {
                    continue;
                }
                return None;
            }
            if !is_easylist_separator(hay[pos]) {
                return None;
            }
            pos += 1;
        } else {
            if pos >= hay.len() || hay[pos] != p {
                return None;
            }
            pos += 1;
        }
    }
    Some(pos)
}

fn adblock_pattern_matches(haystack: &str, pattern: &str, anchor_start: bool) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let hay = haystack.as_bytes();
    let pat = pattern.as_bytes();
    let effective_anchor_start = anchor_start && pat[0] != b'*';
    let parts: Vec<&[u8]> = pat.split(|&b| b == b'*').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return true;
    }
    let mut pos = 0usize;
    for (idx, part) in parts.into_iter().enumerate() {
        if idx == 0 && effective_anchor_start {
            let Some(next) = match_segment_at(hay, 0, part) else {
                return false;
            };
            pos = next;
        } else {
            let mut matched = None;
            for cand in pos..=hay.len() {
                if let Some(next) = match_segment_at(hay, cand, part) {
                    matched = Some(next);
                    break;
                }
            }
            let Some(next) = matched else {
                return false;
            };
            pos = next;
        }
    }
    true
}

/// Thread-safe runtime adblocker engine shared across CEF IO/UI checks and Settings API.
pub struct AdblockEngine {
    enabled: AtomicBool,
    blocked_total: AtomicU64,
    subscription_rule_count: AtomicUsize,
    index: RwLock<RuleSetIndex>,
}

impl AdblockEngine {
    pub fn with_default_rules(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            blocked_total: AtomicU64::new(0),
            subscription_rule_count: AtomicUsize::new(0),
            index: RwLock::new(RuleSetIndex::compile(BUILTIN_EASYLIST_BASELINE.lines())),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    pub fn blocked_count(&self) -> u64 {
        self.blocked_total.load(Ordering::Acquire)
    }

    pub fn subscription_rule_count(&self) -> usize {
        self.subscription_rule_count.load(Ordering::Acquire)
    }

    pub fn replace_custom_rules(&self, custom: Vec<String>) {
        self.rebuild_rules(Vec::new(), custom);
    }

    pub fn rebuild_rules(&self, subscription_lines: Vec<String>, custom: Vec<String>) {
        self.compile_lines(subscription_lines.iter().map(String::as_str), &custom);
    }

    fn rebuild_from_cache(&self, profile_dir: &Path, cfg: &AdblockConfig) {
        let text = load_active_subscription_text(profile_dir, cfg);
        self.compile_lines(text.lines(), &cfg.custom_rules);
    }

    fn compile_lines<'a>(&self, subscription_lines: impl Iterator<Item = &'a str> + Clone, custom: &'a [String]) {
        let clean_sub = subscription_lines
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= MAX_RULE_LEN)
            .take(MAX_TOTAL_SUBSCRIPTION_RULES);
        let sub_len = clean_sub.clone().count();
        let clean_custom = custom
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && s.len() <= MAX_RULE_LEN)
            .take(MAX_CUSTOM_RULES);
        let compiled = RuleSetIndex::compile(
            BUILTIN_EASYLIST_BASELINE
                .lines()
                .chain(clean_sub)
                .chain(clean_custom),
        );
        if let Ok(mut guard) = self.index.write() {
            *guard = compiled;
        }
        self.subscription_rule_count.store(sub_len, Ordering::Release);
    }

    /// Evaluates whether a resource load should be blocked. Never blocks internal Naru or loopback origins.
    pub fn evaluate_request(
        &self,
        url: &str,
        initiator_url: Option<&str>,
        kind: ResourceKind,
    ) -> FilterVerdict {
        if !self.is_enabled() || is_never_blocked_url(url) {
            return FilterVerdict::Allow;
        }
        // Main document top-level navigations are never blocked unless an explicit strict user rule asks.
        if kind == ResourceKind::Document {
            return FilterVerdict::Allow;
        }
        let url_trimmed = url.trim();
        let url_lower = url_trimmed.to_ascii_lowercase();
        let Some(req_host) = extract_url_host(&url_lower) else {
            return FilterVerdict::Allow;
        };
        let init_trimmed = initiator_url.map(str::trim).filter(|s| !s.is_empty());
        let init_lower = init_trimmed.map(|s| s.to_ascii_lowercase());
        let init_host = init_lower.as_deref().and_then(extract_url_host);

        let Ok(idx) = self.index.read() else {
            return FilterVerdict::Allow;
        };

        // Check `@@...$document` site-wide exceptions against initiator page URL first.
        if let (Some(init_t), Some(init_l), Some(ih)) = (init_trimmed, init_lower.as_deref(), init_host) {
            if let Some(doc_rule) = RuleSetIndex::collect_candidates(
                &idx.document_exceptions.domain_map,
                &idx.document_exceptions.token_map,
                &idx.document_exceptions.fallback,
                init_l,
                ih,
            )
            .into_iter()
            .filter_map(|id| idx.document_exceptions.rules.get(id as usize))
            .find(|rule| RuleSetIndex::matches_page_exception_rule(rule, init_t, init_l, ih))
            {
                return FilterVerdict::AllowByException {
                    rule: doc_rule.raw.to_string(),
                };
            }
        }

        // `$important` block rules override normal `@@` exceptions (unless an `$important` exception matches).
        if let Some(imp_exc) =
            idx.important_exception
                .find_match(url_trimmed, &url_lower, req_host, init_host, kind, false)
        {
            return FilterVerdict::AllowByException {
                rule: imp_exc.raw.to_string(),
            };
        }
        if let Some(imp_blk) =
            idx.important_block
                .find_match(url_trimmed, &url_lower, req_host, init_host, kind, true)
        {
            self.blocked_total.fetch_add(1, Ordering::AcqRel);
            return FilterVerdict::Block {
                rule: imp_blk.raw.to_string(),
                surrogate: imp_blk.surrogate,
            };
        }

        // Check normal `@@` exception rules.
        if let Some(exc) =
            idx.exception
                .find_match(url_trimmed, &url_lower, req_host, init_host, kind, false)
        {
            return FilterVerdict::AllowByException {
                rule: exc.raw.to_string(),
            };
        }

        // Check normal block rules (preferring surrogate-backed matches).
        if let Some(blk) =
            idx.block
                .find_match(url_trimmed, &url_lower, req_host, init_host, kind, true)
        {
            self.blocked_total.fetch_add(1, Ordering::AcqRel);
            return FilterVerdict::Block {
                rule: blk.raw.to_string(),
                surrogate: blk.surrogate,
            };
        }

        FilterVerdict::Allow
    }

    /// Returns a safe, sanitized CSS hide stylesheet for `page_url` (`display: none !important`),
    /// empty if disabled or internal Naru/loopback page.
    pub fn cosmetic_hide_css_for_page(&self, page_url: &str) -> String {
        self.cosmetic_hide_css_for_frame(page_url, None)
    }

    /// Returns a safe, sanitized CSS hide stylesheet for a main frame or subframe (`frame_url`),
    /// strictly restricted to public `http://` / `https://` web URLs and respecting `#@#` / `$elemhide` / `$generichide` / `$document`.
    pub fn cosmetic_hide_css_for_frame(&self, frame_url: &str, main_url: Option<&str>) -> String {
        if !self.is_enabled()
            || !is_http_or_https_web_url(frame_url)
            || main_url.is_some_and(|m| !is_http_or_https_web_url(m))
        {
            return String::new();
        }
        let trimmed = frame_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(host) = extract_url_host(&lower) else {
            return String::new();
        };
        let main_trimmed = main_url.map(str::trim);
        let main_lower = main_trimmed.map(|m| m.to_ascii_lowercase());
        let main_host = main_lower.as_deref().and_then(extract_url_host);

        let Ok(idx) = self.index.read() else {
            return String::new();
        };

        let page_disabled = idx.document_exceptions.matches_page_url(trimmed, &lower, host)
            || idx.elemhide_exceptions.matches_page_url(trimmed, &lower, host)
            || main_trimmed.zip(main_lower.as_deref()).zip(main_host).is_some_and(
                |((mt, ml), mh)| {
                    idx.document_exceptions.matches_page_url(mt, ml, mh)
                        || idx.elemhide_exceptions.matches_page_url(mt, ml, mh)
                },
            );
        if page_disabled {
            return String::new();
        }

        let generic_hidden = idx.generichide_exceptions.matches_page_url(trimmed, &lower, host)
            || main_trimmed.zip(main_lower.as_deref()).zip(main_host).is_some_and(
                |((mt, ml), mh)| idx.generichide_exceptions.matches_page_url(mt, ml, mh),
            );

        let mut excluded: HashSet<&str> = HashSet::new();
        if let Some(mh) = main_host {
            let mut rem_main = mh;
            loop {
                if let Some(ex_list) = idx.domain_cosmetic_exceptions.get(rem_main) {
                    for s in ex_list {
                        excluded.insert(s.as_str());
                    }
                }
                match rem_main.split_once('.') {
                    Some((_, rest)) => rem_main = rest,
                    None => break,
                }
            }
        }

        let mut domain_selectors: Vec<&str> = Vec::new();
        let mut rem = host;
        loop {
            if let Some(ex_list) = idx.domain_cosmetic_exceptions.get(rem) {
                for s in ex_list {
                    excluded.insert(s.as_str());
                }
            }
            if let Some(dom_list) = idx.domain_cosmetic.get(rem) {
                for s in dom_list {
                    domain_selectors.push(s.as_str());
                }
            }
            match rem.split_once('.') {
                Some((_, rest)) => rem = rest,
                None => break,
            }
        }

        let mut dedup = HashSet::new();
        let mut out_lines = Vec::new();
        let mut total_bytes: usize = 0;
        let generic_iter = (!generic_hidden)
            .then_some(idx.global_cosmetic.iter().map(String::as_str))
            .into_iter()
            .flatten();
        let all_candidates = domain_selectors.into_iter().chain(generic_iter);
        for s in all_candidates {
            if excluded.contains(s) || !dedup.insert(s) {
                continue;
            }
            let rule_line = format!("{s} {{ display: none !important; }}");
            let added = rule_line.len() + usize::from(!out_lines.is_empty());
            if total_bytes.saturating_add(added) > MAX_COSMETIC_INJECT_BYTES {
                break;
            }
            total_bytes += added;
            out_lines.push(rule_line);
            if out_lines.len() >= MAX_COSMETIC_SELECTORS_PER_PAGE {
                break;
            }
        }
        out_lines.join("\n")
    }

    /// Identifies YouTube responses whose JSON/HTML payload carries video ad placement metadata.
    pub fn youtube_filter_target(
        &self,
        url: &str,
        initiator_url: Option<&str>,
        kind: ResourceKind,
    ) -> Option<YoutubeFilterTarget> {
        if !self.is_enabled() || is_never_blocked_url(url) {
            return None;
        }
        let parsed = url::Url::parse(url.trim()).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let host = parsed.host_str()?.to_ascii_lowercase();
        if !is_youtube_host(&host) {
            return None;
        }

        let url_trimmed = url.trim();
        let url_lower = url_trimmed.to_ascii_lowercase();
        let init_trimmed = initiator_url.map(str::trim).filter(|s| !s.is_empty());
        let init_lower = init_trimmed.map(|s| s.to_ascii_lowercase());
        let init_host = init_lower.as_deref().and_then(extract_url_host);

        if let Ok(idx) = self.index.read() {
            if idx
                .document_exceptions
                .matches_page_url(url_trimmed, &url_lower, &host)
            {
                return None;
            }
            if let (Some(it), Some(il), Some(ih)) = (init_trimmed, init_lower.as_deref(), init_host)
            {
                if idx.document_exceptions.matches_page_url(it, il, ih) {
                    return None;
                }
            }
        }

        let path = parsed.path();
        match kind {
            ResourceKind::Xhr | ResourceKind::Other => {
                if path.starts_with("/youtubei/v1/player")
                    || path.starts_with("/youtubei/v1/reel/reel_item_watch")
                {
                    return Some(YoutubeFilterTarget::PlayerJson);
                }
            }
            ResourceKind::Document | ResourceKind::SubDocument
                if path == "/watch"
                    || path.starts_with("/shorts/")
                    || path.starts_with("/embed/")
                    || path.starts_with("/live/") =>
            {
                return Some(YoutubeFilterTarget::WatchHtml);
            }
            _ => {}
        }
        None
    }

    /// Returns an idempotent static JS fallback guard for YouTube player frames (video ad skip/fast-forward
    /// safety net + enforcement overlay cleanup) when enabled and not `$document`-exempted.
    pub fn youtube_ad_guard_js_for_frame(
        &self,
        frame_url: &str,
        main_url: Option<&str>,
    ) -> Option<&'static str> {
        if !self.is_enabled()
            || !is_http_or_https_web_url(frame_url)
            || main_url.is_some_and(|m| !is_http_or_https_web_url(m))
        {
            return None;
        }
        let trimmed = frame_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        let host = extract_url_host(&lower)?;
        if !is_youtube_host(host) {
            return None;
        }
        let main_trimmed = main_url.map(str::trim);
        let main_lower = main_trimmed.map(|m| m.to_ascii_lowercase());
        let main_host = main_lower.as_deref().and_then(extract_url_host);

        if let Ok(idx) = self.index.read() {
            if idx
                .document_exceptions
                .matches_page_url(trimmed, &lower, host)
            {
                return None;
            }
            if let (Some(mt), Some(ml), Some(mh)) =
                (main_trimmed, main_lower.as_deref(), main_host)
            {
                if idx.document_exceptions.matches_page_url(mt, ml, mh) {
                    return None;
                }
            }
        }
        Some(YOUTUBE_AD_GUARD_JS)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YoutubeFilterTarget {
    PlayerJson,
    WatchHtml,
}

#[inline]
pub fn is_youtube_host(host: &str) -> bool {
    matches!(
        host.trim_end_matches('.'),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com"
    )
}

const YOUTUBE_AD_KEYS: &[&str] = &[
    "adPlacements",
    "playerAds",
    "adSlots",
    "adBreakHeartbeatParams",
    "adBreakParams",
    "bkaEnforcementMessageViewModel",
    "enforcementMessageViewModel",
];

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn has_any_youtube_ad_key(bytes: &[u8]) -> bool {
    YOUTUBE_AD_KEYS
        .iter()
        .any(|k| contains_bytes(bytes, k.as_bytes()))
}

fn prune_youtube_player_object(obj: &mut serde_json::Map<String, Value>) -> bool {
    let mut changed = false;
    for key in [
        "adPlacements",
        "playerAds",
        "adSlots",
        "adBreakHeartbeatParams",
        "adBreakParams",
    ] {
        if obj.remove(key).is_some() {
            changed = true;
        }
    }
    if let Some(Value::Object(aux)) = obj.get_mut("auxiliaryUi") {
        if let Some(Value::Object(msg)) = aux.get_mut("messageRenderers") {
            if msg.remove("bkaEnforcementMessageViewModel").is_some() {
                changed = true;
            }
            if msg.remove("enforcementMessageViewModel").is_some() {
                changed = true;
            }
        }
    }
    changed
}

/// Strips YouTube video ad placement / enforcement keys from `/youtubei/v1/player` or
/// `/youtubei/v1/reel/reel_item_watch` JSON bodies. Returns `None` when nothing was pruned
/// or the payload cannot be cleanly parsed (fail-open passthrough).
pub fn prune_youtube_player_json(bytes: &[u8]) -> Option<Vec<u8>> {
    if !has_any_youtube_ad_key(bytes) {
        return None;
    }
    let mut root: Value = serde_json::from_slice(bytes).ok()?;
    let obj = root.as_object_mut()?;
    let mut changed = prune_youtube_player_object(obj);
    if let Some(Value::Object(nested)) = obj.get_mut("playerResponse") {
        changed |= prune_youtube_player_object(nested);
    }
    if !changed {
        return None;
    }
    serde_json::to_vec(&root).ok()
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|rel| from + rel)
}

fn find_json_object_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn escape_json_for_inline_script(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 32);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            out.extend_from_slice(b"\\u003c");
            i += 1;
        } else if i + 2 < bytes.len() && bytes[i] == 0xE2 && bytes[i + 1] == 0x80 {
            if bytes[i + 2] == 0xA8 {
                out.extend_from_slice(b"\\u2028");
                i += 3;
                continue;
            }
            if bytes[i + 2] == 0xA9 {
                out.extend_from_slice(b"\\u2029");
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Strips inline `ytInitialPlayerResponse` video ad keys from YouTube HTML watch/shorts/embed responses.
/// Returns `None` when nothing changed or when the assignment boundary is not cleanly identifiable.
pub fn prune_youtube_watch_html(bytes: &[u8]) -> Option<Vec<u8>> {
    const MARKER: &[u8] = b"ytInitialPlayerResponse";
    if !contains_bytes(bytes, MARKER) || !has_any_youtube_ad_key(bytes) {
        return None;
    }
    let mut search_from = 0usize;
    while let Some(pos) = find_bytes(bytes, MARKER, search_from) {
        let mut cursor = pos + MARKER.len();
        // Handle `window["ytInitialPlayerResponse"] = {` / `window['ytInitialPlayerResponse'] = {`
        if matches!(bytes.get(cursor), Some(b'"') | Some(b'\''))
            && bytes.get(cursor + 1) == Some(&b']')
        {
            cursor += 2;
        }
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if bytes.get(cursor) == Some(&b'=') {
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if bytes.get(cursor) == Some(&b'{') {
                if let Some(end) = find_json_object_end(bytes, cursor) {
                    if let Some(pruned) = prune_youtube_player_json(&bytes[cursor..end]) {
                        let safe_json = escape_json_for_inline_script(&pruned);
                        let mut out = Vec::with_capacity(
                            bytes.len().saturating_sub(end - cursor) + safe_json.len(),
                        );
                        out.extend_from_slice(&bytes[..cursor]);
                        out.extend_from_slice(&safe_json);
                        out.extend_from_slice(&bytes[end..]);
                        return Some(out);
                    }
                    return None;
                }
            }
        }
        search_from = pos + MARKER.len();
    }
    None
}

const YOUTUBE_AD_GUARD_JS: &str = "(() => { try { if (window.__naruYtAdGuardInstalled) return; window.__naruYtAdGuardInstalled = true; const saved = new WeakMap(); const clearEnforcement = () => { try { const enfs = document.querySelectorAll('ytd-enforcement-message-view-model'); if (enfs.length) { for (const el of enfs) { const dlg = el.closest('tp-yt-paper-dialog'); if (dlg) dlg.remove(); else el.remove(); } const v = document.querySelector('#movie_player video, video.html5-main-video'); if (v && v.paused) v.play().catch(() => {}); } } catch (_) {} }; const tick = () => { try { clearEnforcement(); const player = document.querySelector('#movie_player, .html5-video-player'); const adActive = Boolean(player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting'))); const video = (player && player.querySelector('video')) || document.querySelector('video.html5-main-video'); const skips = document.querySelectorAll('.ytp-skip-ad-button, .ytp-ad-skip-button, .ytp-ad-skip-button-modern, .ytp-skip-ad-button__text'); for (const btn of skips) { if (btn && typeof btn.click === 'function') btn.click(); } if (video) { if (adActive) { if (!saved.has(video)) saved.set(video, { muted: video.muted, rate: video.playbackRate || 1 }); video.muted = true; if (Number.isFinite(video.duration) && video.duration > 0) { video.currentTime = Math.max(0, video.duration - 0.05); } else { video.playbackRate = 16; } } else if (saved.has(video)) { const prev = saved.get(video); saved.delete(video); video.muted = prev.muted; video.playbackRate = prev.rate; } } return adActive; } catch (_) { return false; } }; let pollId = 0; const schedule = () => { if (tick()) { if (!pollId) { pollId = window.setInterval(() => { if (!tick() && pollId) { window.clearInterval(pollId); pollId = 0; } }, 120); } } else if (pollId) { window.clearInterval(pollId); pollId = 0; } }; const root = document.documentElement || document; const mo = new MutationObserver(() => { schedule(); }); mo.observe(root, { childList: true, subtree: true, attributes: true, attributeFilter: ['class'] }); schedule(); } catch (_) {} })();";

/// Builds a DOM-safe JS snippet injecting `css` into a dedicated `<style>` tag using `textContent`.
/// Safe to execute both during `on_load_start` (attaching once `document.head || document.documentElement`
/// is ready) and `on_load_end` / SPA navigation.
pub fn build_cosmetic_inject_js(css: &str) -> Option<String> {
    if css.is_empty() || css.len() > MAX_COSMETIC_INJECT_BYTES {
        return None;
    }
    let json_css = serde_json::to_string(css).ok()?;
    let escaped = json_css
        .replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Some(format!(
        "(() => {{ try {{ const css = {escaped}; const apply = () => {{ try {{ const root = document.head || document.documentElement; if (!root) return false; let st = document.querySelector('style#__naru_adblock_cosmetic[data-naru-adblock=\"1\"]'); if (!st || st.tagName !== 'STYLE') {{ st = document.createElement('style'); st.id = '__naru_adblock_cosmetic'; st.setAttribute('data-naru-adblock', '1'); root.appendChild(st); }} if (st.textContent !== css) st.textContent = css; return true; }} catch (_) {{ return false; }} }}; if (!apply() && !document.__naruCosmeticPending) {{ document.__naruCosmeticPending = true; document.addEventListener('DOMContentLoaded', () => {{ document.__naruCosmeticPending = false; apply(); }}, {{ once: true }}); }} }} catch (_) {{}} }})();"
    ))
}

pub fn global_engine() -> &'static AdblockEngine {
    static ENGINE: OnceLock<AdblockEngine> = OnceLock::new();
    ENGINE.get_or_init(|| AdblockEngine::with_default_rules(true))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdblockSubscription {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub last_updated_ms: u64,
    #[serde(default)]
    pub rule_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn default_subscriptions() -> Vec<AdblockSubscription> {
    vec![
        AdblockSubscription {
            id: "easylist".to_string(),
            name: "EasyList (광고 차단)".to_string(),
            url: "https://easylist.to/easylist/easylist.txt".to_string(),
            enabled: true,
            builtin: true,
            last_updated_ms: 0,
            rule_count: 0,
            etag: None,
            last_error: None,
        },
        AdblockSubscription {
            id: "easyprivacy".to_string(),
            name: "EasyPrivacy (추적기 차단)".to_string(),
            url: "https://easylist.to/easylist/easyprivacy.txt".to_string(),
            enabled: true,
            builtin: true,
            last_updated_ms: 0,
            rule_count: 0,
            etag: None,
            last_error: None,
        },
        AdblockSubscription {
            id: "list_kr".to_string(),
            name: "List-KR (한국어 필터)".to_string(),
            url: "https://cdn.jsdelivr.net/gh/List-KR/List-KR@latest/filter.txt".to_string(),
            enabled: true,
            builtin: true,
            last_updated_ms: 0,
            rule_count: 0,
            etag: None,
            last_error: None,
        },
        AdblockSubscription {
            id: "ublock_filters".to_string(),
            name: "uBlock Filters (광고·우회 차단)".to_string(),
            url: "https://ublockorigin.github.io/uAssets/filters/filters.txt".to_string(),
            enabled: true,
            builtin: true,
            last_updated_ms: 0,
            rule_count: 0,
            etag: None,
            last_error: None,
        },
    ]
}

const fn default_auto_update_hours() -> u32 {
    24
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdblockConfig {
    #[serde(default = "default_version")]
    pub version: u8,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub custom_rules: Vec<String>,
    #[serde(default = "default_subscriptions")]
    pub subscriptions: Vec<AdblockSubscription>,
    #[serde(default = "default_auto_update_hours")]
    pub auto_update_hours: u32,
}

const fn default_version() -> u8 {
    2
}
const fn default_true() -> bool {
    true
}

impl Default for AdblockConfig {
    fn default() -> Self {
        Self {
            version: 2,
            enabled: true,
            custom_rules: Vec::new(),
            subscriptions: default_subscriptions(),
            auto_update_hours: default_auto_update_hours(),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum AdblockApiRequest {
    #[serde(alias = "status")]
    Get {},
    SetEnabled { enabled: bool },
    SetCustomRules { rules_text: String },
    SetSubscriptionEnabled { id: String, enabled: bool },
    AddSubscription { name: String, url: String },
    RemoveSubscription { id: String },
    RefreshSubscriptions {
        #[serde(default)]
        id: Option<String>,
    },
    SetAutoUpdateHours { hours: u32 },
}

fn profile_lock(profile_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = fs::canonicalize(profile_dir).unwrap_or_else(|_| profile_dir.to_path_buf());
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn has_reparse_flag(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & 0x0400) != 0 {
            return true;
        }
    }
    false
}

fn load_unlocked(profile_dir: &Path) -> Result<AdblockConfig, String> {
    let path = profile_dir.join("naru").join(ADBLOCK_PREFS_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AdblockConfig::default()),
        Err(e) => return Err(format!("광고 차단 설정 조회 실패: {e}")),
    };
    if !meta.is_file() || has_reparse_flag(&meta) || meta.len() > MAX_PREFS_BYTES as u64 {
        return Err("광고 차단 설정 파일 보안 검증에 실패했습니다.".to_string());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(&path).map_err(|e| format!("열기 실패: {e}"))?;
    let fmeta = file.metadata().map_err(|e| format!("메타데이터 확인 실패: {e}"))?;
    if !fmeta.is_file() || has_reparse_flag(&fmeta) || fmeta.len() > MAX_PREFS_BYTES as u64 {
        return Err("열린 광고 차단 설정 파일 보안 검증에 실패했습니다.".to_string());
    }
    let mut buf = Vec::new();
    file.take((MAX_PREFS_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("읽기 실패: {e}"))?;
    if buf.len() > MAX_PREFS_BYTES {
        return Err("광고 차단 설정 파일 크기가 512 KiB 상한을 초과했습니다.".to_string());
    }
    let mut cfg: AdblockConfig =
        serde_json::from_slice(&buf).map_err(|e| format!("광고 차단 설정 JSON 파싱 실패: {e}"))?;
    if cfg.version < 2 {
        let builtins_untouched = cfg
            .subscriptions
            .iter()
            .filter(|s| s.builtin)
            .all(|s| !s.enabled && s.last_updated_ms == 0);
        if builtins_untouched {
            for s in cfg.subscriptions.iter_mut().filter(|s| s.builtin) {
                s.enabled = true;
            }
        }
        for def in default_subscriptions() {
            if cfg.subscriptions.len() >= MAX_SUBSCRIPTIONS {
                break;
            }
            if !cfg.subscriptions.iter().any(|s| s.id == def.id) {
                cfg.subscriptions.push(def);
            }
        }
        cfg.version = 2;
    }
    Ok(cfg)
}

fn save_unlocked(profile_dir: &Path, cfg: &AdblockConfig) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(cfg).map_err(|e| format!("직렬화 실패: {e}"))?;
    if bytes.len() > MAX_PREFS_BYTES {
        return Err("광고 차단 설정 파일 크기가 512 KiB 상한을 초과했습니다.".to_string());
    }
    let naru_dir = profile_dir.join("naru");
    #[cfg(windows)]
    {
        let held = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("보안 디렉터리 초기화 실패: {e}"))?;
        let tmp_name = format!("{ADBLOCK_PREFS_FILE}.tmp-{}", next_temp_suffix());
        let mut f = held
            .open_private_file(&tmp_name, true)
            .map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        f.write_all(&bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("기록 실패: {e}"))?;
        drop(f);
        let from = held.path().join(&tmp_name);
        let to = held.path().join(ADBLOCK_PREFS_FILE);
        fs::rename(&from, &to).map_err(|e| {
            let _ = fs::remove_file(&from);
            format!("교체 실패: {e}")
        })?;
        drop(held);
    }
    #[cfg(not(windows))]
    {
        fs::create_dir_all(&naru_dir).map_err(|e| format!("디렉터리 생성 실패: {e}"))?;
        let tmp_path = naru_dir.join(format!("{ADBLOCK_PREFS_FILE}.tmp-{}", next_temp_suffix()));
        let mut f = fs::File::create(&tmp_path).map_err(|e| format!("임시 파일 생성 실패: {e}"))?;
        f.write_all(&bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("쓰기 실패: {e}"))?;
        fs::rename(&tmp_path, naru_dir.join(ADBLOCK_PREFS_FILE))
            .map_err(|e| format!("교체 실패: {e}"))?;
    }
    Ok(())
}

fn is_valid_sub_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn sanitize_sub_name(raw: &str) -> Result<String, String> {
    let clean: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_or_format_char(c))
        .take(64)
        .collect::<String>()
        .trim()
        .to_string();
    if clean.is_empty() {
        return Err("필터 구독 이름을 입력해 주세요.".to_string());
    }
    Ok(clean)
}

/// Validates an external EasyList subscription URL (strict public HTTPS only, SSRF-hardened).
pub fn validate_subscription_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return Err("구독 URL 길이가 허용 범위(1..=1024)를 벗어났습니다.".to_string());
    }
    let parsed = validate_public_https_url(trimmed)?;
    if !matches!(parsed.port(), None | Some(443) | Some(8443)) {
        return Err("구독 URL은 기본 HTTPS(443) 또는 8443 포트만 허용됩니다.".to_string());
    }
    if let Some(host) = parsed.host_str() {
        let low = host.trim_end_matches('.').to_ascii_lowercase();
        if low == "localhost"
            || low.ends_with(".localhost")
            || low == "naru-api.localhost"
            || low == "naru.localhost"
        {
            return Err("내부 및 로컬호스트 주소는 필터 구독 URL로 사용할 수 없습니다.".to_string());
        }
    }
    Ok(parsed.to_string())
}

fn ensure_lists_dir(profile_dir: &Path) -> Result<PathBuf, String> {
    let naru_dir = profile_dir.join("naru");
    #[cfg(windows)]
    {
        let held_naru = crate::windows_security::prepare_private_directory(
            &naru_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("보안 디렉터리 초기화 실패: {e}"))?;
        let lists_dir = held_naru.path().join(ADBLOCK_LISTS_DIR);
        let held_lists = crate::windows_security::prepare_private_directory(
            &lists_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("구독 캐시 디렉터리 보안 초기화 실패: {e}"))?;
        let p = held_lists.path().to_path_buf();
        drop(held_lists);
        drop(held_naru);
        Ok(p)
    }
    #[cfg(not(windows))]
    {
        let lists_dir = naru_dir.join(ADBLOCK_LISTS_DIR);
        fs::create_dir_all(&lists_dir).map_err(|e| format!("구독 캐시 디렉터리 생성 실패: {e}"))?;
        Ok(lists_dir)
    }
}

fn subscription_cache_path(profile_dir: &Path, sub_id: &str) -> Result<PathBuf, String> {
    if !is_valid_sub_id(sub_id) {
        return Err("유효하지 않은 구독 식별자입니다.".to_string());
    }
    Ok(profile_dir
        .join("naru")
        .join(ADBLOCK_LISTS_DIR)
        .join(format!("{sub_id}.txt")))
}

fn save_subscription_cache(profile_dir: &Path, sub_id: &str, body: &str) -> Result<(), String> {
    if !is_valid_sub_id(sub_id) {
        return Err("유효하지 않은 구독 식별자입니다.".to_string());
    }
    if body.len() > MAX_SUBSCRIPTION_BYTES {
        return Err("구독 캐시 크기가 8 MiB 상한을 초과했습니다.".to_string());
    }
    let lists_dir = ensure_lists_dir(profile_dir)?;
    let target_name = format!("{sub_id}.txt");
    let tmp_name = format!("{sub_id}.tmp-{}", next_temp_suffix());
    #[cfg(windows)]
    {
        let held = crate::windows_security::prepare_private_directory(
            &lists_dir,
            crate::windows_security::AclPolicy::default(),
        )
        .map_err(|e| format!("구독 디렉터리 잠금 실패: {e}"))?;
        let mut f = held
            .open_private_file(&tmp_name, true)
            .map_err(|e| format!("임시 구독 캐시 생성 실패: {e}"))?;
        f.write_all(body.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("구독 캐시 기록 실패: {e}"))?;
        drop(f);
        let from = held.path().join(&tmp_name);
        let to = held.path().join(&target_name);
        fs::rename(&from, &to).map_err(|e| {
            let _ = fs::remove_file(&from);
            format!("구독 캐시 교체 실패: {e}")
        })?;
        drop(held);
    }
    #[cfg(not(windows))]
    {
        let tmp_path = lists_dir.join(&tmp_name);
        let mut f = fs::File::create(&tmp_path).map_err(|e| format!("임시 캐시 생성 실패: {e}"))?;
        f.write_all(body.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("캐시 기록 실패: {e}"))?;
        fs::rename(&tmp_path, lists_dir.join(&target_name))
            .map_err(|e| format!("캐시 교체 실패: {e}"))?;
    }
    Ok(())
}

fn load_subscription_cache(profile_dir: &Path, sub_id: &str) -> Option<String> {
    let path = subscription_cache_path(profile_dir, sub_id).ok()?;
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || has_reparse_flag(&meta) || meta.len() > MAX_SUBSCRIPTION_BYTES as u64 {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(&path).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.is_file() || has_reparse_flag(&fmeta) || fmeta.len() > MAX_SUBSCRIPTION_BYTES as u64 {
        return None;
    }
    let mut buf = Vec::new();
    file.take((MAX_SUBSCRIPTION_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_SUBSCRIPTION_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn filter_effective_subscription_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with('!')
                && !l.starts_with('[')
                && l.len() <= MAX_RULE_LEN
        })
        .take(MAX_SUBSCRIPTION_RULES_PER_LIST)
}

// A single temporary buffer avoids one short-lived heap allocation per rule.
// The parser still applies the per-list cap before the aggregate cap.
fn load_active_subscription_text(profile_dir: &Path, cfg: &AdblockConfig) -> String {
    let mut lines = String::new();
    let mut count = 0;
    for sub in &cfg.subscriptions {
        if !sub.enabled {
            continue;
        }
        let Some(text) = load_subscription_cache(profile_dir, &sub.id) else {
            continue;
        };
        for rule_line in filter_effective_subscription_lines(&text) {
            lines.push_str(rule_line);
            lines.push('\n');
            count += 1;
            if count >= MAX_TOTAL_SUBSCRIPTION_RULES {
                return lines;
            }
        }
    }
    lines
}

enum SubscriptionFetchOutcome {
    NotModified,
    Updated {
        body: String,
        etag: Option<String>,
        rule_count: usize,
    },
}

fn fetch_subscription_list(
    raw_url: &str,
    etag: Option<&str>,
) -> Result<SubscriptionFetchOutcome, String> {
    let mut current = validate_subscription_url(raw_url)?;
    for hop in 0..=4 {
        let clean_url = validate_subscription_url(&current)?;
        let (verified_url, addrs) = resolve_and_verify_public_https_url(&clean_url)?;
        let host = verified_url
            .host_str()
            .ok_or_else(|| "구독 호스트 확인 실패".to_string())?
            .to_string();
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .min_tls_version(TlsVersion::TLS_1_2)
            .resolve_to_addrs(&host, &addrs)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .user_agent(concat!("NaruBrowser/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("구독 HTTP 클라이언트 생성 실패: {e}"))?;

        let mut req = client.get(verified_url.clone());
        if hop == 0 {
            if let Some(tag) = etag
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.len() <= 256 && t.bytes().all(|b| (0x20..=0x7e).contains(&b)))
            {
                req = req.header(reqwest::header::IF_NONE_MATCH, tag);
            }
        }
        let response = req
            .send()
            .map_err(|e| format!("구독 목록 요청 실패: {e}"))?;
        let status = response.status();
        if status.is_redirection() {
            let loc = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "리다이렉트 Location 헤더가 없습니다.".to_string())?;
            let joined = verified_url
                .join(loc)
                .map_err(|_| "구독 리다이렉트 URL 파싱 실패".to_string())?;
            current = joined.to_string();
            continue;
        }
        if status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(SubscriptionFetchOutcome::NotModified);
        }
        if status != reqwest::StatusCode::OK {
            return Err(format!("구독 서버 응답 오류 (HTTP {})", status.as_u16()));
        }
        if let Some(len) = response.content_length() {
            if len > MAX_SUBSCRIPTION_BYTES as u64 {
                return Err("구독 목록 크기가 8 MiB 상한을 초과했습니다.".to_string());
            }
        }
        let next_etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().chars().filter(|&c| (' '..='~').contains(&c)).take(256).collect::<String>())
            .filter(|s| !s.is_empty());

        let mut buf = Vec::new();
        response
            .take((MAX_SUBSCRIPTION_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("구독 목록 본문 수신 실패: {e}"))?;
        if buf.len() > MAX_SUBSCRIPTION_BYTES {
            return Err("구독 목록 본문이 8 MiB 상한을 초과했습니다.".to_string());
        }
        if buf.contains(&0) {
            return Err("바이너리 파일은 필터 구독으로 사용할 수 없습니다.".to_string());
        }
        let body = String::from_utf8(buf)
            .map_err(|_| "구독 목록이 유효한 UTF-8 텍스트 형식이 아닙니다.".to_string())?;
        let trimmed_body = body.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
        let head: String = trimmed_body
            .chars()
            .take(16)
            .collect::<String>()
            .to_ascii_lowercase();
        if head.starts_with("<!doctype html") || head.starts_with("<html") {
            return Err("HTML 문서는 유효한 EasyList 구독 목록이 아닙니다.".to_string());
        }
        let rule_count = filter_effective_subscription_lines(&body).count();
        return Ok(SubscriptionFetchOutcome::Updated {
            body,
            etag: next_etag,
            rule_count,
        });
    }
    Err("구독 목록 리다이렉트 횟수 상한(4회)을 초과했습니다.".to_string())
}

fn sync_subscriptions_sync(
    profile_dir: &Path,
    targets: Vec<(String, String, Option<String>)>,
) -> Result<(), String> {
    let results: Vec<(String, Result<SubscriptionFetchOutcome, String>)> = std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .into_iter()
            .map(|(id, url, etag)| {
                s.spawn(move || {
                    let res = fetch_subscription_list(&url, etag.as_deref());
                    (id, res)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    });

    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = load_unlocked(profile_dir)?;
    let now_ms = unix_ms();

    for (id, outcome) in results {
        let Some(sub) = cfg.subscriptions.iter_mut().find(|s| s.id == id) else {
            continue;
        };
        match outcome {
            Ok(SubscriptionFetchOutcome::NotModified) => {
                sub.last_updated_ms = now_ms;
                sub.last_error = None;
            }
            Ok(SubscriptionFetchOutcome::Updated {
                body,
                etag,
                rule_count,
            }) => {
                if let Err(err) = save_subscription_cache(profile_dir, &id, &body) {
                    sub.last_error = Some(err);
                } else {
                    sub.last_updated_ms = now_ms;
                    sub.etag = etag;
                    sub.rule_count = rule_count;
                    sub.last_error = None;
                }
            }
            Err(err) => {
                sub.last_error = Some(err.chars().take(160).collect());
            }
        }
    }

    save_unlocked(profile_dir, &cfg)?;
    let eng = global_engine();
    eng.set_enabled(cfg.enabled);
    eng.rebuild_from_cache(profile_dir, &cfg);
    Ok(())
}

static INIT_PENDING: AtomicBool = AtomicBool::new(false);
static INIT_READY: AtomicBool = AtomicBool::new(false);

fn init_sync_pair() -> &'static (Mutex<bool>, std::sync::Condvar) {
    static PAIR: OnceLock<(Mutex<bool>, std::sync::Condvar)> = OnceLock::new();
    PAIR.get_or_init(|| (Mutex::new(false), std::sync::Condvar::new()))
}

pub fn mark_init_pending() {
    if !INIT_READY.load(Ordering::Acquire) {
        INIT_PENDING.store(true, Ordering::Release);
    }
}

pub fn wait_until_initialized(timeout: Duration) {
    if !INIT_PENDING.load(Ordering::Acquire) || INIT_READY.load(Ordering::Acquire) {
        return;
    }
    let (lock, cvar) = init_sync_pair();
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let _ = cvar.wait_timeout_while(guard, timeout, |done| !*done);
}

pub fn init_global_from_profile(profile_dir: &Path) {
    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(cfg) = load_unlocked(profile_dir) {
        let eng = global_engine();
        eng.set_enabled(cfg.enabled);
        eng.rebuild_from_cache(profile_dir, &cfg);
    }
    INIT_READY.store(true, Ordering::Release);
    INIT_PENDING.store(false, Ordering::Release);
    let (m, cvar) = init_sync_pair();
    if let Ok(mut done) = m.lock() {
        *done = true;
        cvar.notify_all();
    }
}

/// Checks if any enabled subscription is missing or stale relative to `auto_update_hours`,
/// and spawns at most one background refresh thread without blocking startup.
pub fn maybe_refresh_stale_subscriptions_async(profile_dir: PathBuf) {
    static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    struct RefreshResetGuard;
    impl Drop for RefreshResetGuard {
        fn drop(&mut self) {
            REFRESH_IN_FLIGHT.store(false, Ordering::Release);
        }
    }

    if REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    if std::thread::Builder::new()
        .name("naru-adblock-sync".to_string())
        .spawn(move || {
            let _reset = RefreshResetGuard;
            let targets: Vec<(String, String, Option<String>)> = {
                let lock = profile_lock(&profile_dir);
                let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
                let Ok(cfg) = load_unlocked(&profile_dir) else {
                    return;
                };
                if !cfg.enabled || cfg.auto_update_hours == 0 {
                    return;
                }
                let max_age_ms = u64::from(cfg.auto_update_hours).saturating_mul(3_600_000);
                let now_ms = unix_ms();
                cfg.subscriptions
                    .iter()
                    .filter_map(|s| {
                        if !s.enabled {
                            return None;
                        }
                        let has_cache = load_subscription_cache(&profile_dir, &s.id).is_some();
                        if s.last_updated_ms == 0
                            || now_ms.saturating_sub(s.last_updated_ms) >= max_age_ms
                            || !has_cache
                        {
                            Some((
                                s.id.clone(),
                                s.url.clone(),
                                has_cache.then(|| s.etag.clone()).flatten(),
                            ))
                        } else {
                            None
                        }
                    })
                    .collect()
            };
            if !targets.is_empty() {
                let _ = sync_subscriptions_sync(&profile_dir, targets);
            }
        })
        .is_err()
    {
        REFRESH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

pub fn handle_request(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    if body.len() > 128 * 1024 {
        return Err("광고 차단 요청이 너무 큽니다.".to_string());
    }
    let req: AdblockApiRequest =
        serde_json::from_slice(body).map_err(|e| format!("광고 차단 요청 오류: {e}"))?;

    if let AdblockApiRequest::RefreshSubscriptions { id } = &req {
        let targets: Vec<(String, String, Option<String>)> = {
            let lock = profile_lock(profile_dir);
            let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
            let cfg = load_unlocked(profile_dir)?;
            match id {
                Some(target_id) => {
                    if !is_valid_sub_id(target_id) {
                        return Err("유효하지 않은 구독 ID입니다.".to_string());
                    }
                    let sub = cfg
                        .subscriptions
                        .iter()
                        .find(|s| s.id == *target_id)
                        .ok_or_else(|| "요청한 필터 구독을 찾을 수 없습니다.".to_string())?;
                    let effective_etag = load_subscription_cache(profile_dir, &sub.id)
                        .and_then(|_| sub.etag.clone());
                    vec![(sub.id.clone(), sub.url.clone(), effective_etag)]
                }
                None => cfg
                    .subscriptions
                    .iter()
                    .filter(|s| s.enabled)
                    .map(|s| {
                        let effective_etag = load_subscription_cache(profile_dir, &s.id)
                            .and_then(|_| s.etag.clone());
                        (s.id.clone(), s.url.clone(), effective_etag)
                    })
                    .collect(),
            }
        };
        if !targets.is_empty() {
            sync_subscriptions_sync(profile_dir, targets)?;
        }
    }

    let lock = profile_lock(profile_dir);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut cfg = load_unlocked(profile_dir)?;
    let eng = global_engine();

    match req {
        AdblockApiRequest::Get {} | AdblockApiRequest::RefreshSubscriptions { .. } => {}
        AdblockApiRequest::SetEnabled { enabled } => {
            cfg.enabled = enabled;
            save_unlocked(profile_dir, &cfg)?;
            eng.set_enabled(enabled);
        }
        AdblockApiRequest::SetCustomRules { rules_text } => {
            cfg.custom_rules = rules_text
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && l.len() <= MAX_RULE_LEN)
                .take(MAX_CUSTOM_RULES)
                .collect();
            save_unlocked(profile_dir, &cfg)?;
            eng.rebuild_from_cache(profile_dir, &cfg);
        }
        AdblockApiRequest::SetSubscriptionEnabled { id, enabled } => {
            if !is_valid_sub_id(&id) {
                return Err("유효하지 않은 구독 ID입니다.".to_string());
            }
            let sub = cfg
                .subscriptions
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or_else(|| "필터 구독을 찾을 수 없습니다.".to_string())?;
            sub.enabled = enabled;
            save_unlocked(profile_dir, &cfg)?;
            eng.rebuild_from_cache(profile_dir, &cfg);
        }
        AdblockApiRequest::AddSubscription { name, url } => {
            if cfg.subscriptions.len() >= MAX_SUBSCRIPTIONS {
                return Err(format!("필터 구독은 최대 {MAX_SUBSCRIPTIONS}개까지 등록할 수 있습니다."));
            }
            let clean_name = sanitize_sub_name(&name)?;
            let clean_url = validate_subscription_url(&url)?;
            if cfg.subscriptions.iter().any(|s| s.url == clean_url) {
                return Err("이미 동일한 URL의 필터 구독이 등록되어 있습니다.".to_string());
            }
            let d = digest::digest(&digest::SHA256, clean_url.as_bytes());
            let mut hex_prefix = String::with_capacity(12);
            for &b in d.as_ref().iter().take(6) {
                hex_prefix.push_str(&format!("{b:02x}"));
            }
            let new_id = format!("sub-{hex_prefix}");
            if cfg.subscriptions.iter().any(|s| s.id == new_id) {
                return Err("중복된 구독 식별자가 발생했습니다.".to_string());
            }
            cfg.subscriptions.push(AdblockSubscription {
                id: new_id,
                name: clean_name,
                url: clean_url,
                enabled: true,
                builtin: false,
                last_updated_ms: 0,
                rule_count: 0,
                etag: None,
                last_error: None,
            });
            save_unlocked(profile_dir, &cfg)?;
        }
        AdblockApiRequest::RemoveSubscription { id } => {
            if !is_valid_sub_id(&id) {
                return Err("유효하지 않은 구독 ID입니다.".to_string());
            }
            let idx = cfg
                .subscriptions
                .iter()
                .position(|s| s.id == id)
                .ok_or_else(|| "삭제할 필터 구독을 찾을 수 없습니다.".to_string())?;
            if cfg.subscriptions[idx].builtin {
                return Err("기본 내장 구독은 삭제할 수 없습니다(비활성화만 가능).".to_string());
            }
            cfg.subscriptions.remove(idx);
            save_unlocked(profile_dir, &cfg)?;
            if let Ok(cache_path) = subscription_cache_path(profile_dir, &id) {
                let _ = fs::remove_file(cache_path);
            }
            eng.rebuild_from_cache(profile_dir, &cfg);
        }
        AdblockApiRequest::SetAutoUpdateHours { hours } => {
            if hours > 168 {
                return Err("자동 업데이트 주기는 0~168시간 사이여야 합니다.".to_string());
            }
            cfg.auto_update_hours = hours;
            save_unlocked(profile_dir, &cfg)?;
        }
    }

    let builtin_rule_count = BUILTIN_EASYLIST_BASELINE
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('!')
        })
        .count();

    Ok(json!({
        "ok": true,
        "enabled": cfg.enabled,
        "blocked_count": eng.blocked_count(),
        "builtin_rule_count": builtin_rule_count,
        "subscription_rule_count": eng.subscription_rule_count(),
        "auto_update_hours": cfg.auto_update_hours,
        "subscriptions": cfg.subscriptions,
        "custom_rules": cfg.custom_rules,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_trackers_respects_exceptions_third_party_and_internal_exemptions() {
        let eng = AdblockEngine::with_default_rules(true);
        assert!(matches!(
            eng.evaluate_request(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                Some("https://news.example.com/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request(
                "https://www.google-analytics.com/analytics.js",
                Some("https://example.org/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block { .. }
        ));
        // Same-site first-party request to rule with $third-party must be allowed
        assert_eq!(
            eng.evaluate_request(
                "https://www.google-analytics.com/analytics.js",
                Some("https://google-analytics.com/dashboard"),
                ResourceKind::Script
            ),
            FilterVerdict::Allow
        );
        // Internal Naru API & extension URLs are NEVER blocked even with aggressive custom rules
        eng.replace_custom_rules(vec![
            "||naru-api.localhost^".to_string(),
            "@@||ads.allowed.example^".to_string(),
            "||ads.allowed.example^".to_string(),
        ]);
        assert_eq!(
            eng.evaluate_request(
                "https://naru-api.localhost/v1/frame",
                Some("chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/frame-shell.html"),
                ResourceKind::Xhr
            ),
            FilterVerdict::Allow
        );
        assert!(matches!(
            eng.evaluate_request(
                "https://ads.allowed.example/banner.js",
                Some("https://site.test/"),
                ResourceKind::Script
            ),
            FilterVerdict::AllowByException { .. }
        ));

        // Phase 3 audit regressions:
        // 1) ||domain/path^ must block ONLY /ads^ and must NOT block unrelated paths on the same domain,
        //    and /ad^ separator must NOT block /admin.js.
        eng.replace_custom_rules(vec![
            "||shop.example/ads^".to_string(),
            "/ad^$script".to_string(),
            "||unsupported.example^$popup".to_string(),
            "||param.example^$removeparam=utm_source".to_string(),
            "@@||allowelem.example^$elemhide".to_string(),
            "|https://exact.start.example/tracker.js".to_string(),
        ]);
        assert!(matches!(
            eng.evaluate_request(
                "https://shop.example/ads/banner.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block { .. }
        ));
        assert_eq!(
            eng.evaluate_request(
                "https://shop.example/catalog/item.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Allow
        );
        assert_eq!(
            eng.evaluate_request(
                "https://docs.example/admin.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Allow
        );
        assert!(matches!(
            eng.evaluate_request(
                "https://docs.example/ad?v=1",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block { .. }
        ));
        // Unsupported options ($popup, $removeparam, $elemhide) must be ignored cleanly rather than broad-blocking.
        assert_eq!(
            eng.evaluate_request(
                "https://unsupported.example/app.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Allow
        );
        assert_eq!(
            eng.evaluate_request(
                "https://param.example/page.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Allow
        );
        assert!(matches!(
            eng.evaluate_request(
                "https://exact.start.example/tracker.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block { .. }
        ));

        // Phase 3 r2 audit regressions:
        // 1) >128 query tokens before `/ads/banner.js` must not bypass token_map
        // 2) `$match-case` honors case sensitivity
        // 3) >16 `domain=` entries do not drop the 17th+ `~exclusion`
        // 4) `||*.wild.example^` fails closed (rejected, not degraded to substring match)
        let mut ex_list = Vec::new();
        for i in 1..=18 {
            ex_list.push(format!("~allow{i}.example"));
        }
        eng.replace_custom_rules(vec![
            "/ads/banner.js".to_string(),
            "/CaseToken^$match-case".to_string(),
            format!("/domlimit.js$domain={}", ex_list.join("|")),
            "||*.wild.example^".to_string(),
        ]);
        let pad_tokens: Vec<String> = (0..140).map(|i| format!("tok{i}=val{i}")).collect();
        let padded_url = format!("https://pad.example/path?{}&next=/ads/banner.js", pad_tokens.join("&"));
        assert!(matches!(
            eng.evaluate_request(&padded_url, Some("https://news.example/"), ResourceKind::Script),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://case.example/CaseToken?1", Some("https://news.example/"), ResourceKind::Script),
            FilterVerdict::Block { .. }
        ));
        assert_eq!(
            eng.evaluate_request("https://case.example/casetoken?1", Some("https://news.example/"), ResourceKind::Script),
            FilterVerdict::Allow
        );
        assert_eq!(
            eng.evaluate_request("https://cdn.example/domlimit.js", Some("https://allow18.example/"), ResourceKind::Script),
            FilterVerdict::Allow
        );
        assert_eq!(
            eng.evaluate_request("https://other.example/wild.example/", Some("https://news.example/"), ResourceKind::Script),
            FilterVerdict::Allow
        );
    }

    #[test]
    fn compact_rules_preserve_anchor_case_and_badfilter_matching() {
        let eng = AdblockEngine::with_default_rules(true);
        let anchored = "||CompactAnchor.Example/Promo$script";
        let exact_case = "||Match-Case.Example/Exact$script,match-case";
        let document = "@@||Document-Case.Example/Safe$document,match-case";
        let tokenized = "/RoUtEd-Promo.$script";
        eng.replace_custom_rules(
            [
                anchored,
                exact_case,
                document,
                tokenized,
                "||empty-anchor.example$script",
                "||compact-disabled.example/Tracker$script,third-party",
                "||compact-disabled.example/tracker$THIRD-PARTY, BADFILTER, SCRIPT",
                "@@||compact-exception.example^$script",
                "@@||compact-exception.example^$BADFILTER, SCRIPT",
                "||compact-exception.example^$script",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        );

        let evaluate = |url, initiator| eng.evaluate_request(url, initiator, ResourceKind::Script);
        assert_eq!(
            evaluate("https://cdn.compactanchor.example/promo", None),
            FilterVerdict::Block {
                rule: anchored.to_owned(),
                surrogate: None,
            }
        );
        assert_eq!(
            evaluate("https://othercompactanchor.example/promo", None),
            FilterVerdict::Allow
        );
        assert_eq!(
            evaluate("https://request.example/routed-promo.js", None),
            FilterVerdict::Block {
                rule: tokenized.to_owned(),
                surrogate: None,
            }
        );
        assert_eq!(
            evaluate("https://match-case.example/Exact", None),
            FilterVerdict::Block {
                rule: exact_case.to_owned(),
                surrogate: None,
            }
        );
        assert_eq!(
            evaluate("https://match-case.example/exact", None),
            FilterVerdict::Allow
        );
        assert_eq!(
            evaluate(
                "https://empty-anchor.example/ads.js",
                Some("https://document-case.example/Safe")
            ),
            FilterVerdict::AllowByException {
                rule: document.to_owned(),
            }
        );
        assert!(matches!(
            evaluate(
                "https://empty-anchor.example/ads.js",
                Some("https://document-case.example/safe")
            ),
            FilterVerdict::Block { .. }
        ));
        assert_eq!(
            evaluate(
                "https://compact-disabled.example/tracker",
                Some("https://independent-site.test/")
            ),
            FilterVerdict::Allow
        );
        assert!(matches!(
            evaluate("https://compact-exception.example/ads.js", None),
            FilterVerdict::Block { .. }
        ));
    }

    #[test]
    fn sanitizes_cosmetic_selectors_against_css_injection() {
        assert!(sanitize_cosmetic_selector(".ad-slot").is_some());
        assert!(sanitize_cosmetic_selector("div > .banner").is_some());
        assert!(sanitize_cosmetic_selector("div[data-ad='1']").is_some());
        assert!(sanitize_cosmetic_selector("div[data-ad=\"unclosed").is_none());
        assert!(sanitize_cosmetic_selector("body{background:url(https://evil)}").is_none());
        assert!(sanitize_cosmetic_selector(".a; } body { color:red").is_none());
        assert!(sanitize_cosmetic_selector("div:-abp-contains(ad)").is_none());

        let eng = AdblockEngine::with_default_rules(true);
        let css = eng.cosmetic_hide_css_for_page("https://example.com/news");
        assert!(css.contains(".ad-banner"));
        assert!(css.contains("display: none !important"));
        assert!(eng
            .cosmetic_hide_css_for_page("https://naru-api.localhost/v1/state")
            .is_empty());
    }

    #[test]
    fn bench_adblock_1000_evals() {
        let eng = AdblockEngine::with_default_rules(true);
        let t0 = std::time::Instant::now();
        let mut blocked = 0usize;
        for i in 0..1000 {
            let url = if i % 4 == 0 {
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"
            } else {
                "https://docs.example.org/assets/app.js"
            };
            if matches!(
                eng.evaluate_request(url, Some("https://news.example.com/"), ResourceKind::Script),
                FilterVerdict::Block { .. }
            ) {
                blocked += 1;
            }
        }
        assert_eq!(blocked, 250);
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn subscription_ssrf_url_validation_cache_roundtrip_and_subframe_cosmetic_css() {
        // 1. SSRF URL validation rejects http, userinfo, localhost, and private IPs.
        assert!(validate_subscription_url("https://easylist.to/easylist/easylist.txt").is_ok());
        assert!(validate_subscription_url("http://easylist.to/easylist/easylist.txt").is_err());
        assert!(validate_subscription_url("https://user:pass@easylist.to/list.txt").is_err());
        assert!(validate_subscription_url("https://localhost/list.txt").is_err());
        assert!(validate_subscription_url("https://naru-api.localhost/v1/adblock").is_err());
        assert!(validate_subscription_url("https://127.0.0.1/list.txt").is_err());
        assert!(validate_subscription_url("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_subscription_url("https://192.168.1.10/list.txt").is_err());
        assert!(validate_subscription_url("https://[::1]/list.txt").is_err());

        // 2. Profile subscription catalog, custom add/remove, cache persistence, and >4096 rule capacity.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("Temp"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let profile = base.join(format!("naru-adblock-sub-{nanos}"));
        fs::create_dir_all(&profile).unwrap();

        let status = handle_request(&profile, br#"{"action":"get"}"#).unwrap();
        assert_eq!(status["subscriptions"].as_array().unwrap().len(), 4);
        assert_eq!(status["subscriptions"][0]["id"], "easylist");
        assert_eq!(status["subscriptions"][0]["enabled"], true);
        assert_eq!(status["subscriptions"][3]["id"], "ublock_filters");
        assert_eq!(status["subscriptions"][3]["enabled"], true);

        // Builtin cannot be removed, custom HTTPS subscription can be added and removed.
        assert!(handle_request(&profile, br#"{"action":"remove_subscription","id":"easylist"}"#).is_err());
        let added = handle_request(
            &profile,
            br#"{"action":"add_subscription","name":"My Filter","url":"https://filters.example.org/custom.txt"}"#,
        )
        .unwrap();
        let subs = added["subscriptions"].as_array().unwrap();
        assert_eq!(subs.len(), 5);
        let custom_id = subs[4]["id"].as_str().unwrap().to_string();

        // Populate cache for easylist with >4,500 lines and verify RuleSetIndex compiles past 4096 cap.
        let mut big_list = String::from("! Title: Test EasyList\n");
        for i in 0..4_500 {
            big_list.push_str(&format!("||tracker-{i}.example^\n"));
        }
        big_list.push_str("example.org##.promo-banner\n");
        big_list.push_str("parent.example#@#.ad-banner\n");
        save_subscription_cache(&profile, "easylist", &big_list).unwrap();
        handle_request(
            &profile,
            br#"{"action":"set_subscription_enabled","id":"easylist","enabled":true}"#,
        )
        .unwrap();

        let cfg = load_unlocked(&profile).unwrap();
        assert_eq!(load_active_subscription_text(&profile, &cfg).lines().count(), 4_502);
        let local_eng = AdblockEngine::with_default_rules(true);
        local_eng.rebuild_from_cache(&profile, &cfg);
        assert_eq!(local_eng.subscription_rule_count(), 4_502);
        assert!(matches!(
            local_eng.evaluate_request(
                "https://tracker-4499.example/pixel.js",
                Some("https://news.example/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block { .. }
        ));

        // 3. Subframe cosmetic CSS honors domain rules, main-frame #@# exceptions, and escapes </style>.
        let frame_css = local_eng.cosmetic_hide_css_for_frame(
            "https://sub.example.org/embed",
            Some("https://other.example/article"),
        );
        assert!(frame_css.contains(".promo-banner"));
        assert!(frame_css.contains(".ad-banner"));

        let excepted_sub_css = local_eng.cosmetic_hide_css_for_frame(
            "https://sub.example.org/embed",
            Some("https://parent.example/home"),
        );
        assert!(excepted_sub_css.contains(".promo-banner"));
        assert!(!excepted_sub_css.contains(".ad-banner"));

        assert!(local_eng
            .cosmetic_hide_css_for_frame(
                "https://example.org/embed",
                Some("chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/frame-shell.html")
            )
            .is_empty());

        let js = build_cosmetic_inject_js(".ad-slot { display: none !important; }").unwrap();
        assert!(js.contains("__naru_adblock_cosmetic"));
        assert!(js.contains("textContent"));
        assert!(js.contains("querySelector('style#__naru_adblock_cosmetic"));
        assert!(!js.contains("innerHTML"));
        assert!(build_cosmetic_inject_js("").is_none());

        // 4. Regression checks from Neon High audit:
        //    chrome-untrusted://, view-source:, non-canonical loopback IPs exempt;
        //    +js / :has-text / /* rejected; ~domain##sel global + exception; save >512KiB rejected.
        assert!(!is_http_or_https_web_url("chrome-untrusted://terminal/"));
        assert!(!is_http_or_https_web_url("view-source:https://example.com/"));
        assert!(!is_http_or_https_web_url("https://127.0.0.2/"));
        assert!(!is_http_or_https_web_url("https://[0:0:0:0:0:0:0:1]/"));
        assert!(!is_http_or_https_web_url("https://[::ffff:127.0.0.1]/"));
        assert!(is_http_or_https_web_url("https://example.com/news"));
        assert!(sanitize_cosmetic_selector("+js(set-constant, x, true)").is_none());
        assert!(sanitize_cosmetic_selector("div:has-text(Sponsored)").is_none());
        assert!(sanitize_cosmetic_selector("div /* unclosed").is_none());
        assert!(sanitize_cosmetic_selector("> .ad").is_none());

        let neg_eng = AdblockEngine::with_default_rules(false);
        neg_eng.set_enabled(true);
        neg_eng.rebuild_rules(
            vec![
                "~allow.example##.neg-ad".to_string(),
                "example.com#?#div:-abp-has(ad)".to_string(),
            ],
            Vec::new(),
        );
        assert_eq!(
            neg_eng.evaluate_request("https://cdn.example/abp.js", Some("https://example.com/"), ResourceKind::Script),
            FilterVerdict::Allow
        );
        assert!(neg_eng
            .cosmetic_hide_css_for_frame("https://blocked.example/", None)
            .contains(".neg-ad"));
        assert!(!neg_eng
            .cosmetic_hide_css_for_frame("https://allow.example/", None)
            .contains(".neg-ad"));

        // Byte budget ensures output never silently exceeds MAX_COSMETIC_INJECT_BYTES.
        let big_cosmetic: Vec<String> = (0..1500)
            .map(|i| format!("##.very-long-advertisement-slot-container-selector-{i:04}-{}", "x".repeat(180)))
            .collect();
        let big_eng = AdblockEngine::with_default_rules(true);
        big_eng.rebuild_rules(big_cosmetic, Vec::new());
        let budgeted_css = big_eng.cosmetic_hide_css_for_frame("https://example.org/", None);
        assert!(!budgeted_css.is_empty());
        assert!(budgeted_css.len() <= MAX_COSMETIC_INJECT_BYTES);
        assert!(build_cosmetic_inject_js(&budgeted_css).is_some());

        handle_request(
            &profile,
            &serde_json::to_vec(&json!({"action":"remove_subscription","id":custom_id})).unwrap(),
        )
        .unwrap();
        let _ = fs::remove_dir_all(&profile);
    }

    #[test]
    fn korean_ads_surrogates_important_badfilter_document_exceptions_and_migration() {
        let eng = AdblockEngine::with_default_rules(true);

        // 1. Out-of-the-box Korean + global networks & safe surrogates
        assert_eq!(
            eng.evaluate_request(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                Some("https://blog.example.kr/post"),
                ResourceKind::Script
            ),
            FilterVerdict::Block {
                rule: "||pagead2.googlesyndication.com/pagead/js/adsbygoogle.js$script,redirect=googlesyndication_adsbygoogle.js".to_string(),
                surrogate: Some(SurrogateKind::AdsByGoogle),
            }
        );
        assert!(matches!(
            eng.evaluate_request(
                "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
                Some("https://news.example.kr/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block {
                surrogate: Some(SurrogateKind::GoogleTagServicesGpt),
                ..
            }
        ));
        assert!(matches!(
            eng.evaluate_request(
                "https://siape.veta.naver.com/fxshow?su=SU123",
                Some("https://www.naver.com/"),
                ResourceKind::SubDocument
            ),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request(
                "https://t1.daumcdn.net/kas/static/ba.min.js",
                Some("https://cafe.daum.net/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block {
                surrogate: Some(SurrogateKind::NoopJs),
                ..
            }
        ));
        assert!(matches!(
            eng.evaluate_request(
                "https://ads-partners.coupang.com/widgets.html",
                Some("https://community.example.kr/"),
                ResourceKind::SubDocument
            ),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request(
                "https://static.dable.io/dist/plugin.min.js",
                Some("https://press.example.kr/"),
                ResourceKind::Script
            ),
            FilterVerdict::Block {
                surrogate: Some(SurrogateKind::NoopJs),
                ..
            }
        ));
        let yt_css = eng.cosmetic_hide_css_for_page("https://www.youtube.com/watch?v=123");
        assert!(yt_css.contains("ytd-ad-slot-renderer"));
        let naver_css = eng.cosmetic_hide_css_for_page("https://www.naver.com/");
        assert!(naver_css.contains("#veta_top"));

        // 2. $important overrides normal @@, $badfilter cancels targeted rule, $ping/$fetch/$object/$websocket/$frame/$css work
        eng.replace_custom_rules(vec![
            "@@||imp.example^".to_string(),
            "||imp.example^$important".to_string(),
            "||bad.example/ad.js$script".to_string(),
            "||bad.example/ad.js$script,badfilter".to_string(),
            "||trk.example/beacon$ping".to_string(),
            "||api.example/ad$fetch".to_string(),
            "||ws.example/track$websocket".to_string(),
            "||frm.example/slot$frame".to_string(),
            "||cdn.example/ad.css$css".to_string(),
            "||obj.example/swf$object".to_string(),
            "||redir.example/pixel$image,redirect=1x1.gif".to_string(),
        ]);
        assert!(matches!(
            eng.evaluate_request("https://imp.example/a.js", Some("https://site.test/"), ResourceKind::Script),
            FilterVerdict::Block { .. }
        ));
        assert_eq!(
            eng.evaluate_request("https://bad.example/ad.js", Some("https://site.test/"), ResourceKind::Script),
            FilterVerdict::Allow
        );
        assert!(matches!(
            eng.evaluate_request("https://trk.example/beacon", Some("https://site.test/"), ResourceKind::Ping),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://api.example/ad", Some("https://site.test/"), ResourceKind::Xhr),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://ws.example/track", Some("https://site.test/"), ResourceKind::WebSocket),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://frm.example/slot", Some("https://site.test/"), ResourceKind::SubDocument),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://cdn.example/ad.css", Some("https://site.test/"), ResourceKind::Stylesheet),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://obj.example/swf", Some("https://site.test/"), ResourceKind::Object),
            FilterVerdict::Block { .. }
        ));
        assert!(matches!(
            eng.evaluate_request("https://redir.example/pixel", Some("https://site.test/"), ResourceKind::Image),
            FilterVerdict::Block { surrogate: Some(SurrogateKind::BlankGif), .. }
        ));

        // 3. $document, $elemhide, $generichide exceptions
        eng.replace_custom_rules(vec![
            "@@||docallow.example^$document".to_string(),
            "@@||elemallow.example^$elemhide".to_string(),
            "@@||genallow.example^$generichide".to_string(),
            "genallow.example##.site-specific-ad".to_string(),
            "||third.example/ad.js$script".to_string(),
        ]);
        assert!(matches!(
            eng.evaluate_request(
                "https://third.example/ad.js",
                Some("https://docallow.example/article"),
                ResourceKind::Script
            ),
            FilterVerdict::AllowByException { .. }
        ));
        assert!(eng.cosmetic_hide_css_for_page("https://docallow.example/article").is_empty());
        assert!(eng.cosmetic_hide_css_for_page("https://elemallow.example/article").is_empty());
        let gen_css = eng.cosmetic_hide_css_for_page("https://genallow.example/article");
        assert!(gen_css.contains(".site-specific-ad"));
        assert!(!gen_css.contains(".ad-banner"));

        // 4. Legacy v1 untouched config migrates to v2 with defaults enabled; explicit user disable is preserved.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("Temp"))
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let prof = base.join(format!("naru-adblock-mig-{nanos}"));
        fs::create_dir_all(prof.join("naru")).unwrap();
        let v1_untouched = serde_json::json!({
            "version": 1,
            "enabled": true,
            "custom_rules": [],
            "subscriptions": [
                { "id": "easylist", "name": "EasyList", "url": "https://easylist.to/easylist/easylist.txt", "enabled": false, "builtin": true, "last_updated_ms": 0, "rule_count": 0 }
            ],
            "auto_update_hours": 24
        });
        fs::write(prof.join("naru").join(ADBLOCK_PREFS_FILE), serde_json::to_vec(&v1_untouched).unwrap()).unwrap();
        let migrated = load_unlocked(&prof).unwrap();
        assert_eq!(migrated.version, 2);
        assert!(migrated.subscriptions.iter().all(|s| s.enabled));
        assert!(migrated.subscriptions.iter().any(|s| s.id == "ublock_filters"));

        let v2_disabled = AdblockConfig {
            version: 2,
            enabled: true,
            custom_rules: Vec::new(),
            subscriptions: migrated
                .subscriptions
                .into_iter()
                .map(|mut s| { s.enabled = false; s })
                .collect(),
            auto_update_hours: 24,
        };
        save_unlocked(&prof, &v2_disabled).unwrap();
        let loaded_v2 = load_unlocked(&prof).unwrap();
        assert!(loaded_v2.subscriptions.iter().all(|s| !s.enabled));
        let _ = fs::remove_dir_all(&prof);
    }

    #[test]
    fn bench_adblock_30k_rules_fast() {
        let mut big = Vec::with_capacity(30_000);
        for i in 0..30_000 {
            big.push(format!("||adnode-{i}.example^$third-party"));
        }
        let eng = AdblockEngine::with_default_rules(true);
        eng.rebuild_rules(big, Vec::new());
        let t0 = std::time::Instant::now();
        let mut hits = 0usize;
        for i in 0..1000 {
            let url = if i % 2 == 0 {
                "https://adnode-29999.example/slot.js"
            } else {
                "https://clean.example/main.js"
            };
            if matches!(eng.evaluate_request(url, Some("https://site.test/"), ResourceKind::Script), FilterVerdict::Block { .. }) {
                hits += 1;
            }
        }
        assert_eq!(hits, 500);
        assert!(t0.elapsed() < std::time::Duration::from_millis(500));
    }

    #[test]
    fn youtube_ad_blocking_prunes_json_watch_html_surrogates_and_guard() {
        let eng = AdblockEngine::with_default_rules(true);

        // 1. ad_break & tracking endpoints return clean surrogates, googlevideo is never blocked
        assert_eq!(
            eng.evaluate_request(
                "https://www.youtube.com/youtubei/v1/ad_break?prettyPrint=false",
                Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                ResourceKind::Xhr
            ),
            FilterVerdict::Block {
                rule: "||youtube.com/youtubei/v1/ad_break^$xhr,redirect=noopjson".to_string(),
                surrogate: Some(SurrogateKind::NoopJson),
            }
        );
        assert_eq!(SurrogateKind::NoopJson.payload().1, b"{}");
        assert_eq!(
            eng.evaluate_request(
                "https://rr1---sn-n3cgv5qc.googlevideo.com/videoplayback?id=123",
                Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                ResourceKind::Xhr
            ),
            FilterVerdict::Allow
        );

        // 2. youtube_filter_target detection & $document exemption
        assert_eq!(
            eng.youtube_filter_target(
                "https://www.youtube.com/youtubei/v1/player?key=abc",
                Some("https://www.youtube.com/watch?v=abc"),
                ResourceKind::Xhr
            ),
            Some(YoutubeFilterTarget::PlayerJson)
        );
        assert_eq!(
            eng.youtube_filter_target(
                "https://www.youtube.com/watch?v=abc&t=10s",
                None,
                ResourceKind::Document
            ),
            Some(YoutubeFilterTarget::WatchHtml)
        );
        assert_eq!(
            eng.youtube_filter_target(
                "https://music.youtube.com/youtubei/v1/browse",
                Some("https://music.youtube.com/"),
                ResourceKind::Xhr
            ),
            None
        );

        // 3. prune_youtube_player_json strips top-level, nested Shorts playerResponse, and enforcement UI
        let player_json = serde_json::json!({
            "videoDetails": { "videoId": "abc123", "title": "Clean Video" },
            "adPlacements": [{ "adPlacementRenderer": {} }],
            "playerAds": [{ "playerLegacyDesktopWatchAdsRenderer": {} }],
            "adSlots": [{ "adSlotRenderer": {} }],
            "adBreakHeartbeatParams": "secret",
            "auxiliaryUi": {
                "messageRenderers": {
                    "bkaEnforcementMessageViewModel": { "text": "block" },
                    "keepMe": true
                }
            }
        });
        let pruned_bytes = prune_youtube_player_json(&serde_json::to_vec(&player_json).unwrap())
            .expect("should prune ad fields");
        let pruned_val: serde_json::Value = serde_json::from_slice(&pruned_bytes).unwrap();
        assert!(pruned_val.get("adPlacements").is_none());
        assert!(pruned_val.get("playerAds").is_none());
        assert!(pruned_val.get("adSlots").is_none());
        assert!(pruned_val.get("adBreakHeartbeatParams").is_none());
        assert!(pruned_val["auxiliaryUi"]["messageRenderers"]["bkaEnforcementMessageViewModel"].is_null());
        assert_eq!(pruned_val["auxiliaryUi"]["messageRenderers"]["keepMe"], true);
        assert_eq!(pruned_val["videoDetails"]["videoId"], "abc123");

        let clean_json = serde_json::to_vec(&serde_json::json!({ "videoDetails": { "videoId": "ok" } })).unwrap();
        assert!(prune_youtube_player_json(&clean_json).is_none());

        // 4. prune_youtube_watch_html safely rewrites inline ytInitialPlayerResponse and escapes </script>
        let watch_html = br#"<!doctype html><html><script>var ytInitialPlayerResponse = {"videoDetails":{"title":"Test </script> Title"},"adPlacements":[{"x":1}],"playerAds":[{"y":2}]};var other=1;</script></html>"#;
        let pruned_html = prune_youtube_watch_html(watch_html).expect("should prune watch html");
        let html_str = String::from_utf8(pruned_html).unwrap();
        assert!(!html_str.contains("adPlacements"));
        assert!(!html_str.contains("playerAds"));
        assert!(html_str.contains("Test \\u003c/script> Title"));
        assert!(html_str.contains(";var other=1;</script></html>"));

        // 5. Ad guard JS respects host and @@$document allowlists
        assert!(eng
            .youtube_ad_guard_js_for_frame("https://www.youtube.com/watch?v=1", None)
            .is_some());
        assert!(eng
            .youtube_ad_guard_js_for_frame("https://example.org/watch?v=1", None)
            .is_none());
        eng.replace_custom_rules(vec!["@@||www.youtube.com^$document".to_string()]);
        assert_eq!(
            eng.youtube_filter_target(
                "https://www.youtube.com/watch?v=abc",
                None,
                ResourceKind::Document
            ),
            None
        );
        assert!(eng
            .youtube_ad_guard_js_for_frame("https://www.youtube.com/watch?v=abc", None)
            .is_none());
    }
}
