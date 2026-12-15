//! Profile discovery for the combined installed-browser import page.

use crate::{
    browser_site_perms::{
        normalize_web_origin, BrowserPermissionKind, SitePermissionDecision, SitePermissionStore,
    },
    installed_bookmarks::{self, Roots},
    installed_history,
    installed_permissions::{
        self, is_whitelisted_import_permission, MAX_IMPORT_PERMISSION_RULES,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_REQUEST_BYTES: usize = 256 * 1024;
const MAX_QUERY_REQUEST_BYTES: usize = 2048;
const BAD_REQUEST: &str = "잘못된 브라우저 가져오기 요청입니다.";
const STALE_SOURCE: &str = "선택한 가져오기 원본을 찾을 수 없습니다. 목록을 다시 불러오세요.";
const MISSING_PROFILE_DIR: &str = "나루 프로필 경로가 없어 사이트 권한을 적용할 수 없습니다.";
const MISMATCHED_RULES: &str =
    "요청한 사이트 권한이 원본 브라우저 설정과 일치하지 않습니다. 목록을 다시 불러오세요.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionRuleSelection {
    origin: String,
    permission: BrowserPermissionKind,
    decision: SitePermissionDecision,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {},
    ReadBookmarks {
        profile: String,
        id: String,
    },
    ReadHistory {
        profile: String,
    },
    ReadPermissions {
        profile: String,
    },
    ApplyPermissions {
        profile: String,
        rules: Vec<PermissionRuleSelection>,
    },
}

#[derive(Serialize)]
struct Bookmark {
    id: String,
    label: String,
    kind: &'static str,
}

#[derive(Serialize)]
struct Profile {
    id: String,
    label: String,
    bookmarks: Vec<Bookmark>,
    history: bool,
    permissions: bool,
}

impl Profile {
    fn new(id: &str, label: String) -> Self {
        Self {
            id: id.to_owned(),
            label,
            bookmarks: Vec::new(),
            history: false,
            permissions: false,
        }
    }
}

pub fn handle(body: &[u8]) -> Result<Value, String> {
    dispatch(
        &installed_bookmarks::roots(),
        &installed_history::roots(),
        None,
        body,
    )
}

pub fn handle_with_profile(profile_dir: &Path, body: &[u8]) -> Result<Value, String> {
    dispatch(
        &installed_bookmarks::roots(),
        &installed_history::roots(),
        Some(profile_dir),
        body,
    )
}

fn dispatch(
    bookmark_roots: &Roots,
    history_roots: &Roots,
    naru_profile_dir: Option<&Path>,
    body: &[u8],
) -> Result<Value, String> {
    if body.len() > MAX_REQUEST_BYTES {
        return Err(BAD_REQUEST.into());
    }
    let req: Request = serde_json::from_slice(body).map_err(|_| BAD_REQUEST)?;
    if !matches!(req, Request::ApplyPermissions { .. }) && body.len() > MAX_QUERY_REQUEST_BYTES {
        return Err(BAD_REQUEST.into());
    }
    let mut reply = match req {
        Request::List {} => list(bookmark_roots, history_roots),
        Request::ReadBookmarks { profile, id } => {
            let listed = installed_bookmarks::discover(bookmark_roots);
            if !listed.sources.iter().any(|source| {
                source.id == id && source.profile().is_some_and(|(owner, _)| owner == profile)
            }) {
                return Err(STALE_SOURCE.into());
            }
            installed_bookmarks::read(bookmark_roots, &id)?
        }
        Request::ReadHistory { profile } => {
            let (sources, _) = installed_history::discover(history_roots);
            if !sources.iter().any(|source| source.id == profile) {
                return Err(STALE_SOURCE.into());
            }
            installed_history::read_preview(history_roots, &profile)?
        }
        Request::ReadPermissions { profile } => {
            let (sources, _) = installed_permissions::discover(history_roots);
            if !sources.iter().any(|source| source.id == profile) {
                return Err(STALE_SOURCE.into());
            }
            let mut preview = installed_permissions::read_preview(history_roots, &profile)
                .map_err(str::to_owned)?;
            if let Some(dir) = naru_profile_dir {
                let store = SitePermissionStore::load(dir);
                for rule in &mut preview.rules {
                    rule.already_exists =
                        store.decision(&rule.origin, rule.permission) != SitePermissionDecision::Ask;
                }
            }
            serde_json::to_value(&preview).map_err(|_| BAD_REQUEST.to_owned())?
        }
        Request::ApplyPermissions { profile, rules } => {
            let Some(dir) = naru_profile_dir else {
                return Err(MISSING_PROFILE_DIR.into());
            };
            if rules.is_empty() || rules.len() > MAX_IMPORT_PERMISSION_RULES {
                return Err(BAD_REQUEST.into());
            }
            let (sources, _) = installed_permissions::discover(history_roots);
            if !sources.iter().any(|source| source.id == profile) {
                return Err(STALE_SOURCE.into());
            }
            let mut normalized = Vec::with_capacity(rules.len());
            let mut seen = HashSet::with_capacity(rules.len());
            for item in rules {
                if !is_whitelisted_import_permission(item.permission)
                    || item.decision == SitePermissionDecision::Ask
                {
                    return Err(BAD_REQUEST.into());
                }
                let norm = normalize_web_origin(&item.origin).map_err(|_| BAD_REQUEST.to_owned())?;
                if !seen.insert((norm.clone(), item.permission)) {
                    return Err(BAD_REQUEST.into());
                }
                normalized.push((norm, item.permission, item.decision));
            }
            // Fail-closed dual verification: parse ONLY Preferences whitelist rules without
            // re-scanning encrypted SQLite stores, then commit atomically under profile lock.
            let source_rules = installed_permissions::read_preferences_only(history_roots, &profile)
                .map_err(str::to_owned)?;
            let source_map: BTreeMap<(String, BrowserPermissionKind), SitePermissionDecision> =
                source_rules
                    .into_iter()
                    .map(|r| ((r.origin, r.permission), r.decision))
                    .collect();
            for (origin, permission, decision) in &normalized {
                if source_map.get(&(origin.clone(), *permission)) != Some(decision) {
                    return Err(MISMATCHED_RULES.into());
                }
            }
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let outcome = SitePermissionStore::import_batch_atomic(dir, &normalized, now_ms)?;
            json!({
                "applied": true,
                "added": outcome.added,
                "skipped_existing": outcome.skipped_existing,
            })
        }
    };
    reply["ok"] = json!(true);
    Ok(reply)
}

fn list(bookmark_roots: &Roots, history_roots: &Roots) -> Value {
    let bookmarks = installed_bookmarks::discover(bookmark_roots);
    let (histories, histories_truncated) = installed_history::discover(history_roots);
    let (permissions, perms_truncated) = installed_permissions::discover(history_roots);
    let mut profiles = BTreeMap::new();
    for source in bookmarks.sources {
        let Some((id, label)) = source.profile() else {
            continue;
        };
        let profile = profiles
            .entry(id.to_owned())
            .or_insert_with(|| Profile::new(id, label));
        profile.bookmarks.push(Bookmark {
            id: source.id,
            label: source.label,
            kind: source.kind,
        });
    }
    for source in histories {
        let profile = profiles
            .entry(source.id.clone())
            .or_insert_with(|| Profile::new(&source.id, source.label));
        profile.history = true;
    }
    for source in permissions {
        let profile = profiles
            .entry(source.id.clone())
            .or_insert_with(|| Profile::new(&source.id, source.label));
        profile.permissions = true;
    }
    json!({
        "profiles": profiles.into_values().collect::<Vec<_>>(),
        "truncated": bookmarks.truncated || histories_truncated || perms_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::test_support::TestDir;
    use std::{fs, path::Path};

    #[test]
    fn groups_sources_by_profile_and_reads_only_the_selected_backup() {
        fn put(root: &Path, relative: &str, bytes: &[u8]) {
            let file = root.join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, bytes).unwrap();
        }

        let dir = TestDir::new();
        let local = dir.path().join("Local");
        let roaming = dir.path().join("Roaming");
        put(
            &local,
            "Google/Chrome/User Data/Default/Bookmarks",
            b"chrome",
        );
        put(
            &local,
            "Google/Chrome/User Data/Default/History",
            b"metadata only",
        );
        put(
            &local,
            "Google/Chrome Beta/User Data/Default/Bookmarks",
            b"beta",
        );
        put(
            &local,
            "Microsoft/Edge/User Data/Default/History",
            b"metadata only",
        );
        put(
            &roaming,
            "Mozilla/Firefox/Profiles/p1/places.sqlite",
            b"metadata only",
        );
        for (profile, day, bytes) in [
            ("p1", "09", b"old"),
            ("p1", "10", b"new"),
            ("p2", "09", b"p 2"),
        ] {
            put(
                &roaming,
                &format!("Mozilla/Firefox/Profiles/{profile}/bookmarkbackups/bookmarks-2026-11-{day}.json"),
                bytes,
            );
        }
        let roots = Roots {
            local: Some(local),
            roaming: Some(roaming),
        };
        let request = |body: Value| dispatch(&roots, &roots, None, body.to_string().as_bytes());
        let listed = request(json!({ "op": "list" })).unwrap();
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["truncated"], false);
        let profiles: BTreeMap<_, _> = listed["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|profile| (profile["id"].as_str().unwrap(), profile))
            .collect();
        let chrome = "chromium/chrome/Default";
        let beta = "chromium/chrome-beta/Default";
        let edge = "chromium/edge/Default";
        assert_eq!(profiles.len(), 5);
        assert_eq!(profiles[chrome]["label"], "Chrome · Default");
        assert_eq!(profiles[chrome]["history"], true);
        assert_eq!(profiles[chrome]["bookmarks"][0]["id"], chrome);
        assert_eq!(profiles[beta]["history"], false);
        assert_eq!(profiles[beta]["bookmarks"][0]["id"], beta);
        assert_eq!(profiles[edge]["history"], true);
        assert_eq!(profiles[edge]["bookmarks"], json!([]));
        let newest = "firefox/p1/bookmarks-2026-11-10.json";
        let older = "firefox/p1/bookmarks-2026-11-09.json";
        assert_eq!(profiles["firefox/p1"]["history"], true);
        assert_eq!(
            profiles["firefox/p1"]["bookmarks"],
            json!([
                { "id": newest, "label": "Firefox 북마크 백업 · p1 · 2026-11-10", "kind": "firefox" },
                { "id": older, "label": "Firefox 북마크 백업 · p1 · 2026-11-09", "kind": "firefox" }
            ])
        );
        assert_eq!(profiles["firefox/p2"]["history"], false);
        let read =
            |profile, id| request(json!({ "op": "read_bookmarks", "profile": profile, "id": id }));
        assert_eq!(
            read("firefox/p1", older).unwrap(),
            json!({
                "ok": true, "kind": "firefox", "label": "Firefox 북마크 백업 · p1 · 2026-11-09", "base64": "b2xk"
            })
        );
        assert_eq!(read("firefox/p2", older).unwrap_err(), STALE_SOURCE);
        assert_eq!(read(beta, chrome).unwrap_err(), STALE_SOURCE);
        assert_eq!(
            read(chrome, "C:/Users/x/Bookmarks").unwrap_err(),
            STALE_SOURCE
        );
        assert_eq!(
            request(json!({ "op": "read_history", "profile": beta })).unwrap_err(),
            STALE_SOURCE
        );
        assert_eq!(
            dispatch(&roots, &roots, None, br#"{"op":"list","path":"C:/x"}"#).unwrap_err(),
            BAD_REQUEST
        );
        assert_eq!(
            request(json!({ "op": "read_history", "profile": edge, "path": "C:/x" })).unwrap_err(),
            BAD_REQUEST
        );
    }

    #[test]
    fn lists_reads_and_validates_apply_permissions_fail_closed() {
        let dir = TestDir::new();
        let local = dir.path().join("Local");
        let roaming = dir.path().join("Roaming");
        let naru_profile = crate::installed_history::canonical_ntfs_temp_dir()
            .unwrap()
            .join(format!("naru-bi-perm-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&naru_profile).unwrap();

        let pdir = local.join("Google/Chrome/User Data/Default");
        fs::create_dir_all(&pdir).unwrap();
        fs::write(
            pdir.join("Preferences"),
            br#"{
                "account_info": [{"email": "private@example.com"}],
                "profile": {
                    "content_settings": {
                        "exceptions": {
                            "notifications": {
                                "https://news.example,*": {"setting": 1},
                                "https://naru-api.localhost,*": {"setting": 1}
                            },
                            "popups": {
                                "https://ads.example,*": {"setting": 1}
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let mut pre_store = SitePermissionStore::load(&naru_profile);
        pre_store
            .set(
                "https://already.example",
                BrowserPermissionKind::Camera,
                SitePermissionDecision::Block,
                1,
            )
            .unwrap();

        let roots = Roots {
            local: Some(local),
            roaming: Some(roaming),
        };
        let listed = dispatch(
            &roots,
            &roots,
            Some(&naru_profile),
            br#"{"op":"list"}"#,
        )
        .unwrap();
        assert_eq!(listed["profiles"][0]["permissions"], true);

        let read_res = dispatch(
            &roots,
            &roots,
            Some(&naru_profile),
            br#"{"op":"read_permissions","profile":"chromium/chrome/Default"}"#,
        )
        .unwrap();
        assert_eq!(read_res["rules"].as_array().unwrap().len(), 1);
        assert_eq!(read_res["rules"][0]["origin"], "https://news.example");
        assert_eq!(read_res["rules"][0]["permission"], "notifications");
        assert_eq!(read_res["rules"][0]["decision"], "allow");
        assert_eq!(read_res["rules"][0]["already_exists"], false);

        // Reject query > 2048 bytes.
        let oversized_query = format!(r#"{{"op":"list"{}}}"#, " ".repeat(MAX_QUERY_REQUEST_BYTES));
        assert!(dispatch(&roots, &roots, Some(&naru_profile), oversized_query.as_bytes()).is_err());

        // Reject non-whitelisted / forged / Ask rules.
        for bad_req in [
            json!({"op":"apply_permissions","profile":"chromium/chrome/Default","rules":[]}),
            json!({"op":"apply_permissions","profile":"chromium/chrome/Default","rules":[
                {"origin":"https://ads.example","permission":"popups","decision":"allow"}
            ]}),
            json!({"op":"apply_permissions","profile":"chromium/chrome/Default","rules":[
                {"origin":"https://forged.example","permission":"notifications","decision":"allow"}
            ]}),
            json!({"op":"apply_permissions","profile":"chromium/chrome/Default","rules":[
                {"origin":"https://news.example","permission":"notifications","decision":"block"}
            ]}),
            json!({"op":"apply_permissions","profile":"chromium/chrome/Default","rules":[
                {"origin":"https://news.example","permission":"notifications","decision":"ask"}
            ]}),
        ] {
            assert!(
                dispatch(&roots, &roots, Some(&naru_profile), bad_req.to_string().as_bytes())
                    .is_err(),
                "must reject {bad_req}"
            );
        }

        // Apply verified whitelist rule atomically.
        let ok_req = json!({
            "op": "apply_permissions",
            "profile": "chromium/chrome/Default",
            "rules": [
                {"origin":"https://news.example","permission":"notifications","decision":"allow"}
            ]
        });
        let applied = dispatch(
            &roots,
            &roots,
            Some(&naru_profile),
            ok_req.to_string().as_bytes(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["added"], 1);
        assert_eq!(applied["skipped_existing"], 0);

        let reread = dispatch(
            &roots,
            &roots,
            Some(&naru_profile),
            br#"{"op":"read_permissions","profile":"chromium/chrome/Default"}"#,
        )
        .unwrap();
        assert_eq!(reread["rules"][0]["already_exists"], true);

        let _ = fs::remove_dir_all(&naru_profile);
    }
}
