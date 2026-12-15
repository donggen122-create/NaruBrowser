//! Page readers declared by an enabled skill that this session has read.
use super::*;

const READERS: &str = include_str!("../../../cef-host/repl/skill-readers.js");

impl Run<'_> {
    pub(super) fn skill_page_script(&self, a: &Value, install: bool) -> Handled {
        let target = self.target(a)?;
        let skill = text(a, "skill")?;
        let script = text(a, "script")?;
        if skill.is_empty()
            || skill.len() > 256
            || !matches!(script, "table-data" | "document-outline")
        {
            return Err(bad("Unknown skill or page script."));
        }
        let (mode, token, index) = if install {
            ("install", "", 0)
        } else {
            let token = text(a, "token")?;
            let index = a["index"]
                .as_u64()
                .filter(|n| *n < 64)
                .ok_or_else(|| bad("Invalid table index."))?;
            if token.len() != 32
                || !token.bytes().all(|b| b.is_ascii_hexdigit())
                || (script == "document-outline" && index != 0)
            {
                return Err(bad("Invalid page script handle or options."));
            }
            ("read", token, index)
        };
        self.tab_ready(target)?;
        let doc = self.top_document(target)?;
        Self::guard(&doc.2)?;
        let authorize = || {
            if self.env.gate.allows_skill_script(skill, script, &doc.2) {
                Ok(())
            } else {
                Err(OpError::named(
                    PERMISSION_DENIED,
                    "Read an enabled skill that declares this page script first.",
                ))
            }
        };
        authorize()?;
        self.permit(OpClass::Read, &doc.2)?;
        if self.env.cancel.is_cancelled() {
            return Err(OpError::aborted());
        }
        if self.top_document(target)? != doc {
            return Err(bad("The page navigated."));
        }
        authorize()?;
        let made = self.cdp(
            target,
            None,
            "Page.createIsolatedWorld",
            json!({"frameId":doc.0,"worldName":"naru-skill-page-readers"}),
        )?;
        let context = made["executionContextId"]
            .as_i64()
            .ok_or_else(|| bad("The page is unavailable."))?;
        let answer = self.call_in_world(
            target,
            &World {
                context,
                cdp_session: None,
            },
            READERS,
            json!([{"value":mode},{"value":script},{"value":token},{"value":index}]),
            false,
        )?;
        if self.top_document(target)? != doc {
            return Err(bad("The page navigated."));
        }
        if !answer["exceptionDetails"].is_null() {
            return Err(OpError::new(exception_text(&answer["exceptionDetails"])));
        }
        let result = answer
            .pointer("/result/value")
            .ok_or_else(|| bad("Missing page script result."))?;
        value(result.clone())
    }
}
