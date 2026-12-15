//! Read a resource of the current tab using its normal browser session.
use super::*;

// Runs in the tab's isolated world. The model supplies only these values.
const FETCH: &str = r#"async function(href,url,method,credentials) {
  if (location.href !== href || new URL(url).origin !== globalThis.origin)
    throw new Error('The tab navigated.');
  const ac = new AbortController();
  const timer = setTimeout(() => ac.abort(), 10000);
  try {
    const response = await fetch(url,{method,credentials,mode:'same-origin',redirect:'error',
      referrerPolicy:'no-referrer',signal:ac.signal});
    const reader = response.body && response.body.getReader();
    let text = '', size = 0;
    if (reader) {
      for (;;) {
        const {value,done}=await reader.read();
        if (done) break;
        size+=value.length;
        if (size>1048576) { await reader.cancel(); throw new Error('Response exceeds 1 MiB.'); }
        for(let i=0;i<value.length;i+=8192) text+=String.fromCharCode(...value.subarray(i,i+8192));
      }
    }
    const headers={};
    for(const key of ['content-type','content-language','last-modified','etag','cache-control'])
      if(response.headers.has(key)) headers[key]=response.headers.get(key);
    return {status:response.status,statusText:response.statusText,url:response.url,headers,data:btoa(text)};
  } finally { clearTimeout(timer); }
}"#;

impl Run<'_> {
    pub(super) fn site_fetch(&self, a: &Value) -> Handled {
        let target = self.target(a)?;
        self.tab_ready(target)?;
        let doc = self.top_document(target)?;
        Self::workable(target, &doc.2)?;
        let current = url::Url::parse(&doc.2).map_err(|_| bad("Open a web page first."))?;
        let mut url = current
            .join(text(a, "url")?)
            .map_err(|_| bad("Invalid resource URL."))?;
        url.set_fragment(None);
        if !matches!(url.scheme(), "http" | "https")
            || current.origin() != url.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || !policy::allowed_agent_url(url.as_str())
        {
            return Err(bad(
                "Choose an HTTP(S) resource from the same origin as the current tab.",
            ));
        }
        let method = text(a, "method")?;
        let credentials = text(a, "credentials")?;
        if !matches!(method, "GET" | "HEAD") || !matches!(credentials, "omit" | "same-origin") {
            return Err(bad("Unsupported fetch options."));
        }
        self.permit(OpClass::Read, &doc.2)?;
        self.permit(OpClass::Read, url.as_str())?;
        self.permitted(
            &PermissionRequest::Network { url: url.as_str() },
            Path::new(""),
        )?;
        if self.env.cancel.is_cancelled() {
            return Err(OpError::aborted());
        }
        if self.top_document(target)? != doc {
            return Err(bad("The tab navigated before the request."));
        }
        // Never replay a request after a navigation or an execution context failure.
        let world = self.world(target, "")?;
        let answer = self.call_in_world(
            target,
            &world,
            FETCH,
            json!([
                {"value":doc.2},{"value":url.as_str()},{"value":method},{"value":credentials}
            ]),
            false,
        )?;
        if self.top_document(target)? != doc {
            return Err(bad("The tab navigated during the request."));
        }
        if answer.get("exceptionDetails").is_some() {
            return Err(OpError::new("Could not read the resource. Check the address, redirect, response size and tab connection."));
        }
        let result = answer
            .pointer("/result/value")
            .filter(|v| v["data"].is_string())
            .ok_or_else(|| bad("Missing fetch response."))?;
        value(result.clone())
    }
}
