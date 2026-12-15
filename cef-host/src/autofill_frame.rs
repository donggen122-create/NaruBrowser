//! 호스트 네이티브 다중 프레임 오리진 검증 (`cef::Frame` 조상 체인 + CDP `Page.getFrameTree`).
//!
//! 렌더러 JS가 보고하는 오리진 문자열을 신뢰하지 않고, 브라우저 프로세스의
//! `cef::Frame` 부모 체인과 Chromium CDP `Page.getFrameTree`의 `securityOrigin`을 함께
//! 검증해 `FrameOriginChain`을 구성한 뒤 `verify_autofill_target`으로 판정한다.

use cef::{CefString, ImplFrame};
use naru_browser::shell_core::vault::autofill_guard::{
    verify_autofill_target, verify_card_autofill_target_with_trusted_psp, AutofillDecision,
    AutofillFieldKind, FrameOriginChain,
};
use serde_json::Value;
use std::collections::HashSet;
use url::Url;

/// 무한 루프·악의적 심층 중첩 iframe 방어 상한.
///
/// 메인 프레임부터 타깃 프레임까지 체인에 포함되는 **전체 프레임 노드 수(포함)** 기준이다.
/// 즉 최대 31개 조상 + 1개 타깃 = 32개 노드까지 허용하며, 33번째 노드가 존재하면
/// `AutofillDecision::DenyCrossOriginAncestor`로 fail-closed 거부한다.
pub const MAX_FRAME_DEPTH: usize = 32;

/// CDP `Page.getFrameTree` 순회 시 총 방문 프레임 수 상한(DoS 방어).
const MAX_CDP_TREE_NODES: usize = 512;

/// 테스트 가능성 확보를 위한 호스트 프레임 트리 추상화.
pub trait FrameNode: Sized {
    fn url(&self) -> String;
    fn is_main(&self) -> bool;
    fn is_valid(&self) -> bool;
    fn frame_id(&self) -> String;
    fn is_sandboxed_opaque(&self) -> bool;
    fn parent(&self) -> Option<Self>;
}

/// CEF 네이티브 `cef::Frame` 어댑터.
pub struct CefFrameNode(cef::Frame);

impl CefFrameNode {
    pub fn new(frame: cef::Frame) -> Self {
        Self(frame)
    }
}

impl FrameNode for CefFrameNode {
    fn url(&self) -> String {
        CefString::from(&self.0.url()).to_string()
    }

    fn is_main(&self) -> bool {
        self.0.is_main() != 0
    }

    fn is_valid(&self) -> bool {
        self.0.is_valid() != 0
    }

    fn frame_id(&self) -> String {
        CefString::from(&self.0.identifier()).to_string()
    }

    fn is_sandboxed_opaque(&self) -> bool {
        is_opaque_frame_url(&self.url())
    }

    fn parent(&self) -> Option<Self> {
        self.0.parent().map(Self)
    }
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// 불투명(opaque) 오리진 URL/securityOrigin 판정 (fail-closed).
///
/// - 빈 문자열, `"null"`(대소문자 무시), CDP 불투명 직렬화 `"://"` -> `true`
/// - `about:`, `data:`, `blob:`, `javascript:`, `filesystem:` 접두사(대소문자 무시) -> `true`
/// - URL 파싱 실패 -> `true`
/// - 스킴이 `file`이 아닌데 호스트가 없는 경우 -> `true`
///   (`file:///`는 `autofill_guard`에서 `DenyInsecureScheme`로 분류되도록 `false` 유지)
pub fn is_opaque_frame_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") || trimmed == "://" {
        return true;
    }
    if starts_with_ignore_ascii_case(trimmed, "about:")
        || starts_with_ignore_ascii_case(trimmed, "data:")
        || starts_with_ignore_ascii_case(trimmed, "blob:")
        || starts_with_ignore_ascii_case(trimmed, "javascript:")
        || starts_with_ignore_ascii_case(trimmed, "filesystem:")
    {
        return true;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return true;
    };
    !parsed.scheme().eq_ignore_ascii_case("file") && parsed.host_str().is_none()
}

/// UI 스레드에서 `cef::Frame` 부모 체인을 스냅샷한 결과.
#[derive(Debug, Clone)]
pub struct HostCefFrameSnapshot {
    pub chain_result: Result<FrameOriginChain, AutofillDecision>,
    pub frame_ids_top_to_target: Vec<String>,
    pub target_url: String,
    pub target_is_main: bool,
    pub field_type: AutofillFieldKind,
}

/// `target`에서 최상위 메인 프레임까지 부모 체인을 역추적해 `FrameOriginChain`과
/// 프레임 ID 목록(top -> target)을 함께 구성한다.
pub fn inspect_frame_node<F: FrameNode>(
    target: &F,
    field_type: AutofillFieldKind,
) -> HostCefFrameSnapshot {
    let target_is_main = target.is_main();
    let target_url = target.url();
    let (chain_result, frame_ids_top_to_target) =
        build_frame_chain_with_ids(target, false, field_type);
    HostCefFrameSnapshot {
        chain_result,
        frame_ids_top_to_target,
        target_url,
        target_is_main,
        field_type,
    }
}

