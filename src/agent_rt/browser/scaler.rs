//! Making an image smaller with the canvas of a hidden browser context
//! (docs/CEF_R5_CONTEXT.md, 2.4 and 14.3). Nothing in this crate decodes an
//! image; the browser does, in a renderer process of its own.
//!
//! Every image gets a hidden context of its own, made for it and closed
//! after it: the context has no network and no storage (docs/CEF_R3_REPL.md,
//! 2.2), it holds nothing between two images, and an image that is too much
//! for the renderer takes that renderer down and nothing else. No code of a
//! model runs there: the context of a session's `repl` tool is another one.
//!
//! The bytes travel as base64 text in `Runtime.evaluate` commands, a few
//! mebibytes each; the answer is a JPEG as base64. One image at a time.

use super::engine::{BrowserEngine, Endpoint};
use super::{BrowserHost, OpError};
use crate::agent_rt::clock::CancelToken;
use crate::agent_rt::tools::{ImageLimits, ImageScaler, ScaledImage};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// How much of an image one command carries, before base64.
const CHUNK_BYTES: usize = 3 * 1024 * 1024;
/// How long decoding, scaling and encoding may take. The largest image the
/// canvas takes needed four seconds when this was measured.
const SCALE_TIMEOUT: Duration = Duration::from_secs(60);

pub const SCALER_UNAVAILABLE: &str = "the browser that scales images did not answer";

/// What runs in the hidden context. `push` takes the image piece by piece;
/// `run` decodes it, draws it into a canvas no larger than the limits and
/// encodes the canvas as a JPEG, smaller again while the file is too large.
/// A see-through image is drawn on white, as a page would show it.
pub const SCALER_JS: &str = r#"(() => {
  'use strict';
  const parts = [];
  const decode = (text) => {
    if (typeof Uint8Array.fromBase64 === 'function') return Uint8Array.fromBase64(text);
    const binary = atob(text);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
    return bytes;
  };
  const encode = (bytes) => {
    if (typeof bytes.toBase64 === 'function') return bytes.toBase64();
    let binary = '';
    for (let i = 0; i < bytes.length; i += 32768) binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 32768));
    return btoa(binary);
  };
  globalThis.__naruScale = {
    push(text) { parts.push(decode(text)); return parts.length; },
    async run(config) {
      const started = performance.now();
      const bitmap = await createImageBitmap(new Blob(parts.splice(0), { type: config.mime }));
      const decoded = performance.now();
      try {
        const originalWidth = bitmap.width, originalHeight = bitmap.height;
        const fit = Math.min(1, config.maxWidth / originalWidth, config.maxHeight / originalHeight);
        let width = Math.max(1, Math.round(originalWidth * fit));
        let height = Math.max(1, Math.round(originalHeight * fit));
        for (let attempt = 0; attempt < 8; attempt++) {
          const canvas = new OffscreenCanvas(width, height);
          const context = canvas.getContext('2d');
          if (!context) throw new Error('no canvas of ' + width + 'x' + height);
          context.fillStyle = '#ffffff';
          context.fillRect(0, 0, width, height);
          context.imageSmoothingEnabled = true;
          context.imageSmoothingQuality = 'high';
          context.drawImage(bitmap, 0, 0, width, height);
          const made = await canvas.convertToBlob({ type: 'image/jpeg', quality: config.quality });
          if (made.type !== 'image/jpeg') throw new Error('the canvas made ' + made.type);
          if (made.size <= config.maxBytes) {
            const data = encode(new Uint8Array(await made.arrayBuffer()));
            return JSON.stringify({
              width, height, originalWidth, originalHeight, data,
              decodeMs: Math.round(decoded - started), totalMs: Math.round(performance.now() - started),
            });
          }
          if (width === 1 && height === 1) break;
          width = Math.max(1, Math.round(width * 0.75));
          height = Math.max(1, Math.round(height * 0.75));
        }
        throw new Error('the image stays too large');
      } finally {
        bitmap.close();
      }
    },
  };
  return 'ready';
})()"#;

/// The hidden context of one image; closed when the image is done, however
/// that ends.
struct ScalerContext<'a> {
    engine: &'a dyn BrowserEngine,
    key: String,
}

impl Drop for ScalerContext<'_> {
    fn drop(&mut self) {
        self.engine.close_context(&self.key);
    }
}

