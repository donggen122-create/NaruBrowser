//! Read-only top-level frame CDP snapshot sequence and response checks used by
//! `agent_rt::browser::claude_read` (and temporarily re-exported by
//! `agent_core::snapshot` ahead of Stage 1 P1-D legacy removal).

use crate::agent_contract::MAX_CDP_RESPONSE_BYTES;
use serde_json::{json, Value};

pub(crate) const FRAME_TREE: &str = "Page.getFrameTree";
pub(crate) const ENABLE_DOM: &str = "DOM.enable";
pub(crate) const ENABLE_AX: &str = "Accessibility.enable";
pub(crate) const GET_DOM: &str = "DOM.getDocument";
pub(crate) const GET_AX: &str = "Accessibility.getFullAXTree";

/// Raw CDP response objects (`dom.root` and `ax.nodes`), for host use only.
/// These may contain page data, including editable values.
pub(crate) struct NativeSnapshot {
    pub frame_id: String,
    pub dom: Value,
    pub ax: Value,
}

impl std::fmt::Debug for NativeSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeSnapshot { page_data: <private> }")
    }
}

/// Checks one answer. Engine messages can contain protocol arguments or page
/// data, so the returned text never repeats them.
pub(crate) fn check_response(method: &str, result: Result<Value, String>) -> Result<Value, String> {
    let value = result.map_err(|_| format!("CDP {method} 실행에 실패했습니다."))?;
    if !value.is_object() || value.get("error").is_some() {
        return Err(format!("CDP {method} 응답이 올바르지 않습니다."));
    }
    if serialized_len(&value) > MAX_CDP_RESPONSE_BYTES {
        return Err(format!("CDP {method} 응답 크기 제한을 넘었습니다."));
    }
    Ok(value)
}

/// The main frame id and its loader from a `Page.getFrameTree` answer.
pub(crate) fn main_frame(value: &Value) -> Option<(&str, Option<&str>)> {
    let frame = &value["frameTree"]["frame"];
    Some((valid_frame_id(&frame["id"])?, frame["loaderId"].as_str()))
}

pub(crate) fn serialized_len(value: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0 += buffer.len();
            Ok(buffer.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => usize::MAX,
    }
}

pub(crate) fn valid_frame_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty() && id.len() <= 256 && id.bytes().all(|byte| byte.is_ascii_graphic())
    })
}

#[derive(Debug)]
pub(crate) enum SnapshotStep {
    FrameTree,
    EnableDom(String),
    EnableAx(String),
    Dom(String),
    Ax { frame_id: String, dom: Value },
}

#[derive(Debug)]
pub(crate) enum SnapshotProgress {
    Next(SnapshotStep),
    Done(NativeSnapshot),
}

impl SnapshotStep {
    pub(crate) fn request(&self) -> (&'static str, Value) {
        match self {
            Self::FrameTree => (FRAME_TREE, json!({})),
            Self::EnableDom(_) => (ENABLE_DOM, json!({})),
            Self::EnableAx(_) => (ENABLE_AX, json!({})),
            Self::Dom(_) => (GET_DOM, json!({"depth": -1, "pierce": false})),
            Self::Ax { frame_id, .. } => (GET_AX, json!({"frameId": frame_id})),
        }
    }

    pub(crate) fn complete(
        self,
        result: Result<Value, String>,
    ) -> Result<SnapshotProgress, String> {
        let value = check_response(self.request().0, result)?;
        let next = match self {
            Self::FrameTree => {
                let (frame_id, _) =
                    main_frame(&value).ok_or("CDP 응답에 유효한 최상위 프레임이 없습니다.")?;
                Self::EnableDom(frame_id.to_owned())
            }
            Self::EnableDom(frame_id) => Self::EnableAx(frame_id),
            Self::EnableAx(frame_id) => Self::Dom(frame_id),
            Self::Dom(frame_id) => {
                if !value["root"].is_object() {
                    return Err("CDP 응답에 DOM 루트가 없습니다.".into());
                }
                Self::Ax {
                    frame_id,
                    dom: value,
                }
            }
            Self::Ax { frame_id, dom } => {
                if !value["nodes"].is_array() {
                    return Err("CDP 응답에 접근성 노드 배열이 없습니다.".into());
                }
                return Ok(SnapshotProgress::Done(NativeSnapshot {
                    frame_id,
                    dom,
                    ax: value,
                }));
            }
        };
        Ok(SnapshotProgress::Next(next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_sequence_uses_only_root_frame() {
        let mut step = SnapshotStep::FrameTree;
        let frame_tree = json!({"frameTree": {
            "frame": {"id": "main", "loaderId": "L1"},
            "childFrames": [{"frame": {"id": "child"}}]
        }});
        let dom = json!({"root": {"nodeId": 1}});
        for (expected, params, reply) in [
            (FRAME_TREE, json!({}), frame_tree),
            (ENABLE_DOM, json!({}), json!({})),
            (ENABLE_AX, json!({}), json!({})),
            (GET_DOM, json!({"depth": -1, "pierce": false}), dom.clone()),
        ] {
            assert_eq!(step.request(), (expected, params));
            let SnapshotProgress::Next(next) = step.complete(Ok(reply)).unwrap() else {
                panic!("snapshot completed before AX response");
            };
            step = next;
        }
        assert_eq!(step.request(), (GET_AX, json!({"frameId": "main"})));
        let ax = json!({"nodes": []});
        let SnapshotProgress::Done(snapshot) = step.complete(Ok(ax.clone())).unwrap() else {
            panic!("snapshot did not complete after AX response");
        };
        assert_eq!(snapshot.frame_id, "main");
        assert_eq!(snapshot.dom, dom);
        assert_eq!(snapshot.ax, ax);
    }

    #[test]
    fn snapshot_rejects_oversize_error_and_malformed_responses() {
        let oversized = json!({"root": " ".repeat(MAX_CDP_RESPONSE_BYTES + 1)});
        assert!(check_response(GET_DOM, Ok(oversized))
            .unwrap_err()
            .contains("크기 제한"));
        let error = check_response(
            GET_DOM,
            Ok(json!({"error": {"message": "private page data"}})),
        )
        .unwrap_err();
        assert!(!error.contains("private page data"));
        let error = check_response(GET_DOM, Err("private engine text".into())).unwrap_err();
        assert!(!error.contains("private engine text"));
        assert!(check_response(GET_DOM, Ok(json!([]))).is_err());
        assert!(SnapshotStep::FrameTree
            .complete(Ok(json!({"frameTree": {"frame": {"id": ""}}})))
            .is_err());
        assert!(SnapshotStep::Dom("main".into())
            .complete(Ok(json!({})))
            .is_err());
        assert!(SnapshotStep::Ax {
            frame_id: "main".into(),
            dom: json!({"root": {}}),
        }
        .complete(Ok(json!({})))
        .is_err());
    }
}
