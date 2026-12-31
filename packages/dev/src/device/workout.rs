//! A structured workout from JSON, as today's workout on VANA.
//!
//! ```json
//! {"name": "OVER UNDERS", "test": "twenty", "steps": [
//!   {"intensity": "warmup", "minutes": 10, "ftp": [50, 65]},
//!   {"repeat": 3, "steps": [
//!     {"intensity": "work", "minutes": 2, "ftp": [92, 96], "note": "UNDER"},
//!     {"intensity": "work", "seconds": 60, "ftp": [104, 108]}]},
//!   {"intensity": "cooldown", "km": 2, "heart_zone": 1}]}
//! ```
//!
//! A step's length is one of `seconds`, `minutes`, `metres` or `km` (100 m at
//! least), or `"open": true` (until the rider presses MARK). Its target is at
//! most one of `ftp` [low, high] %, `watts`, `heart_zone` 1-5, `lthr` %,
//! `cadence` rpm or `ramp` {start, step, every}; none is a free ride. `test`
//! may be `twenty` or `ramp`. The bytes are the workout codec's
//! (`packages/firmware/vana-domain/src/workout/codec.rs`). The file goes onto FILES as
//! `workouts/today.vw`, read back, and VANA reads it (`WORKOUT LOAD`).

use serde_json::{Map, Value, json};

use crate::Result;

const VERSION: u8 = 2;
const NAME_BYTES: usize = 20;
const MAX_STEPS: usize = 12;
const MAX_BLOCKS: usize = 8;
const MIN_DISTANCE_M: u64 = 100;
const INTENSITIES: [&str; 5] = ["warmup", "work", "recovery", "cooldown", "test"];
/// Length key, its kind (0 time, 1 distance) and its scale to seconds or metres.
const LENGTHS: [(&str, u8, u64); 4] = [
    ("seconds", 0, 1),
    ("minutes", 0, 60),
    ("metres", 1, 1),
    ("km", 1, 1000),
];
/// Range target key, its code and its top.
const RANGES: [(&str, u8, u64); 4] = [
    ("ftp", 1, 0xFF),
    ("watts", 2, 0xFFFF),
    ("lthr", 4, 0xFF),
    ("cadence", 5, 0xFF),
];

/// Upper-case printable ASCII of at most NAME_BYTES, as the device keeps names.
fn text(value: &Value, what: &str) -> Result<Vec<u8>> {
    let value = value.as_str().ok_or(format!("{what} must be text"))?;
    let encoded: Vec<u8> = value
        .to_uppercase()
        .chars()
        .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
        .collect();
    if encoded.len() > NAME_BYTES || encoded.iter().any(|b| !(0x20..=0x7E).contains(b)) {
        return Err(format!(
            "{what} must be at most {NAME_BYTES} printable ASCII characters: {value:?}"
        ));
    }
    Ok(encoded)
}

fn whole(value: &Value, what: &str, low: u64, high: u64) -> Result<u64> {
    value
        .as_u64()
        .filter(|value| (low..=high).contains(value))
        .ok_or(format!("{what} must be a whole number in {low}..{high}"))
}

fn length(step: &Map<String, Value>) -> Result<(u8, u32)> {
    let kinds: Vec<&str> = LENGTHS
        .iter()
        .map(|(key, ..)| *key)
        .chain(["open"])
        .filter(|key| step.contains_key(*key))
        .collect();
    let [kind] = kinds.as_slice() else {
        return Err(format!(
            "a step needs exactly one length of seconds, minutes, metres, km or open: {}",
            Value::Object(step.clone())
        ));
    };
    if *kind == "open" {
        if step["open"] != Value::Bool(true) {
            return Err("\"open\" must be true".into());
        }
        return Ok((2, 0));
    }
    let (_, code, scale) = LENGTHS.iter().find(|(key, ..)| key == kind).unwrap();
    let amount = &step[*kind];
    let scaled = match (amount.as_u64(), amount.as_f64()) {
        (Some(whole), _) => Some(whole * scale),
        (None, Some(value)) if value >= 0.0 && (value * *scale as f64).fract() == 0.0 => {
            Some((value * *scale as f64) as u64)
        }
        _ => None,
    };
    let unit = if *code == 0 { "seconds" } else { "metres" };
    let scaled = scaled.ok_or(format!("{kind} must be whole {unit}"))?;
    let amount = if *code == 0 {
        whole(&json!(scaled), kind, 1, 0xFFFF)?
    } else {
        // The device refuses distance steps under 100 m (`MIN_DISTANCE_M`).
        whole(
            &json!(scaled),
            &format!("{kind} in metres"),
            MIN_DISTANCE_M,
            0xFFFF_FFFF,
        )?
    };
    Ok((*code, amount as u32))
}

