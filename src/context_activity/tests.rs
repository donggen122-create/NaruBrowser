use super::*;

struct Sandbox {
    root: PathBuf,
    owner: String,
}

impl Sandbox {
    fn new() -> Self {
        let id = Uuid::new_v4();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("context-activity-tests")
            .join(id.to_string());
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            owner: format!("Global\\Naru.ContextActivity.Test.{id}"),
        }
    }

    fn open(&self, profile: &str) -> Arc<Service> {
        open_named(&self.root.join(profile), &self.owner)
    }

    fn file(&self, profile: &str) -> PathBuf {
        self.root
            .join(profile)
            .join("naru")
            .join("context-activity.json")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for profile in ["a", "b"] {
            let path = self.file(profile);
            let _ = fs::remove_file(path);
            let _ = fs::remove_dir(self.root.join(profile).join("naru"));
            let _ = fs::remove_dir(self.root.join(profile));
        }
        let _ = fs::remove_dir(&self.root);
    }
}

fn settings(service: &Service, request: Value) -> Result<Value, String> {
    service.settings(&serde_json::to_vec(&request).unwrap())
}

fn view(service: &Service) -> Value {
    settings(service, json!({"op": "view"})).unwrap()
}

fn configure(
    service: &Service,
    revision: &Value,
    domains: &[&str],
    days: u32,
) -> Result<Value, String> {
    settings(
        service,
        json!({
            "op": "configure", "revision": revision, "domains": domains, "apps": [], "retention_days": days,
        }),
    )
}

fn observe(service: &Service, revision: &Value, domain: Option<&str>) -> bool {
    let request = json!({"op": "observe", "revision": revision, "domain": domain});
    service
        .worker(&serde_json::to_vec(&request).unwrap())
        .unwrap()["accepted"]
        .as_bool()
        .unwrap()
}

fn delete(service: &Service, revision: &Value, range: &str) -> Value {
    settings(
        service,
        json!({"op": "delete", "revision": revision, "range": range}),
    )
    .unwrap()
}

#[cfg(windows)]
fn enable(service: &Service, revision: &Value, enabled: bool) -> Result<Value, String> {
    settings(
        service,
        json!({"op": "set_enabled", "revision": revision, "enabled": enabled}),
    )
}

fn entry(day: u64, domain: &str, count: u32) -> Day {
    Day {
        day,
        entries: vec![Entry {
            kind: Kind::Domain,
            name: domain.into(),
            count,
        }],
    }
}

#[test]
fn requires_opt_in_and_canonical_rules() {
    let sandbox = Sandbox::new();
    let service = sandbox.open("a");
    let initial = view(&service);
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["collecting"], false);
    assert_eq!(initial["retention_days"], 7);
    assert!(!sandbox.file("a").exists());

    for rejected in [
        "*.example.com",
        "example.com/path",
        "example.com:8080",
        "user@example.com",
        "https://example.com",
        "127.1",
        "example..com",
        "éxample.com",
    ] {
        assert!(configure(&service, &initial["revision"], &[rejected], 7).is_err());
    }
    for rejected in [
        "C:\\Editor.exe",
        "Editor",
        "word?.exe",
        "chrome.exe",
        "naru-cef.exe",
    ] {
        assert!(allowed_app(rejected).is_none());
    }
    assert_eq!(
        allowed_app(" My Editor.EXE ").as_deref(),
        Some("my editor.exe")
    );
    assert!(configure(&service, &initial["revision"], &["example.com"], 5).is_err());
    assert!(!sandbox.file("a").exists());

    let configured = configure(
        &service,
        &initial["revision"],
        &["Example.COM. ", "127.0.0.1", "localhost"],
        7,
    )
    .unwrap();
    assert_eq!(
        configured["domains"],
        json!(["127.0.0.1", "example.com", "localhost"])
    );
    assert_ne!(configured["revision"], initial["revision"]);
    assert_eq!(configured["collecting"], false);
    assert!(!observe(
        &service,
        &configured["revision"],
        Some("example.com")
    ));
    assert_eq!(
        service.worker(br#"{"op":"policy"}"#).unwrap()["domains"],
        json!([])
    );
    assert_eq!(view(&service)["days"], json!([]));
    assert!(configure(&service, &initial["revision"], &["old.example.com"], 7).is_err());
}