/// CEF UI 스레드에서 호출해 `cef::Frame` 스냅샷을 생성한다.
pub fn inspect_cef_frame(target: &cef::Frame, field_type: AutofillFieldKind) -> HostCefFrameSnapshot {
    let node = CefFrameNode::new(target.clone());
    inspect_frame_node(&node, field_type)
}

/// `target`에서 최상위 메인 프레임까지 부모 체인을 역추적해 `FrameOriginChain`을 구성한다.
#[cfg(test)]
pub fn build_frame_origin_chain_with_origin_flag<F: FrameNode>(
    target: &F,
    target_origin_is_opaque: bool,
    field_type: AutofillFieldKind,
) -> Result<FrameOriginChain, AutofillDecision> {
    build_frame_chain_with_ids(target, target_origin_is_opaque, field_type).0
}

fn build_frame_chain_with_ids<F: FrameNode>(
    target: &F,
    target_origin_is_opaque: bool,
    field_type: AutofillFieldKind,
) -> (Result<FrameOriginChain, AutofillDecision>, Vec<String>) {
    if !target.is_valid() {
        return (Err(AutofillDecision::DenyOpaqueSandbox), Vec::new());
    }

    let target_is_main = target.is_main();
    let target_url = target.url();
    let target_sandboxed_opaque = target_origin_is_opaque
        || target.is_sandboxed_opaque()
        || is_opaque_frame_url(&target_url);

    let mut seen_ids = HashSet::new();
    let target_id = target.frame_id();
    if !target_id.is_empty() {
        seen_ids.insert(target_id.clone());
    }

    let mut ids_bottom_up = Vec::with_capacity(4);
    ids_bottom_up.push(target_id);

    let mut ancestors_bottom_up = Vec::with_capacity(4);
    if target_sandboxed_opaque {
        ancestors_bottom_up.push(String::from("null"));
    } else {
        ancestors_bottom_up.push(target_url);
    }

    let first_parent = target.parent();
    if target_is_main {
        if first_parent.is_some() {
            return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new());
        }
        return (
            Ok(FrameOriginChain {
                ancestors_top_to_target: ancestors_bottom_up,
                target_is_main: true,
                target_sandboxed_opaque,
                field_type,
            }),
            ids_bottom_up,
        );
    }

    let mut current = match first_parent {
        Some(parent) => Some(parent),
        None => return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new()),
    };

    while let Some(node) = current {
        // MAX_FRAME_DEPTH는 메인 프레임..타깃 프레임 전체 노드 수(포함) 상한이다.
        if ancestors_bottom_up.len() >= MAX_FRAME_DEPTH {
            return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new());
        }
        if !node.is_valid() {
            return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new());
        }

        let node_id = node.frame_id();
        if !node_id.is_empty() && !seen_ids.insert(node_id.clone()) {
            return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new());
        }
        ids_bottom_up.push(node_id);

        let node_url = node.url();
        if node.is_sandboxed_opaque() || is_opaque_frame_url(&node_url) {
            ancestors_bottom_up.push(String::from("null"));
        } else {
            ancestors_bottom_up.push(node_url);
        }

        let is_main = node.is_main();
        let parent = node.parent();
        if is_main {
            if parent.is_some() {
                return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new());
            }
            break;
        }
        match parent {
            Some(next_parent) => current = Some(next_parent),
            None => return (Err(AutofillDecision::DenyCrossOriginAncestor), Vec::new()),
        }
    }

    ancestors_bottom_up.reverse();
    ids_bottom_up.reverse();
    (
        Ok(FrameOriginChain {
            ancestors_top_to_target: ancestors_bottom_up,
            target_is_main,
            target_sandboxed_opaque,
            field_type,
        }),
        ids_bottom_up,
    )
}

fn find_cdp_frame_path<'a>(
    node: &'a Value,
    target_id: &str,
    depth: usize,
    nodes_seen: &mut usize,
    current_path: &mut Vec<&'a Value>,
) -> Result<Option<Vec<&'a Value>>, AutofillDecision> {
    *nodes_seen += 1;
    if *nodes_seen > MAX_CDP_TREE_NODES {
        return Err(AutofillDecision::DenyCrossOriginAncestor);
    }
    let Some(frame_obj) = node.get("frame") else {
        return Err(AutofillDecision::DenyOpaqueSandbox);
    };
    current_path.push(frame_obj);

    let frame_id = frame_obj.get("id").and_then(Value::as_str).unwrap_or("");
    if !target_id.is_empty() && frame_id.eq_ignore_ascii_case(target_id) {
        if depth > MAX_FRAME_DEPTH {
            return Err(AutofillDecision::DenyCrossOriginAncestor);
        }
        return Ok(Some(current_path.clone()));
    }

    if depth >= MAX_FRAME_DEPTH {
        current_path.pop();
        return Ok(None);
    }

    if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
        for child in children {
            if let Some(found) =
                find_cdp_frame_path(child, target_id, depth + 1, nodes_seen, current_path)?
            {
                current_path.pop();
                return Ok(Some(found));
            }
        }
    }

    current_path.pop();
    Ok(None)
}

