//! One session per iOS process. A call stops at each I/O request so other
//! calls (notably a Bluetooth wake) can join the pass while it is waiting.
use super::{shapes::*, *};
use exact_data_seam::{FailureKind, Outcome, Response};
use std::ffi::{c_char, CStr, CString};

struct Session {
    vana: Vana,
    store: Store,
    reply: CString,
}

fn argument(v: &Json) -> Value {
    match v {
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or_default()),
        Json::Array(a) => Value::list(a.iter().map(argument).collect()),
        _ => Value::str(v.as_str().unwrap_or_default()),
    }
}

fn outcome(v: &Json) -> Outcome {
    if let Some(error) = v["error"].as_str() {
        return Outcome::Failed {
            kind: FailureKind::Network,
            message: error.into(),
        };
    }
    if let Some(storage) = v.get("storage") {
        return Outcome::Storage(storage.to_string().into_bytes());
    }
    let body = match v.get("native") {
        Some(reply) => reply.to_string().into_bytes(),
        None => match bytes(v, "base64") {
            Ok(b) => b,
            Err(message) => {
                return Outcome::Failed {
                    kind: FailureKind::Network,
                    message,
                }
            }
        },
    };
    Outcome::Response(Response {
        status: v["status"].as_u64().unwrap_or(200) as u16,
        headers: Vec::new(),
        body,
    })
}

fn result<T: ContractValue + ContractJson>(v: &Value) -> Result<Json, String> {
    let mut out = String::new();
    T::from_value(v)
        .ok_or("wrong result type")?
        .write_json(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(json!({ "result": out }))
}

impl Session {
    fn step(&mut self, input: &Json) -> Result<Json, String> {
        let name = input["source"].as_str().ok_or("missing source")?;
        let args: Vec<_> = input["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(argument)
            .collect();
        let answer = match input.get("reply") {
            None => self.vana.answer(&mut self.store, name, &args),
            Some(v) => self.vana.parse(&mut self.store, name, &args, outcome(v)),
        }
        .map_err(|e| e.to_string())?;
        let request = match answer {
            Answer::Now(v) => {
                return match name {
                    "wifi" => result::<Wifi>(&v),
                    "rides" => result::<Rides>(&v),
                    "today" => result::<Today>(&v),
                    "join" => result::<Joined>(&v),
                    "scan" | "forget" => result::<Done>(&v),
                    "fit" => result::<Fit>(&v),
                    _ => result::<Device>(&v),
                }
            }
            Answer::Later(r) => r,
        };
        if let Some(payload) = request.storage {
            let action: Json = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
            return Ok(json!({ "storage": action }));
        }
        if request.is_native() {
            let native: Json = serde_json::from_slice(&request.body).map_err(|e| e.to_string())?;
            return Ok(json!({ "native": native }));
        }
        let body_from = match request.body_from {
            Some(file) if file.start == 0 && file.end.is_none() => Some(file.path),
            Some(_) => return Err("VANA uploads whole files only".into()),
            None => None,
        };
        Ok(json!({ "http": {
            "url": request.url, "method": request.method, "bodyFrom": body_from,
            "timeout": request.timeout_ms, "headers": request.headers,
        }}))
    }

    fn call(&mut self, input: &Json) -> Json {
        let mut reply = self
            .step(input)
            .unwrap_or_else(|error| json!({ "error": error }));
        for write in self.store.take_writes() {
            reply["secrets"][write.name] = json!(write.value.map(|b| B64.encode(b)));
        }
        reply
    }
}

// Phone owns the handle and serializes access on the main actor. All
// inputs are NUL-terminated UTF-8. Swift copies each reply before the next call.
#[no_mangle]
unsafe extern "C" fn vana_open(input: *const c_char) -> *mut Session {
    let Ok(secrets) =
        serde_json::from_slice::<HashMap<String, String>>(CStr::from_ptr(input).to_bytes())
    else {
        return std::ptr::null_mut();
    };
    let vana = Vana::default();
    let store = Store::new(
        vana.grants(),
        secrets.into_iter().map(|(k, v)| (k, v.into_bytes())),
    );
    Box::into_raw(Box::new(Session {
        vana,
        store,
        reply: CString::default(),
    }))
}

#[no_mangle]
unsafe extern "C" fn vana_step(session: *mut Session, input: *const c_char) -> *const c_char {
    let session = &mut *session;
    let Ok(input) = serde_json::from_slice(CStr::from_ptr(input).to_bytes()) else {
        return std::ptr::null();
    };
    session.reply = CString::new(session.call(&input).to_string()).expect("JSON escapes NUL");
    session.reply.as_ptr()
}

#[no_mangle]
unsafe extern "C" fn vana_close(session: *mut Session) {
    drop(Box::from_raw(session));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_reads_the_manifest_and_radio_then_receives_a_named_record() {
        let handle = unsafe { vana_open(cr#"{"vana.bond":"bonded"}"#.as_ptr()) };
        let call = |input: Json| -> Json {
            let text = CString::new(input.to_string()).unwrap();
            let reply = unsafe { CStr::from_ptr(vana_step(handle, text.as_ptr())) };
            serde_json::from_slice(reply.to_bytes()).unwrap()
        };
        let mut read = json!({"source":"device", "args":[60]});
        assert_eq!(
            call(read.clone())["storage"]["args"]["path"],
            sync::MANIFEST
        );
        read["reply"] = json!({"storage":{"error":"ENOENT"}});
        assert_eq!(call(read.clone())["native"]["op"], "events");
        read["reply"] = json!({"native":{"events":[{"powered":"off"}],"unix_ms":100}});
        let reply = call(read);
        let device: Json = serde_json::from_str(reply["result"].as_str().unwrap()).unwrap();
        assert_eq!(device["connection"], "bluetooth_unavailable");
        let rider = r#"{"id":"a","name":"Sam","token":"signed","login":"one"}"#;
        let change = call(json!({"source":"account", "args":[rider]}));
        assert_eq!(change["secrets"][RIDER], B64.encode(rider));
        assert!(!change["storage"].to_string().contains("signed"));
        unsafe { vana_close(handle) };
    }
}
