//! The table of host operations and page-helper functions
//! (`cef-host/repl/ops.json`, described in `cef-host/repl/OPS.md`). The file
//! is read into the binary when it is compiled, so the host, the REPL
//! prelude and the page helper are judged against one table.
//!
//! The prelude runs in the same context as the model's code: what it sends
//! is treated as sent by the model. An operation or a helper function that
//! is not in the table is refused, and the class in the table (not anything
//! the message says) decides which permission is asked for.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const OPS_JSON: &str = include_str!("../../../cef-host/repl/ops.json");
pub const PRELUDE_JS: &str = concat!(
    "globalThis.__naruRecordingFactory = (\n",
    include_str!("../../../cef-host/repl/tab-recording.js"),
    "\n);\n",
    include_str!("../../../cef-host/repl/prelude.js"),
);
pub const PAGE_HELPER_JS: &str = include_str!("../../../cef-host/repl/page-helper.js");

/// What a host operation needs before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpClass {
    /// No permission is asked for.
    None,
    Read,
    Modify,
    Network,
    File,
    /// `helper`: the class of the helper function it names.
    ByFunction,
}

impl OpClass {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "none" => Some(Self::None),
            "read" => Some(Self::Read),
            "modify" => Some(Self::Modify),
            "network" => Some(Self::Network),
            "file" => Some(Self::File),
            "by-function" => Some(Self::ByFunction),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpInfo {
    pub class: OpClass,
    /// `false` for a notification: nothing is answered.
    pub reply: bool,
}

pub struct OpsTable {
    ops: HashMap<String, OpInfo>,
    helper: HashMap<String, OpClass>,
    host_only: Vec<String>,
}

impl OpsTable {
    fn parse(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let object = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_object)
                .ok_or_else(|| format!("ops.json has no object \"{name}\""))
        };
        let mut ops = HashMap::new();
        for (name, entry) in object("ops")? {
            let class = entry
                .get("class")
                .and_then(Value::as_str)
                .and_then(OpClass::parse)
                .ok_or_else(|| format!("ops.json: operation {name} has no known class"))?;
            let reply = entry.get("reply").and_then(Value::as_bool).unwrap_or(true);
            ops.insert(name.clone(), OpInfo { class, reply });
        }
        let mut helper = HashMap::new();
        for (name, class) in object("helper")? {
            let class = class
                .as_str()
                .and_then(OpClass::parse)
                .filter(|class| *class != OpClass::ByFunction)
                .ok_or_else(|| format!("ops.json: helper {name} has no known class"))?;
            helper.insert(name.clone(), class);
        }
        let host_only = value
            .get("helperHostOnly")
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            ops,
            helper,
            host_only,
        })
    }

    pub fn op(&self, name: &str) -> Option<OpInfo> {
        self.ops.get(name).copied()
    }

    /// The class of a page-helper function the `helper` operation may call.
    /// `None` for a name that is not in the table, and for the functions
    /// only the host itself calls.
    pub fn helper(&self, name: &str) -> Option<OpClass> {
        if self.host_only.iter().any(|known| known == name) {
            return None;
        }
        self.helper.get(name).copied()
    }

    pub fn op_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.ops.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }
}

/// The table of `ops.json`. The file is part of the source tree, so a table
/// that cannot be read is a build that must not ship: the unit tests read
/// it.
pub fn table() -> &'static OpsTable {
    static TABLE: OnceLock<OpsTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        OpsTable::parse(OPS_JSON).unwrap_or_else(|_| OpsTable {
            ops: HashMap::new(),
            helper: HashMap::new(),
            host_only: Vec::new(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_of_the_source_tree_is_read_whole() {
        let table = OpsTable::parse(OPS_JSON).unwrap();
        assert_eq!(table.ops.len(), 45);
        assert_eq!(table.helper.len(), 21);
        assert_eq!(
            table.host_only,
            [
                "evaluate",
                "evaluateAll",
                "elementFor",
                "fileInputFor",
                "holdElement"
            ]
        );
        // The shared table is the same one.
        assert_eq!(super::table().op_names().len(), 45);
    }

    #[test]
    fn classes_are_the_ones_of_the_table() {
        let table = table();
        let class = |name: &str| table.op(name).map(|info| info.class);
        assert_eq!(class("out"), Some(OpClass::None));
        assert_eq!(table.op("out").map(|info| info.reply), Some(false));
        assert_eq!(table.op("tab.activate").map(|info| info.reply), Some(false));
        assert_eq!(table.op("display").map(|info| info.reply), Some(true));
        assert_eq!(class("helper"), Some(OpClass::ByFunction));
        for name in [
            "page.navigate",
            "page.history",
            "page.reload",
            "page.evaluate",
            "page.setInputFiles",
            "page.chooserSetFiles",
            "input.mouse",
            "input.keys",
            "input.text",
            "input.tap",
            "tabs.open",
        ] {
            assert_eq!(class(name), Some(OpClass::Modify), "{name}");
        }
        assert_eq!(class("page.screenshot"), Some(OpClass::Read));
        // Unwired entries removed in Stage 4 must stay absent from ops.json.
        assert_eq!(class("input.drag"), None);
        assert_eq!(class("frame.verify"), None);
        for name in [
            "tabs.close",
            "tabs.list",
            "tabs.attach",
            "tabs.attachActive",
            "snap.swap",
            "frame.child",
            "frame.offset",
            "page.console",
            "page.fileChooser",
            "display",
        ] {
            assert_eq!(class(name), Some(OpClass::None), "{name}");
        }
        assert_eq!(class("fs.readFile"), Some(OpClass::File));
        assert_eq!(class("fs.writeFile"), Some(OpClass::File));
        assert_eq!(class(""), None);
    }

    #[test]
    fn helper_functions_have_a_class_and_host_only_ones_are_not_callable() {
        let table = table();
        for name in [
            "handleFor",
            "frameInfo",
            "snapshot",
            "content",
            "rect",
            "annotate",
            "unannotate",
        ] {
            assert_eq!(table.helper(name), Some(OpClass::Read), "{name}");
        }
        for name in [
            "actionable",
            "focus",
            "blur",
            "scrollIntoView",
            "selectOption",
            "dispatchEvent",
            "fillPrepare",
        ] {
            assert_eq!(table.helper(name), Some(OpClass::Modify), "{name}");
        }
        for name in [
            "releaseHandle",
            "pageState",
            "snapshotHeader",
            "count",
            "read",
            "waitState",
            "checkedState",
        ] {
            assert_eq!(table.helper(name), Some(OpClass::None), "{name}");
        }
        for name in [
            "evaluate",
            "evaluateAll",
            "elementFor",
            "fileInputFor",
            "call",
            "nope",
            "",
        ] {
            assert_eq!(table.helper(name), None, "{name}");
        }
    }

    #[test]
    fn the_scripts_are_the_files_of_the_source_tree() {
        assert!(PRELUDE_JS
            .trim_end()
            .ends_with("//# sourceURL=naru-prelude.js"));
        assert!(PRELUDE_JS.contains("__naruBeginRun"));
        assert!(PAGE_HELPER_JS.contains("__naruHelper"));
        assert!(PRELUDE_JS.is_ascii() && PAGE_HELPER_JS.is_ascii());
    }
}