fn dimension(value: &Value, name: &str) -> Option<u32> {
    value[name]
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .filter(|number| *number > 0)
}

impl BrowserHost {
    /// The image within `limits`, made by the canvas of a hidden context.
    /// Blocks the calling thread until the browser has answered; belongs on
    /// the thread of a tool call.
    pub fn scale_image(
        &self,
        bytes: &[u8],
        mime_type: &str,
        limits: &ImageLimits,
        cancel: Option<&CancelToken>,
    ) -> Result<ScaledImage, OpError> {
        let engine = self.engine()?;
        // Each image is held in memory several times over while it is made
        // smaller.
        let _turn = self.scaling.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(OpError::aborted());
        }
        let key = format!("naru-image-scaler-{}", self.new_id());
        self.ask(
            "create_context",
            self.options().context_timeout,
            cancel,
            |id| engine.create_context(id, &key),
        )?;
        let context = ScalerContext {
            engine: engine.as_ref(),
            key,
        };
        let endpoint = Endpoint::Context(context.key.clone());
        let evaluate = |expression: String, timeout: Duration| -> Result<Value, OpError> {
            let sent = self.start(
                engine.as_ref(),
                &endpoint,
                None,
                "Runtime.evaluate",
                json!({"expression": expression, "awaitPromise": true, "returnByValue": true}),
            );
            let answer = self.wait(sent, timeout, cancel)?;
            if !answer["exceptionDetails"].is_null() {
                let said = answer["exceptionDetails"]["exception"]["description"]
                    .as_str()
                    .or_else(|| answer["exceptionDetails"]["text"].as_str())
                    .unwrap_or("the image could not be decoded");
                // The first line: what went wrong, without the stack.
                let line: String = said
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect();
                return Err(OpError::new(line));
            }
            Ok(answer["result"]["value"].clone())
        };
        let step = self.options().command_timeout;
        evaluate(SCALER_JS.to_owned(), step)?;
        for chunk in bytes.chunks(CHUNK_BYTES) {
            // Base64 has no character a string literal would end with.
            let piece = STANDARD.encode(chunk);
            evaluate(format!("globalThis.__naruScale.push(\"{piece}\")"), step)?;
        }
        let config = json!({
            "mime": mime_type,
            "maxWidth": limits.max_width,
            "maxHeight": limits.max_height,
            "maxBytes": limits.max_bytes,
            "quality": f64::from(limits.jpeg_quality.clamp(1, 100)) / 100.0,
        });
        let made = evaluate(
            format!("globalThis.__naruScale.run({config})"),
            SCALE_TIMEOUT,
        )?;
        drop(context);
        let unavailable = || OpError::new(SCALER_UNAVAILABLE);
        let made: Value = made
            .as_str()
            .and_then(|text| serde_json::from_str(text).ok())
            .ok_or_else(unavailable)?;
        let data = made["data"]
            .as_str()
            .and_then(|text| STANDARD.decode(text).ok())
            .filter(|data| !data.is_empty())
            .ok_or_else(unavailable)?;
        let size = |name: &str| dimension(&made, name).ok_or_else(unavailable);
        Ok(ScaledImage {
            bytes: data,
            mime_type: "image/jpeg".into(),
            width: size("width")?,
            height: size("height")?,
            original_width: size("originalWidth")?,
            original_height: size("originalHeight")?,
        })
    }
}

/// The scaler a runtime is handed: the canvas of the browser host.
pub struct CanvasScaler(pub Arc<BrowserHost>);