fn cdp_root_url_matches(frame_obj: &Value, expected: &str) -> bool {
    let root_url = frame_obj.get("url").and_then(Value::as_str).unwrap_or("");
    let root_frag = frame_obj
        .get("urlFragment")
        .and_then(Value::as_str)
        .unwrap_or("");
    if root_frag.is_empty() {
        if root_url == expected {
            return true;
        }
    } else if expected.len() == root_url.len() + root_frag.len()
        && expected.starts_with(root_url)
        && expected.ends_with(root_frag)
    {
        return true;
    }
    let Ok(mut a) = Url::parse(root_url) else {
        return false;
    };
    let Ok(mut b) = Url::parse(expected) else {
        return false;
    };
    a.set_fragment(None);
    b.set_fragment(None);
    a == b
}

fn same_parsed_origin(sec_origin: &str, frame_url: &str) -> bool {
    let Ok(sec) = Url::parse(sec_origin) else {
        return false;
    };
    let Ok(doc) = Url::parse(frame_url) else {
        return false;
    };
    sec.scheme().eq_ignore_ascii_case(doc.scheme())
        && sec.host_str() == doc.host_str()
        && sec.port_or_known_default() == doc.port_or_known_default()
}

fn build_cdp_frame_chain(
    snapshot: &HostCefFrameSnapshot,
    cdp_result: Option<&Value>,
) -> Result<FrameOriginChain, AutofillDecision> {
    let Some(frame_tree) = cdp_result.and_then(|v| v.get("frameTree")) else {
        return Err(AutofillDecision::DenyOpaqueSandbox);
    };

    let target_id = snapshot
        .frame_ids_top_to_target
        .last()
        .map(String::as_str)
        .unwrap_or("");
    let mut nodes_seen = 0usize;
    let mut stack = Vec::with_capacity(4);
    let path_by_id = if !target_id.is_empty() {
        find_cdp_frame_path(frame_tree, target_id, 1, &mut nodes_seen, &mut stack)?
    } else {
        None
    };

    let cdp_path = match path_by_id {
        Some(path) => {
            if path.len() != snapshot.frame_ids_top_to_target.len() {
                return Err(AutofillDecision::DenyCrossOriginAncestor);
            }
            for (idx, frame_obj) in path.iter().enumerate() {
                let cdp_id = frame_obj.get("id").and_then(Value::as_str).unwrap_or("");
                let cef_id = snapshot.frame_ids_top_to_target[idx].as_str();
                if !cdp_id.is_empty() && !cef_id.is_empty() && !cdp_id.eq_ignore_ascii_case(cef_id) {
                    return Err(AutofillDecision::DenyCrossOriginAncestor);
                }
            }
            path
        }
        None => {
            // 최상위 메인 프레임 단독 경로에서만 ID 포맷 차이 시 URL(+urlFragment) 일치를 허용한다.
            if snapshot.target_is_main && snapshot.frame_ids_top_to_target.len() == 1 {
                let Some(root_frame) = frame_tree.get("frame") else {
                    return Err(AutofillDecision::DenyOpaqueSandbox);
                };
                if !cdp_root_url_matches(root_frame, &snapshot.target_url) {
                    return Err(AutofillDecision::DenyCrossOriginAncestor);
                }
                vec![root_frame]
            } else {
                return Err(AutofillDecision::DenyCrossOriginAncestor);
            }
        }
    };

    let mut target_sandboxed_opaque = false;
    let mut cdp_origins = Vec::with_capacity(cdp_path.len());
    for (idx, frame_obj) in cdp_path.iter().enumerate() {
        let is_leaf = idx + 1 == cdp_path.len();
        let sec_origin = frame_obj
            .get("securityOrigin")
            .and_then(Value::as_str)
            .unwrap_or("");
        let frame_url = frame_obj.get("url").and_then(Value::as_str).unwrap_or("");

        if is_opaque_frame_url(sec_origin) || is_opaque_frame_url(frame_url) {
            if is_leaf {
                target_sandboxed_opaque = true;
            }
            cdp_origins.push(String::from("null"));
            continue;
        }

        if !same_parsed_origin(sec_origin, frame_url) {
            return Err(AutofillDecision::DenyOpaqueSandbox);
        }

        cdp_origins.push(sec_origin.to_owned());
    }

    Ok(FrameOriginChain {
        ancestors_top_to_target: cdp_origins,
        target_is_main: snapshot.target_is_main,
        target_sandboxed_opaque,
        field_type: snapshot.field_type,
    })
}

