//! The attached unit's `FITTED` reply against its device manifest: the
//! panel, buttons, owned flash ranges and fitted parts the image was built for.

use std::collections::BTreeMap;

use firmware_build::{Device, Owned};

const ERASE_SECTOR: u64 = 0x1000;
const SENSORS: [&str; 2] = ["barometer", "light"];

fn expected(device: &Device) -> Vec<(String, String)> {
    let model = &device.model;
    let buttons: Vec<String> = model
        .buttons
        .iter()
        .map(|button| match &button.role {
            Some(role) => format!("{}:{role}", button.id),
            None => button.id.to_string(),
        })
        .collect();
    let mut fields = vec![
        ("device".to_owned(), device.name().to_owned()),
        ("width".to_owned(), model.width.to_string()),
        ("height".to_owned(), model.height.to_string()),
        ("buttons".to_owned(), buttons.join(",")),
    ];
    for owned in &device.owned {
        if let Owned::Flash {
            region,
            offset,
            size,
            ..
        } = owned
        {
            fields.push((format!("{region}_offset"), offset.to_string()));
            fields.push((format!("{region}_size"), size.to_string()));
            fields.push((format!("{region}_erase"), ERASE_SECTOR.to_string()));
        }
    }
    fields
}

/// A number in the reply as decimal, whatever base it was written in.
fn normal(value: &str) -> String {
    let parsed = match value.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => value.parse().ok(),
    };
    parsed.map_or_else(|| value.to_owned(), |number| number.to_string())
}

/// Each way the reply differs from the manifest.
pub fn compare(device: &Device, reply: &BTreeMap<String, String>) -> Vec<String> {
    let get = |key: &str| reply.get(key).map(String::as_str);
    if get("device") != Some(device.name()) {
        return vec![format!(
            "wrong device: the unit is {:?}, the manifest is {:?}",
            get("device"),
            device.name()
        )];
    }
    let mut problems = Vec::new();
    for (key, want) in expected(device) {
        let got = get(&key).map(normal);
        if got.as_deref() != Some(want.as_str()) {
            problems.push(format!("{key}: unit {:?}, manifest {want:?}", get(&key)));
        }
    }
    let touch = !matches!(get("touch"), None | Some("unsupported"));
    if touch != device.model.touch {
        problems.push(format!(
            "touch: unit {:?}, manifest fitted={}",
            get("touch"),
            device.model.touch
        ));
    }
    let shutdown = device.model.fitted("shutdown");
    match get("shutdown") {
        Some("unknown") => {
            eprintln!(
                "note: shutdown=unknown is a runtime state, not a fitting; the unit cannot tell yet"
            );
        }
        got if got != Some(if shutdown { "supported" } else { "unsupported" }) => {
            problems.push(format!(
                "shutdown: unit {got:?}, manifest fitted={shutdown}"
            ));
        }
        _ => {}
    }
    for sensor in SENSORS {
        let want = device.model.fitted(sensor);
        if get(sensor) != Some(if want { "fitted" } else { "absent" }) {
            problems.push(format!(
                "{sensor}: unit {:?}, manifest fitted={want}",
                get(sensor)
            ));
        }
    }
    problems
}