impl ImageScaler for CanvasScaler {
    fn scale(
        &self,
        bytes: &[u8],
        mime_type: &str,
        limits: &ImageLimits,
        cancel: &CancelToken,
    ) -> Result<ScaledImage, String> {
        self.0
            .scale_image(bytes, mime_type, limits, Some(cancel))
            .map_err(|error| error.message)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::FakeEngine;
    use super::super::{BrowserOptions, NO_BROWSER};
    use super::*;
    use crate::agent_rt::clock::CancelReason;
    use crate::file_attach::samples;
    use std::sync::Mutex;

    fn host(engine: &Arc<FakeEngine>) -> Arc<BrowserHost> {
        let host = BrowserHost::new(BrowserOptions {
            command_timeout: Duration::from_secs(5),
            context_timeout: Duration::from_secs(5),
            ..BrowserOptions::default()
        });
        host.attach_engine(Arc::new(Arc::clone(engine)));
        host
    }

    /// A context that plays the scaler: it collects what was pushed and
    /// answers `run` with `answer`.
    fn play(engine: &Arc<FakeEngine>, answer: Result<Value, &'static str>) -> Arc<Mutex<Vec<u8>>> {
        let pushed = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&pushed);
        engine.on_context(move |_, method, params| {
            if method != "Runtime.evaluate" {
                return None;
            }
            let expression = params["expression"].as_str().unwrap_or_default();
            let text = |value: &str| Ok(json!({"result": {"type": "string", "value": value}}));
            if expression == SCALER_JS {
                return Some(text("ready"));
            }
            if let Some(piece) = expression
                .strip_prefix("globalThis.__naruScale.push(\"")
                .and_then(|rest| rest.strip_suffix("\")"))
            {
                seen.lock()
                    .unwrap()
                    .extend(STANDARD.decode(piece).unwrap());
                return Some(Ok(json!({"result": {"type": "number", "value": 1}})));
            }
            if expression.starts_with("globalThis.__naruScale.run(") {
                return Some(match &answer {
                    Ok(made) => text(&made.to_string()),
                    Err(thrown) => Ok(json!({"result": {"type": "object"}, "exceptionDetails": {
                        "text": "Uncaught (in promise)",
                        "exception": {"description": format!("{thrown}\n    at run (<anonymous>:1:1)")},
                    }})),
                });
            }
            None
        });
        pushed
    }

    #[test]
    fn an_image_goes_to_a_context_of_its_own_in_pieces_and_comes_back_smaller() {
        let engine = FakeEngine::new();
        let jpeg = samples::jpeg(2_000, 1_500);
        let pushed = play(
            &engine,
            Ok(json!({"width": 2000, "height": 1500, "originalWidth": 8000,
                "originalHeight": 6000, "data": STANDARD.encode(&jpeg)})),
        );
        let host = host(&engine);
        // Seven mebibytes: three pieces.
        let original: Vec<u8> = (0..7 * 1024 * 1024)
            .map(|index| (index % 251) as u8)
            .collect();
        let scaled = host
            .scale_image(&original, "image/png", &ImageLimits::MODEL, None)
            .unwrap();
        assert_eq!(
            scaled,
            ScaledImage {
                bytes: jpeg,
                mime_type: "image/jpeg".into(),
                width: 2_000,
                height: 1_500,
                original_width: 8_000,
                original_height: 6_000,
            }
        );
        assert_eq!(*pushed.lock().unwrap(), original);
        engine.settle();
        // Made for this image and closed after it.
        let calls = engine.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        let key = calls[0].strip_prefix("create_context ").unwrap();
        assert!(key.starts_with("naru-image-scaler-"), "{key}");
        assert_eq!(calls[1], format!("close_context {key}"));
        let sent: Vec<String> = engine
            .sent()
            .iter()
            .map(|sent| {
                assert_eq!(sent.endpoint, Endpoint::Context(key.to_owned()));
                assert_eq!(sent.method, "Runtime.evaluate");
                assert_eq!(sent.params["awaitPromise"], true);
                assert_eq!(sent.params["returnByValue"], true);
                let expression = sent.params["expression"].as_str().unwrap();
                expression.chars().take(27).collect()
            })
            .collect();
        assert_eq!(sent.len(), 5, "{sent:?}");
        assert_eq!(sent[1], "globalThis.__naruScale.push");
        assert_eq!(sent[4], "globalThis.__naruScale.run(");
        let run = engine.sent()[4].params["expression"]
            .as_str()
            .unwrap()
            .to_owned();
        let config: Value = serde_json::from_str(
            run.strip_prefix("globalThis.__naruScale.run(")
                .and_then(|rest| rest.strip_suffix(')'))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            config,
            json!({"mime": "image/png", "maxWidth": 2000, "maxHeight": 2000,
                "maxBytes": 4_718_592, "quality": 0.8})
        );
        // The next image gets another context.
        host.scale_image(&[1, 2, 3], "image/gif", &ImageLimits::MODEL, None)
            .unwrap();
        engine.settle();
        let calls = engine.calls();
        assert_ne!(calls[2], calls[0]);
        assert_eq!(calls.len(), 4);
    }