/// Chromium CDP `Page.getFrameTree` 결과에서 타깃과 모든 조상 프레임의
/// 브라우저 프로세스 기준 `securityOrigin`을 검증한다.
///
/// `<iframe sandbox="allow-scripts" src="https://...">`처럼 URL은 HTTPS지만
/// `allow-same-origin`이 없어 Blink `securityOrigin`이 `"://"` 또는 `"null"`인 경우를
/// 리프·중간 조상 구분 없이 fail-closed 차단한다.
pub fn verify_cdp_frame_tree_autofill(
    saved_origin: &str,
    snapshot: &HostCefFrameSnapshot,
    cdp_result: Option<&Value>,
) -> AutofillDecision {
    match build_cdp_frame_chain(snapshot, cdp_result) {
        Ok(cdp_chain) => verify_autofill_target(saved_origin, &cdp_chain),
        Err(decision) => decision,
    }
}

/// CEF 프레임 부모 체인 검증과 Chromium CDP `securityOrigin` 검증을 모두 통과한
/// 경우에만 `AutofillDecision::Allow`를 반환한다.
pub fn verify_host_and_cdp_autofill(
    saved_origin: &str,
    snapshot: &HostCefFrameSnapshot,
    cdp_result: Option<&Value>,
) -> AutofillDecision {
    let chain = match &snapshot.chain_result {
        Ok(chain) => chain,
        Err(decision) => return *decision,
    };
    let host_decision = verify_autofill_target(saved_origin, chain);
    if host_decision != AutofillDecision::Allow {
        return host_decision;
    }
    verify_cdp_frame_tree_autofill(saved_origin, snapshot, cdp_result)
}

/// Verifies CEF ancestor chain + CDP `securityOrigin` for payment `Card*` autofill,
/// permitting either same-origin main-frame injection (`Ok(None)`) or a verified
/// 2-level HTTPS cross-origin trusted PSP iframe (`Ok(Some(canonical_psp_origin))`).
pub fn verify_host_and_cdp_card_autofill_with_trusted_psp(
    merchant_origin: &str,
    snapshot: &HostCefFrameSnapshot,
    cdp_result: Option<&Value>,
    trusted_psp_hosts: &[&str],
) -> Result<Option<String>, AutofillDecision> {
    let chain = match &snapshot.chain_result {
        Ok(chain) => chain,
        Err(decision) => return Err(*decision),
    };
    let host_psp =
        verify_card_autofill_target_with_trusted_psp(chain, merchant_origin, trusted_psp_hosts)?;
    let cdp_chain = build_cdp_frame_chain(snapshot, cdp_result)?;
    let cdp_psp =
        verify_card_autofill_target_with_trusted_psp(&cdp_chain, merchant_origin, trusted_psp_hosts)?;
    if host_psp != cdp_psp {
        return Err(AutofillDecision::DenyCrossOriginAncestor);
    }
    Ok(host_psp)
}

