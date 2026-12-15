//! The `repl` tool as the tool registry sees it (docs/CEF_R3_REPL.md, 1).

use super::run::ReplEnv;
use super::BrowserHost;
use crate::agent_rt::tools::{ExecutionMode, Tool, ToolContext, ToolOutput};
use serde_json::{json, Value};
use std::sync::Arc;

pub const REPL_TOOL: &str = "repl";

/// What the model is told about the tool. The sentences are Naru's own; the
/// workflow (snapshots, refs, when to look again) is in the system prompt.
const DESCRIPTION: &str = "\
Runs JavaScript in a persistent REPL that controls the browser. Use it for every browser task \
and for calculations.

Rules of the REPL:
- All calls share one top-level scope: variables stay between calls, so use a new variable name \
each time. Top-level `await` works.
- Only what you print with `console.log(...)` and show with `display(image)` comes back. The \
value of the last expression is not returned. A snapshot object prints as its diff against the \
previous snapshot of that tab.
- One call may run for 120 seconds. Output beyond 32 KiB is cut off.
- `import` and `require` are not available. A function you pass to `page.evaluate` runs in the \
page and cannot see REPL variables: pass values as its argument.

Globals:
- `page`: the current tab (assignable: `page = tabs[1]`); `tabs`: the tabs of this session.
- `openTab(url)`, `closeTab(tab)`, `listBrowserTabs()`, `attachBrowserTab(targetId)`, \
`attachActiveBrowserTab()`, `getTabByTargetId(targetId)`. Tabs you open stay in the background; \
tabs of the user are borrowed and never closed by you.
- `snapshot(page, { interactive, showHidden, ref, selector, maxDepth })` returns \
`{ tree, diff, refs }`; `annotatedScreenshot(page)`.
- `fs.readdir(dir)`, `fs.readFile(path[, encoding])` and `fs.writeFile(path, data[, encoding])` \
work in this session's attachments/, artifacts/ and tmp/. Read bytes by default or pass 'utf8' \
for text. Inline file reads and writes are limited to 1 MiB. Use fs.stat/lstat/access/mkdir, fs.copyFile/rename/unlink/rm on session paths. Use path.join, pwd() and Buffer for paths and bytes. Save user-facing output to artifacts/.
- page.pdf({path:'artifacts/page.pdf'}) returns PDF bytes. For silent video of an owned tab, call page.video().start(), then await page.video().stop({path:'artifacts/tab.avi'}) in the same run. fetch(url) reads same-origin GET/HEAD resources of the active tab with permission.
- `display(image)` attaches an image (base64, data URL or bytes) to the result.
- `sleep(ms)`, `setTimeout`, `setInterval` (timers end with the call).

`page` follows Playwright: `goto`, `goBack`, `goForward`, `reload`, `waitForLoadState`, \
`waitForURL`, `waitForSelector`, `locator(selector)`, `getByRole`, `getByLabel`, `getByText`, \
`click`, `fill`, `evaluate`, `url`, `title`, `content`, `screenshot({ path, fullPage })`, \
`mouse`, `keyboard`, `console.logs()`. A locator takes a snapshot ref such as `e12` (in an \
iframe `f1e3`), a CSS selector, a role or a text, and offers `click`, `dblclick`, `fill`, \
`clear`, `type`, `press`, `selectOption`, `check`, `uncheck`, `hover`, `focus`, `tap`, \
`dragTo`, `textContent`, `innerText`, `inputValue`, `getAttribute`, `isVisible`, `count`, \
`first`, `nth`, `last`, `filter`, `waitFor`, `screenshot`. Actions wait until the element can \
be used and scroll it into view.
Use `page.frameLocator(selector)` or `locator.contentFrame()` for nested frame locators. \
`await page.frames()` lists frames with name(), url() and parentFrame(). \
For popup, dialog and close, register `page.waitForEvent(name)` before the action within the \
same call. Popup gives a Page, dialog gives type(), message() and defaultValue().
On a tab you opened, page.openPopupUrl(url) returns the popup Page; page.grantNotificationPermission() waits for the site's browser permission decision. Use locator.elementHandle() to keep one exact DOM node, then dispose() the handle. \
For a tab opened by this session, waitForEvent('download') yields a completed file: \
suggestedFilename() and await path() (relative to the session).
For an upload, use locator.setInputFiles(sessionPath). When a site opens its own picker, register \
page.waitForEvent('filechooser') before the click on a tab opened by this session. Call \
await chooser.setFiles(sessionPath) on the result. chooser.element() returns its input handle. A multiple chooser also accepts an array.

Example:
const tab1 = await openTab('https://example.com');
const snap1 = await snapshot(page, { interactive: true });
console.log(snap1);
await page.locator('e5').click();
console.log(await snapshot(page, { interactive: true }));";

pub struct ReplTool {
    host: Arc<BrowserHost>,
}

impl ReplTool {
    pub fn new(host: Arc<BrowserHost>) -> Self {
        Self { host }
    }
}

impl Tool for ReplTool {
    fn name(&self) -> &str {
        REPL_TOOL
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "A short line for the user that says what this call is for.",
                },
                "code": {
                    "type": "string",
                    "description": "The JavaScript to run.",
                },
            },
            "required": ["title", "code"],
            "additionalProperties": false,
        })
    }

    /// One call at a time, and the whole message with it: calls share the
    /// scope, the tabs and `page`.
    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Sequential
    }

    fn title(&self, arguments: &Value) -> Option<String> {
        arguments["title"]
            .as_str()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
    }

    fn execute(&self, arguments: &Value, context: &ToolContext<'_>) -> Result<ToolOutput, String> {
        let code = arguments["code"].as_str().unwrap_or_default();
        let env = ReplEnv {
            session_id: context.session_id,
            session_dir: context.session_dir,
            cwd: context.cwd,
            gate: context.gate,
            cancel: context.cancel,
            ids: context.ids,
            tabs: context.tabs,
        };
        Ok(self.host.run_repl(&env, code))
    }
}