fn target(step: &Map<String, Value>) -> Result<(u8, [u16; 3])> {
    let kinds: Vec<&str> = RANGES
        .iter()
        .map(|(key, ..)| *key)
        .chain(["heart_zone", "ramp"])
        .filter(|key| step.contains_key(*key))
        .collect();
    let kind = match kinds.as_slice() {
        [] => return Ok((0, [0; 3])),
        [kind] => *kind,
        _ => {
            return Err(format!(
                "a step has at most one target: {}",
                Value::Object(step.clone())
            ));
        }
    };
    let value = &step[kind];
    match kind {
        "heart_zone" => Ok((3, [whole(value, "heart_zone", 1, 5)? as u16, 0, 0])),
        "ramp" => {
            let ramp = value
                .as_object()
                .filter(|ramp| ramp.len() == 3)
                .ok_or("ramp needs start, step and every")?;
            let mut values = [0u16; 3];
            for (slot, key) in values.iter_mut().zip(["start", "step", "every"]) {
                let part = ramp.get(key).ok_or("ramp needs start, step and every")?;
                *slot = whole(part, &format!("ramp {key}"), 1, 0xFFFF)? as u16;
            }
            Ok((6, values))
        }
        _ => {
            let (_, code, top) = RANGES.iter().find(|(key, ..)| *key == kind).unwrap();
            let bounds = value
                .as_array()
                .filter(|bounds| bounds.len() == 2)
                .ok_or(format!("{kind} needs [low, high]"))?;
            let low = whole(&bounds[0], kind, 1, *top)?;
            let high = whole(&bounds[1], kind, 1, *top)?;
            if low > high {
                return Err(format!("{kind} low is above high"));
            }
            Ok((*code, [low as u16, high as u16, 0]))
        }
    }
}

fn encode_step(step: &Value) -> Result<Vec<u8>> {
    let step = step.as_object().ok_or("steps must be objects")?;
    let intensity = step
        .get("intensity")
        .and_then(Value::as_str)
        .and_then(|name| INTENSITIES.iter().position(|known| *known == name))
        .ok_or(format!(
            "intensity must be one of {}: {}",
            INTENSITIES.join(", "),
            Value::Object(step.clone())
        ))?;
    let known = |key: &str| {
        matches!(key, "intensity" | "note" | "open" | "heart_zone" | "ramp")
            || LENGTHS.iter().any(|(name, ..)| *name == key)
            || RANGES.iter().any(|(name, ..)| *name == key)
    };
    let unknown: Vec<&String> = step.keys().filter(|key| !known(key)).collect();
    if !unknown.is_empty() {
        return Err(format!("unknown step fields {unknown:?}"));
    }
    let note = text(step.get("note").unwrap_or(&json!("")), "note")?;
    let (length_kind, amount) = length(step)?;
    let (target_kind, values) = target(step)?;
    let mut bytes = vec![intensity as u8, length_kind];
    bytes.extend_from_slice(&amount.to_le_bytes());
    bytes.push(target_kind);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&[0, note.len() as u8]);
    bytes.extend_from_slice(&note);
    Ok(bytes)
}

/// A workout from JSON as the device's upload bytes, CRC32 trailer included.
pub fn encode(workout: &Value) -> Result<Vec<u8>> {
    let object = workout
        .as_object()
        .filter(|object| object.get("steps").is_some_and(Value::is_array))
        .ok_or("a workout is an object with a name and steps")?;
    let unknown: Vec<&String> = object
        .keys()
        .filter(|key| !matches!(key.as_str(), "name" | "test" | "steps"))
        .collect();
    if !unknown.is_empty() {
        return Err(format!("unknown workout fields {unknown:?}"));
    }
    let test = match object.get("test") {
        None | Some(Value::Null) => 0,
        Some(test) if test == "twenty" => 1,
        Some(test) if test == "ramp" => 2,
        Some(_) => return Err("test must be twenty or ramp".into()),
    };
    let name = text(object.get("name").unwrap_or(&json!("")), "name")?;
    if name.iter().all(|&b| b == b' ') {
        return Err("a workout needs a name".into());
    }
    let mut steps = Vec::new();
    let mut blocks = Vec::new();
    for item in object["steps"].as_array().unwrap() {
        let Some(group) = item.as_object().filter(|item| item.contains_key("repeat")) else {
            steps.push(item);
            continue;
        };
        if group.len() != 2 || !group.contains_key("steps") {
            return Err("a repeat group has only repeat and steps".into());
        }
        let inner = group["steps"]
            .as_array()
            .filter(|inner| {
                !inner.is_empty() && inner.iter().all(|step| step.get("repeat").is_none())
            })
            .ok_or("a repeat group holds one or more plain steps")?;
        let runs = whole(&group["repeat"], "repeat", 1, 0xFF)? as u8;
        blocks.push([steps.len() as u8, inner.len() as u8, runs]);
        steps.extend(inner);
    }
    if !(1..=MAX_STEPS).contains(&steps.len()) {
        return Err(format!("a workout has 1..{MAX_STEPS} steps"));
    }
    if blocks.len() > MAX_BLOCKS {
        return Err(format!("a workout has at most {MAX_BLOCKS} repeat groups"));
    }
    let mut body = b"VW".to_vec();
    body.extend_from_slice(&[VERSION, test, name.len() as u8]);
    body.extend_from_slice(&name);
    body.extend_from_slice(&[steps.len() as u8, blocks.len() as u8]);
    for step in steps {
        body.extend(encode_step(step)?);
    }
    for block in blocks {
        body.extend_from_slice(&block);
    }
    let crc = crc32fast::hash(&body);
    body.extend_from_slice(&crc.to_le_bytes());
    Ok(body)
}