/// Resolves the verified target frame's CDP `frameId` from `Page.getFrameTree`, matching
/// `snapshot.frame_ids_top_to_target` end-to-end when targeting a trusted same-origin subframe.
pub fn resolve_target_cdp_frame_id(
    snapshot: &HostCefFrameSnapshot,
    cdp_result: Option<&Value>,
) -> Option<String> {
    let frame_tree = cdp_result.and_then(|v| v.get("frameTree"))?;
    if snapshot.target_is_main && snapshot.frame_ids_top_to_target.len() == 1 {
        return frame_tree
            .get("frame")
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(ToOwned::to_owned);
    }
    let target_id = snapshot
        .frame_ids_top_to_target
        .last()
        .map(String::as_str)
        .filter(|id| !id.is_empty())?;
    let mut nodes_seen = 0usize;
    let mut stack = Vec::with_capacity(4);
    let path = find_cdp_frame_path(frame_tree, target_id, 1, &mut nodes_seen, &mut stack)
        .ok()
        .flatten()?;
    if path.len() != snapshot.frame_ids_top_to_target.len() {
        return None;
    }
    for (idx, frame_obj) in path.iter().enumerate() {
        let cdp_id = frame_obj.get("id").and_then(Value::as_str).unwrap_or("");
        let cef_id = snapshot.frame_ids_top_to_target[idx].as_str();
        if !cdp_id.is_empty() && !cef_id.is_empty() && !cdp_id.eq_ignore_ascii_case(cef_id) {
            return None;
        }
    }
    path.last()
        .and_then(|f| f.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    fn build_frame_origin_chain<F: FrameNode>(
        target: &F,
        field_type: AutofillFieldKind,
    ) -> Result<FrameOriginChain, AutofillDecision> {
        build_frame_origin_chain_with_origin_flag(target, false, field_type)
    }

    fn verify_frame_autofill_target<F: FrameNode>(
        saved_origin: &str,
        target: &F,
        field_type: AutofillFieldKind,
    ) -> AutofillDecision {
        verify_frame_autofill_target_with_origin_flag(saved_origin, target, false, field_type)
    }

    fn verify_frame_autofill_target_with_origin_flag<F: FrameNode>(
        saved_origin: &str,
        target: &F,
        target_origin_is_opaque: bool,
        field_type: AutofillFieldKind,
    ) -> AutofillDecision {
        match build_frame_origin_chain_with_origin_flag(
            target,
            target_origin_is_opaque,
            field_type,
        ) {
            Ok(chain) => verify_autofill_target(saved_origin, &chain),
            Err(decision) => decision,
        }
    }

    #[derive(Clone)]
    struct MockFrame {
        id: String,
        url: String,
        is_main: bool,
        is_valid: bool,
        sandboxed_opaque: bool,
        parent: Option<Box<MockFrame>>,
    }

    impl MockFrame {
        fn main(id: &str, url: &str) -> Self {
            Self {
                id: id.to_owned(),
                url: url.to_owned(),
                is_main: true,
                is_valid: true,
                sandboxed_opaque: false,
                parent: None,
            }
        }

        fn child(id: &str, url: &str, parent: MockFrame) -> Self {
            Self {
                id: id.to_owned(),
                url: url.to_owned(),
                is_main: false,
                is_valid: true,
                sandboxed_opaque: false,
                parent: Some(Box::new(parent)),
            }
        }
    }

    impl FrameNode for MockFrame {
        fn url(&self) -> String {
            self.url.clone()
        }

        fn is_main(&self) -> bool {
            self.is_main
        }

        fn is_valid(&self) -> bool {
            self.is_valid
        }

        fn frame_id(&self) -> String {
            self.id.clone()
        }

        fn is_sandboxed_opaque(&self) -> bool {
            self.sandboxed_opaque
        }

        fn parent(&self) -> Option<Self> {
            self.parent.as_deref().cloned()
        }
    }

    /// 순환 참조 테스트용 그래프 기반 `FrameNode`.
    struct CyclicFrame {
        nodes: Arc<Vec<CyclicNode>>,
        index: usize,
    }

    struct CyclicNode {
        id: String,
        url: String,
        is_main: bool,
        is_valid: bool,
        sandboxed_opaque: bool,
        parent: Option<usize>,
    }

    impl FrameNode for CyclicFrame {
        fn url(&self) -> String {
            self.nodes[self.index].url.clone()
        }

        fn is_main(&self) -> bool {
            self.nodes[self.index].is_main
        }

        fn is_valid(&self) -> bool {
            self.nodes[self.index].is_valid
        }

        fn frame_id(&self) -> String {
            self.nodes[self.index].id.clone()
        }

        fn is_sandboxed_opaque(&self) -> bool {
            self.nodes[self.index].sandboxed_opaque
        }

        fn parent(&self) -> Option<Self> {
            self.nodes[self.index].parent.map(|parent_idx| Self {
                nodes: Arc::clone(&self.nodes),
                index: parent_idx,
            })
        }
    }

    fn build_nested_same_origin(total_nodes: usize, origin: &str) -> MockFrame {
        assert!(total_nodes >= 1);
        let mut frame = MockFrame::main("f-0", &format!("{origin}/main"));
        for depth in 1..total_nodes {
            frame = MockFrame::child(
                &format!("f-{depth}"),
                &format!("{origin}/frame/{depth}"),
                frame,
            );
        }
        frame
    }

    #[test]
    fn allows_same_origin_main_and_nested_frames_up_to_exact_max_depth() {
        let main = MockFrame::main("main", "https://bank.example/login");
        assert_eq!(
            verify_frame_autofill_target("https://bank.example", &main, AutofillFieldKind::Password),
            AutofillDecision::Allow
        );

        // 깊이 3 (메인 -> 중간 -> 타깃)
        let depth3 = build_nested_same_origin(3, "https://bank.example");
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &depth3,
                AutofillFieldKind::Username
            ),
            AutofillDecision::Allow
        );

        // 정확히 MAX_FRAME_DEPTH == 32 (31 조상 + 1 타깃 = 32 노드) -> Allow
        let depth32 = build_nested_same_origin(MAX_FRAME_DEPTH, "https://bank.example");
        let chain32 = build_frame_origin_chain(&depth32, AutofillFieldKind::Password)
            .expect("exact MAX_FRAME_DEPTH must succeed");
        assert_eq!(chain32.ancestors_top_to_target.len(), MAX_FRAME_DEPTH);
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &depth32,
                AutofillFieldKind::Password
            ),
            AutofillDecision::Allow
        );

        // MAX_FRAME_DEPTH + 1 == 33 -> DenyCrossOriginAncestor
        let depth33 = build_nested_same_origin(MAX_FRAME_DEPTH + 1, "https://bank.example");
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &depth33,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
    }

    #[test]
    fn detects_frame_cycles_without_infinite_loop() {
        // A -> B -> A 순환 참조 (동일 frame_id)
        let cyclic_named = CyclicFrame {
            nodes: Arc::new(vec![
                CyclicNode {
                    id: String::from("frame-a"),
                    url: String::from("https://bank.example/a"),
                    is_main: false,
                    is_valid: true,
                    sandboxed_opaque: false,
                    parent: Some(1),
                },
                CyclicNode {
                    id: String::from("frame-b"),
                    url: String::from("https://bank.example/b"),
                    is_main: false,
                    is_valid: true,
                    sandboxed_opaque: false,
                    parent: Some(0),
                },
            ]),
            index: 0,
        };
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &cyclic_named,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // frame_id가 비어있는 순환도 MAX_FRAME_DEPTH 상한으로 즉시 종료·거부
        let cyclic_anonymous = CyclicFrame {
            nodes: Arc::new(vec![CyclicNode {
                id: String::new(),
                url: String::from("https://bank.example/self"),
                is_main: false,
                is_valid: true,
                sandboxed_opaque: false,
                parent: Some(0),
            }]),
            index: 0,
        };
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &cyclic_anonymous,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
    }

    #[test]
    fn rejects_cross_origin_ancestor_and_structural_corruption_fail_closed() {
        // 교차 오리진 조상 (evil.test -> bank.example/iframe)
        let evil_parent = MockFrame::main("main", "https://evil.test/");
        let target = MockFrame::child("child", "https://bank.example/iframe", evil_parent);
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &target,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // 무효 타깃 프레임 -> DenyOpaqueSandbox
        let mut invalid_target = MockFrame::main("main", "https://bank.example/login");
        invalid_target.is_valid = false;
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &invalid_target,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 무효 조상 프레임 -> DenyCrossOriginAncestor
        let mut invalid_parent = MockFrame::main("main", "https://bank.example/");
        invalid_parent.is_valid = false;
        let child_of_invalid =
            MockFrame::child("child", "https://bank.example/login", invalid_parent);
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &child_of_invalid,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // 고아 서브프레임 (!is_main && parent == None) -> DenyCrossOriginAncestor
        let orphan_target = MockFrame {
            id: String::from("orphan"),
            url: String::from("https://bank.example/login"),
            is_main: false,
            is_valid: true,
            sandboxed_opaque: false,
            parent: None,
        };
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &orphan_target,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // 최상위 조상이 !is_main && parent == None 인 고아 체인 -> DenyCrossOriginAncestor
        let child_of_orphan = MockFrame::child("child", "https://bank.example/login", orphan_target);
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &child_of_orphan,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // 불가능한 구조: is_main == true && parent == Some(...) -> DenyCrossOriginAncestor
        let main_with_parent = MockFrame {
            id: String::from("bad-main"),
            url: String::from("https://bank.example/login"),
            is_main: true,
            is_valid: true,
            sandboxed_opaque: false,
            parent: Some(Box::new(MockFrame::main("root", "https://bank.example/"))),
        };
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &main_with_parent,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
    }

    #[test]
    fn rejects_opaque_urls_sandbox_flags_and_insecure_schemes() {
        for opaque_url in [
            "about:blank",
            "about:srcdoc",
            "ABOUT:SRCDOC",
            "data:text/html,<input type=password>",
            "blob:https://bank.example/1",
            "javascript:void(0)",
            "filesystem:https://bank.example/temporary/login.html",
            "null",
            "NULL",
            "",
            "   ",
            "mailto:user@bank.example",
        ] {
            assert!(is_opaque_frame_url(opaque_url), "expected opaque: {opaque_url:?}");

            // 불투명 타깃
            let target_main = MockFrame::main("main", opaque_url);
            assert_eq!(
                verify_frame_autofill_target(
                    "https://bank.example",
                    &target_main,
                    AutofillFieldKind::Password
                ),
                AutofillDecision::DenyOpaqueSandbox,
                "opaque target must fail closed: {opaque_url:?}"
            );

            // 불투명 조상
            let opaque_parent = MockFrame::main("main", opaque_url);
            let child = MockFrame::child("child", "https://bank.example/login", opaque_parent);
            assert_eq!(
                verify_frame_autofill_target(
                    "https://bank.example",
                    &child,
                    AutofillFieldKind::Password
                ),
                AutofillDecision::DenyOpaqueSandbox,
                "opaque ancestor must fail closed: {opaque_url:?}"
            );
        }

        // FrameNode::is_sandboxed_opaque() == true (URL은 https://여도 샌드박스 불투명 거부)
        let mut sandboxed_child = MockFrame::child(
            "sb",
            "https://bank.example/login",
            MockFrame::main("main", "https://bank.example/"),
        );
        sandboxed_child.sandboxed_opaque = true;
        assert_eq!(
            verify_frame_autofill_target(
                "https://bank.example",
                &sandboxed_child,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 외부 origin flag(target_origin_is_opaque = true) 결합 시 fail-closed
        let normal_child = MockFrame::child(
            "normal",
            "https://bank.example/login",
            MockFrame::main("main", "https://bank.example/"),
        );
        assert_eq!(
            verify_frame_autofill_target_with_origin_flag(
                "https://bank.example",
                &normal_child,
                true,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 비보안 스킴: http://bank.example 및 file:///C:/login.html -> DenyInsecureScheme
        assert!(!is_opaque_frame_url("http://bank.example/login"));
        assert!(!is_opaque_frame_url("file:///C:/login.html"));

        let http_frame = MockFrame::main("http", "http://bank.example/login");
        assert_eq!(
            verify_frame_autofill_target(
                "http://bank.example",
                &http_frame,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyInsecureScheme
        );

        let file_frame = MockFrame::main("file", "file:///C:/login.html");
        assert_eq!(
            verify_frame_autofill_target(
                "file:///C:/login.html",
                &file_frame,
                AutofillFieldKind::Password
            ),
            AutofillDecision::DenyInsecureScheme
        );
    }

    #[test]
    fn cdp_frame_tree_blocks_sandboxed_https_leaf_and_intermediate_ancestors() {
        let main = MockFrame::main("F-MAIN", "https://bank.example/portal");
        let mid = MockFrame::child("F-MID", "https://bank.example/wrapper", main);
        let leaf = MockFrame::child("F-LEAF", "https://bank.example/login", mid);
        let snap_nested = inspect_frame_node(&leaf, AutofillFieldKind::Password);

        // 1. CEF + CDP 모두 동일 오리진(non-opaque securityOrigin) -> Allow
        let valid_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "f-main",
                    "url": "https://bank.example/portal",
                    "securityOrigin": "https://bank.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-MID",
                        "url": "https://bank.example/wrapper",
                        "securityOrigin": "https://bank.example"
                    },
                    "childFrames": [{
                        "frame": {
                            "id": "F-LEAF",
                            "url": "https://bank.example/login",
                            "securityOrigin": "https://bank.example:443"
                        },
                        "childFrames": []
                    }]
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_nested, Some(&valid_cdp)),
            AutofillDecision::Allow
        );

        // 2. <iframe sandbox="allow-scripts" src="https://bank.example/login"> (리프 securityOrigin == "://") -> DenyOpaqueSandbox
        let sandboxed_leaf_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://bank.example/portal",
                    "securityOrigin": "https://bank.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-MID",
                        "url": "https://bank.example/wrapper",
                        "securityOrigin": "https://bank.example"
                    },
                    "childFrames": [{
                        "frame": {
                            "id": "F-LEAF",
                            "url": "https://bank.example/login",
                            "securityOrigin": "://"
                        }
                    }]
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill(
                "https://bank.example",
                &snap_nested,
                Some(&sandboxed_leaf_cdp),
            ),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 3. 중간 조상 iframe이 sandbox(allow-same-origin 누락)인 경우 URL은 https://여도 거부!
        let sandboxed_mid_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://bank.example/portal",
                    "securityOrigin": "https://bank.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-MID",
                        "url": "https://bank.example/wrapper",
                        "securityOrigin": "null"
                    },
                    "childFrames": [{
                        "frame": {
                            "id": "F-LEAF",
                            "url": "https://bank.example/login",
                            "securityOrigin": "https://bank.example"
                        }
                    }]
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill(
                "https://bank.example",
                &snap_nested,
                Some(&sandboxed_mid_cdp),
            ),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 4. CDP 조상이 다른 오리진인 경우 -> DenyCrossOriginAncestor
        let cross_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://evil.example/embed",
                    "securityOrigin": "https://evil.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-MID",
                        "url": "https://bank.example/wrapper",
                        "securityOrigin": "https://bank.example"
                    },
                    "childFrames": [{
                        "frame": {
                            "id": "F-LEAF",
                            "url": "https://bank.example/login",
                            "securityOrigin": "https://bank.example"
                        }
                    }]
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_nested, Some(&cross_cdp)),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // 5. 분리/사라진 프레임 ID -> DenyCrossOriginAncestor
        let missing_id_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://bank.example/portal",
                    "securityOrigin": "https://bank.example"
                },
                "childFrames": []
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_nested, Some(&missing_id_cdp)),
            AutofillDecision::DenyCrossOriginAncestor
        );

        // 6. CDP 결과 없음/타임아웃 -> DenyOpaqueSandbox (fail-closed)
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_nested, None),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 7. securityOrigin과 frame.url 불일치 -> DenyOpaqueSandbox
        let spoofed_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://bank.example/portal",
                    "securityOrigin": "https://bank.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-MID",
                        "url": "https://bank.example/wrapper",
                        "securityOrigin": "https://bank.example"
                    },
                    "childFrames": [{
                        "frame": {
                            "id": "F-LEAF",
                            "url": "https://evil.example/login",
                            "securityOrigin": "https://bank.example"
                        }
                    }]
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_nested, Some(&spoofed_cdp)),
            AutofillDecision::DenyOpaqueSandbox
        );

        // 8. 메인 프레임 단독 URL 폴백 및 33단계 초과 CDP 트리 차단
        let main_only = MockFrame::main("M-CEF", "https://bank.example/signin");
        let snap_main = inspect_frame_node(&main_only, AutofillFieldKind::TotpCode);
        let fallback_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "DIFFERENT-FORMAT",
                    "url": "https://bank.example/signin",
                    "securityOrigin": "https://bank.example"
                }
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_main, Some(&fallback_cdp)),
            AutofillDecision::Allow
        );

        // 8b. SPA #fragment URL에서 CDP가 urlFragment를 분리 보고해도 메인 프레임 검증 통과
        let spa_main = MockFrame::main("M-SPA", "https://bank.example/auth#/login");
        let snap_spa = inspect_frame_node(&spa_main, AutofillFieldKind::Password);
        let spa_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "DIFFERENT-SPA-ID",
                    "url": "https://bank.example/auth",
                    "urlFragment": "#/login",
                    "securityOrigin": "https://bank.example"
                }
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_spa, Some(&spa_cdp)),
            AutofillDecision::Allow
        );

        // 8c. 무관한 33단계 심층 형제 브랜치가 있어도 얕은 유효 타깃 프레임은 허용, 반면 깊이 33 타깃은 거부
        let mut deep_sibling = json!({
            "frame": { "id": "SIB-33", "url": "https://thirdparty.example/w", "securityOrigin": "https://thirdparty.example" }
        });
        for i in 0..MAX_FRAME_DEPTH {
            deep_sibling = json!({
                "frame": {
                    "id": format!("SIB-{i}"),
                    "url": "https://thirdparty.example/",
                    "securityOrigin": "https://thirdparty.example"
                },
                "childFrames": [deep_sibling]
            });
        }
        let mixed_cdp = json!({
            "frameTree": {
                "frame": { "id": "F-MAIN", "url": "https://bank.example/portal", "securityOrigin": "https://bank.example" },
                "childFrames": [
                    deep_sibling,
                    {
                        "frame": { "id": "F-MID", "url": "https://bank.example/wrapper", "securityOrigin": "https://bank.example" },
                        "childFrames": [{
                            "frame": { "id": "F-LEAF", "url": "https://bank.example/login", "securityOrigin": "https://bank.example" }
                        }]
                    }
                ]
            }
        });
        assert_eq!(
            verify_host_and_cdp_autofill("https://bank.example", &snap_nested, Some(&mixed_cdp)),
            AutofillDecision::Allow
        );

        let mut deep_tree = json!({
            "frame": { "id": "F-LEAF", "url": "https://bank.example/l", "securityOrigin": "https://bank.example" }
        });
        for i in 0..MAX_FRAME_DEPTH {
            deep_tree = json!({
                "frame": {
                    "id": format!("N-{i}"),
                    "url": "https://bank.example/",
                    "securityOrigin": "https://bank.example"
                },
                "childFrames": [deep_tree]
            });
        }
        assert_eq!(
            verify_host_and_cdp_autofill(
                "https://bank.example",
                &snap_nested,
                Some(&json!({ "frameTree": deep_tree })),
            ),
            AutofillDecision::DenyCrossOriginAncestor
        );
    }

    #[test]
    fn card_trusted_psp_iframe_requires_both_cef_and_cdp_2_level_https_match() {
        use naru_browser::shell_core::vault::autofill_guard::DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS;

        let main = MockFrame::main("F-MAIN", "https://shop.example/checkout");
        let child = MockFrame::child("F-PSP", "https://js.stripe.com/v3/elements", main);
        let snap = inspect_frame_node(&child, AutofillFieldKind::CardNumber);
        let valid_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://shop.example/checkout",
                    "securityOrigin": "https://shop.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-PSP",
                        "url": "https://js.stripe.com/v3/elements",
                        "securityOrigin": "https://js.stripe.com"
                    }
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_card_autofill_with_trusted_psp(
                "https://shop.example",
                &snap,
                Some(&valid_cdp),
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Ok(Some("https://js.stripe.com".to_string()))
        );

        // Sandboxed CDP child fails closed
        let sandboxed_cdp = json!({
            "frameTree": {
                "frame": {
                    "id": "F-MAIN",
                    "url": "https://shop.example/checkout",
                    "securityOrigin": "https://shop.example"
                },
                "childFrames": [{
                    "frame": {
                        "id": "F-PSP",
                        "url": "https://js.stripe.com/v3/elements",
                        "securityOrigin": "://"
                    }
                }]
            }
        });
        assert_eq!(
            verify_host_and_cdp_card_autofill_with_trusted_psp(
                "https://shop.example",
                &snap,
                Some(&sandboxed_cdp),
                DEFAULT_TRUSTED_PAYMENT_IFRAME_HOSTS,
            ),
            Err(AutofillDecision::DenyOpaqueSandbox)
        );
    }
}
