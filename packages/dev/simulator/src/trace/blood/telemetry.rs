// Reconstruct bench inputs from bounded values. Never forward a command line.
pub(super) fn observation(command: &str) -> Option<(&'static str, String)> {
    let value = command.strip_prefix("VANA ")?;
    for action in ["ACT", "BACK", "MOVE", "LOST"] {
        if value == action {
            return Some((action, String::new()));
        }
    }
    let (name, value) = value.split_once(' ')?;
    let (kind, max) = match name {
        "WHEEL" => ("WHEEL", 100_000),
        "GPS" => ("GPS", 100_000),
        "POWER" => ("POWER", 65_534),
        "HR" => ("HR", 255),
        "CADENCE" => ("CADENCE", 255),
        _ => return None,
    };
    if value == "?" && matches!(kind, "GPS" | "WHEEL") {
        return Some((kind, "?".to_owned()));
    }
    let number: u32 = value.parse().ok()?;
    (number <= max && number.to_string() == value).then(|| (kind, number.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_observation_values_cross_the_command_boundary() {
        for command in [
            "VANA WHEEL 8000\n0 ACT",
            "VANA WHEEL 100001",
            "VANA HR -1",
            "VANA POWER 65535",
            "VANA HR 000",
            "VANA GPS +0",
            "VANA ACT ACT",
            "SETTINGS SAVE",
            "VANA WHEEL ?\n0 BACK",
            "VANA PROFILE AGE 45",
            "WIFI JOIN WPA2 00 01",
            "PHONE OPEN",
            "VANA BLE HR 23 0000",
            "VANA HR ?",
            "VANA LOST ",
        ] {
            assert_eq!(observation(command), None, "{command}");
        }
        assert_eq!(observation("VANA WHEEL ?"), Some(("WHEEL", "?".to_owned())));
        assert_eq!(observation("VANA ACT"), Some(("ACT", String::new())));
        assert_eq!(
            observation("VANA GPS 100000"),
            Some(("GPS", "100000".to_owned()))
        );
        assert_eq!(
            observation("VANA POWER 300"),
            Some(("POWER", "300".to_owned()))
        );
    }
}