    #[test]
    fn what_the_canvas_cannot_do_is_an_error_and_the_context_is_closed() {
        let engine = FakeEngine::new();
        play(
            &engine,
            Err("InvalidStateError: The source image could not be decoded."),
        );
        let host = host(&engine);
        let error = host
            .scale_image(b"not an image", "image/png", &ImageLimits::MODEL, None)
            .unwrap_err();
        assert_eq!(
            error.message,
            "InvalidStateError: The source image could not be decoded."
        );
        engine.settle();
        let calls = engine.calls();
        assert!(
            calls[1].starts_with("close_context naru-image-scaler-"),
            "{calls:?}"
        );

        // An answer that is no scaled image.
        for answer in [
            json!({"width": 10, "height": 10, "originalWidth": 20, "originalHeight": 20, "data": ""}),
            json!({"width": 0, "height": 10, "originalWidth": 20, "originalHeight": 20, "data": "AAAA"}),
            json!({"width": 10, "height": 10, "data": "AAAA"}),
            json!({"width": 10, "height": 10, "originalWidth": 20, "originalHeight": 20, "data": "***"}),
            json!("nonsense"),
        ] {
            let engine = FakeEngine::new();
            play(&engine, Ok(answer.clone()));
            let error = host_error(&engine);
            assert_eq!(error, SCALER_UNAVAILABLE, "{answer}");
        }
    }

    fn host_error(engine: &Arc<FakeEngine>) -> String {
        host(engine)
            .scale_image(b"x", "image/png", &ImageLimits::MODEL, None)
            .unwrap_err()
            .message
    }

    #[test]
    fn without_a_browser_or_a_context_nothing_is_scaled() {
        let bare = BrowserHost::new(BrowserOptions::default());
        assert_eq!(
            bare.scale_image(b"x", "image/png", &ImageLimits::MODEL, None)
                .unwrap_err()
                .message,
            NO_BROWSER
        );
        let engine = FakeEngine::new();
        engine.fail_contexts(1);
        assert_eq!(host_error(&engine), "the hidden browser was not created");
        engine.settle();
        // No context was made, so none is closed.
        assert_eq!(engine.calls().len(), 1);
        // A run that was stopped does not start.
        let engine = FakeEngine::new();
        let cancel = CancelToken::new();
        cancel.cancel(CancelReason::Interrupt);
        let error = host(&engine)
            .scale_image(b"x", "image/png", &ImageLimits::MODEL, Some(&cancel))
            .unwrap_err();
        assert_eq!(error.name, super::super::ABORTED);
        engine.settle();
        assert!(engine.calls().is_empty());
    }

    #[test]
    fn the_scaler_of_a_runtime_is_the_canvas() {
        let engine = FakeEngine::new();
        play(
            &engine,
            Ok(
                json!({"width": 5, "height": 4, "originalWidth": 50, "originalHeight": 40,
                "data": STANDARD.encode(b"jpeg")}),
            ),
        );
        let scaler = CanvasScaler(host(&engine));
        let scaled = scaler
            .scale(b"x", "image/webp", &ImageLimits::MODEL, &CancelToken::new())
            .unwrap();
        assert_eq!((scaled.width, scaled.original_width), (5, 50));
        let engine = FakeEngine::new();
        play(&engine, Err("Error: the image stays too large"));
        let error = CanvasScaler(host(&engine))
            .scale(b"x", "image/webp", &ImageLimits::MODEL, &CancelToken::new())
            .unwrap_err();
        assert_eq!(error, "Error: the image stays too large");
    }

    #[test]
    fn the_script_keeps_the_proportions_and_fills_what_is_transparent() {
        // What the script does, as far as its text can show it.
        assert!(SCALER_JS.is_ascii());
        for part in [
            "createImageBitmap",
            "Math.min(1, config.maxWidth / originalWidth, config.maxHeight / originalHeight)",
            "context.fillStyle = '#ffffff'",
            "type: 'image/jpeg', quality: config.quality",
            "made.size <= config.maxBytes",
            "bitmap.close()",
        ] {
            assert!(SCALER_JS.contains(part), "{part}");
        }
    }
}