/// The workout name as VANA keeps and replies it: no trailing spaces, a space as `_`.
fn kept_name(name: &[u8]) -> String {
    String::from_utf8_lossy(name)
        .trim_end_matches(' ')
        .replace(' ', "_")
}

/// Whether the reply to `WORKOUT LOAD` names the workout whose name bytes were
/// `sent`: VANA kept the whole name, or cut it on a character to fit its
/// screens (its caption face, which the host cannot measure) and dropped the
/// space the cut left at the end.
pub fn read_back(sent: &[u8], reply: &str) -> bool {
    let Some(rest) = reply.strip_prefix("workout=") else {
        return false;
    };
    let full = kept_name(sent);
    let kept = rest.split(' ').next().unwrap_or("");
    kept == full
        || (!kept.is_empty() && kept != "none" && full.starts_with(kept) && !kept.ends_with('_'))
}

pub fn sent_name(data: &[u8]) -> &[u8] {
    &data[5..5 + usize::from(data[4])]
}

pub fn kept(data: &[u8]) -> String {
    kept_name(sent_name(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workout_encodes_its_steps_and_repeat_blocks() {
        let workout = json!({"name": "Over unders", "steps": [
            {"intensity": "warmup", "minutes": 10, "ftp": [50, 65]},
            {"repeat": 3, "steps": [
                {"intensity": "work", "minutes": 2, "ftp": [92, 96], "note": "under"},
                {"intensity": "work", "seconds": 60, "ftp": [104, 108]}]},
            {"intensity": "cooldown", "km": 2, "heart_zone": 1}]});
        let data = encode(&workout).unwrap();
        assert_eq!(&data[..5], b"VW\x02\x00\x0b");
        assert_eq!(sent_name(&data), b"OVER UNDERS");
        assert_eq!(&data[16..18], [4, 1]);
        // The first step: warmup, a time of 600 s, an FTP range 50..65, no note.
        assert_eq!(
            &data[18..32],
            [0, 0, 0x58, 2, 0, 0, 1, 50, 0, 65, 0, 0, 0, 0]
        );
        let body = &data[..data.len() - 4];
        assert_eq!(data[data.len() - 4..], crc32fast::hash(body).to_le_bytes());
        assert_eq!(body[body.len() - 3..], [1, 2, 3]);
    }

    #[test]
    fn the_layout_matches_the_device_codec_pin() {
        // The same workout and bytes as `layout_is_pinned` in packages/firmware/vana-domain/src/workout/codec.rs.
        let data = encode(&json!({"name": "ab", "steps": [{"repeat": 2, "steps": [
            {"intensity": "work", "minutes": 5, "ftp": [90, 95], "note": "go"}]}]}))
        .unwrap();
        let mut body = b"VW\x02\x00\x02AB\x01\x01".to_vec();
        body.extend_from_slice(&[1, 0, 0x2C, 0x01, 0, 0, 1, 90, 0, 95, 0, 0, 0, 0, 2]);
        body.extend_from_slice(b"GO");
        body.extend_from_slice(&[0, 1, 2]);
        let crc = crc32fast::hash(&body);
        body.extend_from_slice(&crc.to_le_bytes());
        assert_eq!(data, body);
    }

    #[test]
    fn invalid_workouts_are_refused_with_the_reason() {
        let refused = |workout: Value| encode(&workout).unwrap_err();
        assert!(
            refused(json!({"name": "X", "steps": [{"intensity": "work"}]}))
                .contains("exactly one length")
        );
        assert!(
            refused(json!({"name": "X", "steps": [{"intensity": "work", "metres": 50}]}))
                .contains("100..")
        );
        assert!(
            refused(
                json!({"name": "X", "steps": [{"intensity": "work", "open": true, "ftp": [9, 5]}]})
            )
            .contains("low is above high")
        );
        assert!(
            refused(json!({"name": "X", "steps": [], "tss": 4})).contains("unknown workout fields")
        );
        assert!(
            refused(json!({"name": " ", "steps": [{"intensity": "work", "open": true}]}))
                .contains("needs a name")
        );
    }

    #[test]
    fn a_name_vana_cut_to_fit_still_reads_back() {
        assert!(read_back(
            b"WARMUP TEMPO WORKOUT",
            "workout=WARMUP_TEMPO steps=4"
        ));
        assert!(read_back(b"EASY ", "workout=EASY"));
        assert!(!read_back(b"WARMUP TEMPO", "workout=WARMUP_ steps=4"));
        assert!(!read_back(b"EASY", "workout=none"));
    }
}