#[test]
fn corrupted_file_is_preserved_and_fails_closed() {
    let sandbox = Sandbox::new();
    let path = sandbox.file("a");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = b"{\"enabled\":true,\"domains\":[\"example.com/private?q=1\"]}";
    fs::write(&path, bytes).unwrap();
    let service = sandbox.open("a");
    let status = view(&service);
    assert_eq!(status["error"], INVALID_FILE);
    assert_eq!(status["enabled"], false);
    assert_eq!(status["collecting"], false);
    assert!(configure(&service, &status["revision"], &["example.com"], 7).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn retention_prunes_load_view_and_writes() {
    let sandbox = Sandbox::new();
    let path = sandbox.file("a");
    let today = utc_day();
    let mut data = Stored {
        domains: BTreeSet::from(["example.com".into()]),
        days: vec![
            entry(today + 1, "example.com", 1),
            entry(today, "example.com", 2),
            entry(today - 6, "example.com", 3),
            entry(today - 7, "example.com", 4),
        ],
        ..Stored::default()
    };
    save(&path, &data).unwrap();
    let service = sandbox.open("a");
    let status = view(&service);
    assert_eq!(status["days"].as_array().unwrap().len(), 2);
    assert_eq!(load(&path).unwrap().days.len(), 2);

    // A day can age out while the browser process stays open.
    data.days.remove(0);
    {
        let mut state = service.state.lock().unwrap();
        state.data = data.clone();
        save(&path, &state.data).unwrap();
    }
    assert_eq!(view(&service)["days"].as_array().unwrap().len(), 2);
    assert_eq!(load(&path).unwrap().days.len(), 2);

    let changed = configure(&service, &status["revision"], &["example.com"], 1).unwrap();
    assert_eq!(changed["days"].as_array().unwrap().len(), 1);
    assert_eq!(load(&path).unwrap().days[0].day, today);
    assert_eq!(load(&path).unwrap().days.len(), 1);
}

#[test]
fn delete_ranges_persist_and_rotate_revision() {
    let sandbox = Sandbox::new();
    let path = sandbox.file("a");
    let today = utc_day();
    save(
        &path,
        &Stored {
            domains: BTreeSet::from(["example.com".into()]),
            days: vec![
                entry(today, "example.com", 1),
                entry(today - 6, "example.com", 2),
                entry(today - 7, "example.com", 3),
            ],
            retention_days: 30,
            ..Stored::default()
        },
    )
    .unwrap();
    let service = sandbox.open("a");
    let initial = view(&service);
    let after_today = delete(&service, &initial["revision"], "today");
    assert_ne!(after_today["revision"], initial["revision"]);
    assert_eq!(after_today["days"].as_array().unwrap().len(), 2);
    let after_week = delete(&service, &after_today["revision"], "7d");
    assert_ne!(after_week["revision"], after_today["revision"]);
    assert_eq!(after_week["days"][0]["day"], today - 7);
    assert_eq!(after_week["days"].as_array().unwrap().len(), 1);
    let after_all = delete(&service, &after_week["revision"], "all");
    assert_ne!(after_all["revision"], after_week["revision"]);
    assert_eq!(after_all["days"], json!([]));
    assert!(load(&path).unwrap().days.is_empty());
}

#[cfg(windows)]
#[test]
fn windows_owner_survives_competing_enable_then_releases_on_pause_and_drop() {
    let sandbox = Sandbox::new();
    let (a, b) = (sandbox.open("a"), sandbox.open("b"));
    let ra = configure(&a, &view(&a)["revision"], &["example.com"], 7).unwrap();
    let rb = configure(&b, &view(&b)["revision"], &["example.com"], 7).unwrap();
    let active_a = enable(&a, &ra["revision"], true).unwrap();
    assert_eq!(active_a["collecting"], true);
    assert_eq!(enable(&b, &rb["revision"], true).unwrap_err(), BUSY);
    assert_eq!(view(&b)["busy"], true);
    assert!(!load(&sandbox.file("b")).unwrap().enabled);
    assert_eq!(view(&a)["collecting"], true);

    let paused_a = enable(&a, &active_a["revision"], false).unwrap();
    assert_ne!(paused_a["revision"], active_a["revision"]);
    assert!(!observe(&a, &active_a["revision"], Some("example.com")));
    let active_b = enable(&b, &rb["revision"], true).unwrap();
    assert_eq!(active_b["collecting"], true);
    drop(b);
    let active_a = enable(&a, &paused_a["revision"], true).unwrap();
    assert_eq!(active_a["collecting"], true);

    let b = sandbox.open("b");
    let blocked_b = view(&b);
    assert_eq!(blocked_b["enabled"], true);
    assert_eq!(blocked_b["collecting"], false);
    assert_eq!(blocked_b["busy"], true);
    assert_ne!(blocked_b["revision"], active_b["revision"]);
    drop(a);
    drop(b);
    assert_eq!(view(&sandbox.open("b"))["collecting"], true);
}

#[cfg(windows)]
#[test]
fn only_exact_allowed_domain_activations_count_and_deletion_resets_dedup() {
    let sandbox = Sandbox::new();
    let service = sandbox.open("a");
    let configured = configure(
        &service,
        &view(&service)["revision"],
        &["example.com", "example.org"],
        7,
    )
    .unwrap();
    let active = enable(&service, &configured["revision"], true).unwrap();
    let revision = &active["revision"];
    assert!(observe(&service, revision, Some("example.com")));
    assert!(!observe(&service, revision, Some("example.com")));
    assert!(!observe(&service, &configured["revision"], None));
    assert!(!observe(&service, revision, Some("example.com")));
    assert!(!observe(&service, revision, Some("sub.example.com")));
    assert!(observe(&service, revision, Some("example.com")));
    assert!(observe(&service, revision, Some("example.org")));
    assert_eq!(
        view(&service)["days"][0]["entries"],
        json!([
            {"kind": "domain", "name": "example.com", "count": 2},
            {"kind": "domain", "name": "example.org", "count": 1},
        ])
    );
    let deleted = delete(&service, revision, "all");
    assert_eq!(deleted["days"], json!([]));
    assert!(!observe(&service, revision, Some("example.org")));
    assert!(observe(&service, &deleted["revision"], Some("example.org")));
    let filtered = configure(&service, &deleted["revision"], &["example.com"], 7).unwrap();
    assert_eq!(filtered["days"], json!([]));
    assert_eq!(filtered["collecting"], true);
    let stopped = configure(&service, &filtered["revision"], &[], 7).unwrap();
    assert_eq!(stopped["enabled"], false);
    assert_eq!(stopped["collecting"], false);
    assert!(!load(&sandbox.file("a")).unwrap().enabled);
}

#[test]
fn app_sample_dedup_expires_after_a_gap() {
    let sandbox = Sandbox::new();
    let service = sandbox.open("a");
    let mut state = service.state.lock().unwrap();
    state.data.apps.insert("editor.exe".to_string());
    let start = Instant::now();
    let mut sample = |name: Option<&str>, elapsed| {
        service
            .record(
                &mut state,
                Kind::App,
                name.map(String::from),
                utc_day(),
                Some(start + Duration::from_secs(elapsed)),
            )
            .unwrap()
    };
    assert!(sample(Some("editor.exe"), 0));
    assert!(!sample(Some("editor.exe"), 5));
    assert!(sample(Some("editor.exe"), 21));
    assert!(!sample(Some("other.exe"), 22));
    assert!(sample(Some("editor.exe"), 23));
    assert_eq!(state.data.days[0].entries[0].count, 3);
}
