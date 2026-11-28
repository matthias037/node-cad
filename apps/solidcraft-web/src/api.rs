//! Promise-based access to the running app's existing control channel.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::Duration;

use serde_json::{Value, json};
use solidcraft_ui_egui::ControlRequest;
use wasm_bindgen::{JsValue, closure::Closure};

const MAX_PENDING: usize = 256;
const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

struct Pending {
    reply: Receiver<Value>,
    resolve: js_sys::Function,
    reject: js_sys::Function,
}

#[derive(Clone)]
pub struct Api {
    sender: Sender<ControlRequest>,
    pending: Rc<RefCell<Vec<Pending>>>,
    ctx: egui::Context,
}

fn params(value: &JsValue) -> Result<Value, String> {
    if value.is_undefined() || value.is_null() {
        return Ok(json!({}));
    }
    let text = js_sys::JSON::stringify(value).ok().and_then(|v| v.as_string()).ok_or("params must be JSON serializable")?;
    if text.len() > MAX_JSON_BYTES {
        return Err("params exceed 16 MiB".into());
    }
    serde_json::from_str(&text).map_err(|e| format!("invalid params: {e}"))
}

fn error(message: &str) -> JsValue {
    js_sys::Error::new(message).into()
}

impl Api {
    pub fn install(sender: Sender<ControlRequest>, ctx: egui::Context) -> Result<Self, JsValue> {
        let api = Self { sender, pending: Rc::default(), ctx };
        let object = js_sys::Object::new();
        let request = api.clone();
        let execute = api.clone();
        let commands = api.clone();
        let inspect = api.clone();
        for (name, function) in [
            (
                // The name is read as a value, not as a string: an object passed by mistake
                // (`request({command, params})`) is refused with a message instead of trapping.
                "request",
                Closure::<dyn Fn(JsValue, JsValue) -> js_sys::Promise>::new(move |method: JsValue, value: JsValue| match method.as_string() {
                    Some(method) => request.request(&method, params(&value)),
                    None => js_sys::Promise::reject(&error(
                        "request(method, params): `method` must be a string such as \"document.inspect\"; to run a command, call execute(command, params)",
                    )),
                })
                .into_js_value(),
            ),
            (
                "execute",
                Closure::<dyn Fn(JsValue, JsValue) -> js_sys::Promise>::new(move |command: JsValue, value: JsValue| match command.as_string() {
                    Some(command) => execute.request("engine.execute", params(&value).map(|p| json!({"command": command, "params": p}))),
                    None => js_sys::Promise::reject(&error("execute(command, params): `command` must be a string such as \"solid.extrude\"")),
                })
                .into_js_value(),
            ),
            (
                // What commands wrote in the page (exports under /downloads/, stored designs): their
                // paths and sizes. A script, or an AI driving the page, finds its export here.
                "files",
                Closure::<dyn Fn(JsValue) -> js_sys::Promise>::new(move |prefix: JsValue| {
                    let prefix = prefix.as_string().unwrap_or_else(|| "/downloads/".into());
                    let list = js_sys::Array::new();
                    for (path, size) in solidcraft_engine::io::vfs::list(&prefix) {
                        let o = js_sys::Object::new();
                        let _ = js_sys::Reflect::set(&o, &"path".into(), &path.into());
                        let _ = js_sys::Reflect::set(&o, &"bytes".into(), &(size as f64).into());
                        list.push(&o);
                    }
                    js_sys::Promise::resolve(&JsValue::from(list))
                })
                .into_js_value(),
            ),
            (
                // The bytes of one of those files (a Uint8Array).
                "readFile",
                Closure::<dyn Fn(JsValue) -> js_sys::Promise>::new(move |path: JsValue| {
                    let Some(path) = path.as_string() else { return js_sys::Promise::reject(&error("readFile(path): `path` must be a string")) };
                    match solidcraft_engine::io::vfs::read(&path, 256 << 20) {
                        Ok(bytes) => js_sys::Promise::resolve(&JsValue::from(js_sys::Uint8Array::from(bytes.as_slice()))),
                        Err(e) => js_sys::Promise::reject(&error(&format!("{path}: {e}"))),
                    }
                })
                .into_js_value(),
            ),
            (
                // Hand one of those files to the person again as a download (the browser may have
                // blocked the one the export started, as it does for a page driven by a script).
                "download",
                Closure::<dyn Fn(JsValue) -> js_sys::Promise>::new(move |path: JsValue| {
                    let Some(path) = path.as_string() else { return js_sys::Promise::reject(&error("download(path): `path` must be a string")) };
                    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                    match solidcraft_engine::io::vfs::read(&path, 256 << 20).map_err(|e| e.to_string()).and_then(|b| crate::files::download(&name, &b)) {
                        Ok(()) => js_sys::Promise::resolve(&JsValue::TRUE),
                        Err(e) => js_sys::Promise::reject(&error(&format!("{path}: {e}"))),
                    }
                })
                .into_js_value(),
            ),
            ("version", JsValue::from_str(env!("CARGO_PKG_VERSION"))),
            ("commands", Closure::<dyn Fn() -> js_sys::Promise>::new(move || commands.request("engine.commands", Ok(json!({})))).into_js_value()),
            (
                "inspect",
                Closure::<dyn Fn(JsValue) -> js_sys::Promise>::new(move |value: JsValue| inspect.request("document.inspect", params(&value)))
                    .into_js_value(),
            ),
        ] {
            js_sys::Reflect::set(&object, &name.into(), &function)?;
        }
        let window = web_sys::window().ok_or_else(|| error("no window"))?;
        // `window.nodecad`; `window.solidcraft` is the name earlier releases used (compatibility
        // shim, docs/compatibility.md), so scripts written for them keep working.
        for name in ["nodecad", "solidcraft"] {
            js_sys::Reflect::set(&window, &name.into(), &object)?;
        }
        Ok(api)
    }

    fn request(&self, method: &str, params: Result<Value, String>) -> js_sys::Promise {
        let params = match params {
            Ok(params) => params,
            Err(message) => return js_sys::Promise::reject(&error(&message)),
        };
        if self.pending.borrow().len() >= MAX_PENDING {
            return js_sys::Promise::reject(&error("too many pending NØDE CAD requests (maximum 256)"));
        }
        js_sys::Promise::new(&mut |resolve, reject| {
            let (request, reply) = ControlRequest::new(method, params.clone());
            if self.sender.send(request).is_err() {
                let _ = reject.call1(&JsValue::UNDEFINED, &error("NØDE CAD is not running"));
                return;
            }
            self.pending.borrow_mut().push(Pending { reply, resolve, reject });
            self.ctx.request_repaint();
        })
    }

    pub fn poll(&self) {
        let mut completed = Vec::new();
        self.pending.borrow_mut().retain_mut(|pending| {
            let result = match pending.reply.try_recv() {
                Ok(reply) => {
                    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                        js_sys::JSON::parse(&reply.get("result").unwrap_or(&Value::Null).to_string())
                    } else {
                        Err(error(reply.get("error").and_then(Value::as_str).unwrap_or("NØDE CAD request failed")))
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => Err(error("NØDE CAD request dropped")),
            };
            completed.push((pending.resolve.clone(), pending.reject.clone(), result));
            false
        });
        // Release the queue before calling JavaScript, which can submit another request.
        for (resolve, reject, result) in completed {
            match result {
                Ok(value) => {
                    let _ = resolve.call1(&JsValue::UNDEFINED, &value);
                }
                Err(error) => {
                    let _ = reject.call1(&JsValue::UNDEFINED, &error);
                }
            }
        }
        if !self.pending.borrow().is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}
