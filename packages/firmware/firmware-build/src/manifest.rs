use std::path::{Path, PathBuf};

use crate::Error;
use crate::value::{Table, Value, array, field, get, parse_document, string, table, uint};

pub const ERASE_SECTOR: u64 = 0x1000;
pub const HARDWARE_FEATURE: &str = "hardware";
pub const REGIONS: [&str; 5] = ["configuration", "data", "crash", "intent", "screens"];
pub const FITTED: [&str; 9] = [
    "gps",
    "ant",
    "ble",
    "wifi",
    "sound",
    "shutdown",
    "card",
    "barometer",
    "light",
];
pub const SENSORS: [&str; 2] = ["barometer", "light"];
const MEMORIES: [&str; 2] = ["psram", "ram"];
const ROLES: [&str; 3] = ["act", "back", "move"];
const MIN_BUTTONS: usize = 3;
const MAX_BUTTONS: usize = 8;
const MAX_BUTTON_ID: u64 = 255;
const SIDES: [&str; 4] = ["left", "right", "top", "bottom"];
const ALONG: u64 = 1000;
const MAX_PRODUCT_BYTES: usize = 15;
const MAX_FIT_PRODUCT: u64 = 0xFFFF;
const MAX_NAME: usize = 16;
const RESERVED_NAMES: [&str; 1] = ["virtual"];
const BASE_PANEL: (u64, u64) = (240, 320);
const MIN_SCALE_QUARTERS: u64 = 3;
const MAX_PANEL: (u64, u64) = (320, 512);
const PARTITION_TYPES: [(&str, &[&str]); 2] = [
    ("app", &["factory", "ota_0", "ota_1"]),
    ("data", &["ota", "phy", "nvs", "coredump"]),
];

/// The binutils and stack symbols of a firmware target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Architecture {
    pub target: &'static str,
    /// Prefix of the GCC binutils: `<prefix>nm`, `<prefix>objdump`, `<prefix>gcc`.
    pub binutils: &'static str,
    pub stack_start: &'static str,
    pub stack_end: &'static str,
    /// Address windows read through the flash and PSRAM cache, which a
    /// flash write turns off.
    pub cached: &'static [(u64, u64)],
}

const ARCHITECTURES: [Architecture; 1] = [Architecture {
    target: "xtensa-esp32s3-none-elf",
    binutils: "xtensa-esp32s3-elf-",
    stack_start: "_stack_start_cpu0",
    stack_end: "_stack_end_cpu0",
    cached: &[(0x3C00_0000, 0x3E00_0000), (0x4200_0000, 0x4400_0000)],
}];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub kind: String,
    pub subtype: String,
    pub offset: u64,
    pub size: u64,
}

impl Partition {
    pub fn end(&self) -> u64 {
        self.offset + self.size
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owned {
    /// Flash that survives power-off, inside the partition `within`.
    Flash {
        region: String,
        offset: u64,
        size: u64,
        within: String,
    },
    /// PSRAM or RAM, gone at power-off.
    Memory {
        region: String,
        memory: String,
        size: u64,
    },
}

impl Owned {
    pub fn region(&self) -> &str {
        match self {
            Owned::Flash { region, .. } | Owned::Memory { region, .. } => region,
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            Owned::Flash { size, .. } | Owned::Memory { size, .. } => *size,
        }
    }

    pub fn durable(&self) -> bool {
        matches!(self, Owned::Flash { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    pub id: u64,
    pub edge: String,
    pub at: u64,
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub name: String,
    pub product: String,
    pub fit_product: u64,
    pub width: u64,
    pub height: u64,
    pub touch: bool,
    pub buttons: Vec<Fixture>,
    /// Each of [`FITTED`], in that order.
    pub fitted: Vec<(String, bool)>,
    /// The memory-backed owned ranges, in manifest order.
    pub memory: Vec<Owned>,
}

impl Model {
    pub fn fitted(&self, fact: &str) -> bool {
        self.fitted
            .iter()
            .find(|(name, _)| name == fact)
            .is_some_and(|(_, fitted)| *fitted)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub root: PathBuf,
    pub chip: String,
    pub target: String,
    pub package: String,
    pub bin: String,
    pub flash_size: u64,
    pub flash_mode: String,
    pub flash_freq: String,
    pub app_partition: String,
    pub stack_budget: u64,
    /// Bytes of the app core's stack, a static in internal RAM.
    pub app_stack: u64,
    /// Functions that must run with the flash cache off: in RAM, calling
    /// nothing, reaching no cached address.
    pub ram_only: Vec<String>,
    /// Variant name and the cargo feature it adds, in manifest order.
    pub variants: Vec<(String, String)>,
    pub partition_table: u64,
    pub partitions: Vec<Partition>,
    pub owned: Vec<Owned>,
    pub model: Model,
}

impl Device {
    pub fn name(&self) -> &str {
        &self.model.name
    }

    /// The cargo features of the image `variant` names, or of the firmware.
    pub fn features(&self, variant: Option<&str>) -> Result<String, Error> {
        let Some(variant) = variant else {
            return Ok(HARDWARE_FEATURE.to_owned());
        };
        match self.variants.iter().find(|(name, _)| name == variant) {
            Some((_, feature)) => Ok(format!("{HARDWARE_FEATURE},{feature}")),
            None => {
                let mut known: Vec<&str> = self.variants.iter().map(|(n, _)| n.as_str()).collect();
                known.sort_unstable();
                let known = if known.is_empty() {
                    "none".to_owned()
                } else {
                    known.join(", ")
                };
                refuse!(
                    "{} has no build variant {variant:?} (variants: {known})",
                    self.name()
                )
            }
        }
    }

    pub fn architecture(&self) -> Architecture {
        *ARCHITECTURES
            .iter()
            .find(|a| a.target == self.target)
            .expect("check_cargo admits only known targets")
    }

    /// The partition table espflash builds the image against. Never flash it.
    pub fn partition_csv(&self) -> String {
        let mut text = format!(
            "# Generated from packages/firmware/{}/device.toml by cargo dev build. Never flash this table.\n",
            self.name()
        );
        for p in &self.partitions {
            text += &format!(
                "{},{},{},{:#x},{:#x},\n",
                p.name, p.kind, p.subtype, p.offset, p.size
            );
        }
        text
    }

    fn partition(&self, name: &str) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.name == name)
    }

    fn slots(&self) -> Vec<&Partition> {
        self.partitions.iter().filter(|p| p.kind == "app").collect()
    }

    fn flash(&self) -> impl Iterator<Item = (&str, u64, u64, &str)> {
        self.owned.iter().filter_map(|range| match range {
            Owned::Flash {
                region,
                offset,
                size,
                within,
            } => Some((region.as_str(), *offset, *size, within.as_str())),
            Owned::Memory { .. } => None,
        })
    }

    fn image_cap(&self) -> u64 {
        let slots = self.slots();
        let mut room: Vec<u64> = slots.iter().map(|p| p.size).collect();
        for slot in &slots {
            room.extend(
                self.flash()
                    .filter(|(_, _, _, within)| *within == slot.name)
                    .map(|(_, offset, _, _)| offset - slot.offset),
            );
        }
        room.into_iter().min().unwrap_or(0)
    }
}

/// Every `packages/firmware/*/device.toml`, sorted by path.
pub fn devices(checkout: &Path) -> Result<Vec<Device>, Error> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(checkout.join("packages/firmware"))? {
        let manifest = entry?.path().join("device.toml");
        if manifest.is_file() {
            found.push(manifest);
        }
    }
    found.sort();
    found.iter().map(|path| parse(path)).collect()
}

/// The manifest `name` names, or the only one when `name` is `None`.
pub fn select(checkout: &Path, name: Option<&str>) -> Result<Device, Error> {
    if let Some(name) = name {
        let path = checkout
            .join("packages/firmware")
            .join(name)
            .join("device.toml");
        if !path.is_file() {
            refuse!("no device manifest {}", path.display());
        }
        return parse(&path);
    }
    let found = devices(checkout)?;
    if found.len() != 1 {
        let names: Vec<&str> = found.iter().map(Device::name).collect();
        refuse!(
            "pass --device: there are {} device manifests ({})",
            found.len(),
            names.join(", ")
        );
    }
    Ok(found.into_iter().next().expect("one manifest"))
}

/// Each device's model, then each test model in `test_models`, sorted by path.
pub fn models(devices: &[Device], test_models: &Path) -> Result<Vec<Model>, Error> {
    let mut found: Vec<Model> = devices.iter().map(|d| d.model.clone()).collect();
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(test_models)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "toml") {
            paths.push(path);
        }
    }
    paths.sort();
    for path in paths {
        found.push(parse_test_model(&path)?);
    }
    let mut shared: Vec<&str> = found
        .iter()
        .map(|m| m.name.as_str())
        .filter(|name| found.iter().filter(|m| m.name == *name).count() > 1)
        .collect();
    shared.sort_unstable();
    shared.dedup();
    if !shared.is_empty() {
        refuse!("two models share a name: {}", shared.join(", "));
    }
    Ok(found)
}

fn read(path: &Path) -> Result<Table, Error> {
    let text =
        std::fs::read_to_string(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
    parse_document(&text).map_err(|e| Error(format!("{}: {e}", path.display())))
}

fn located<T>(path: &Path, result: Result<T, Error>) -> Result<T, Error> {
    result.map_err(|e| Error(format!("{}: {e}", path.display())))
}

/// A device manifest, checked against every rule and against its crate's Cargo.toml.
pub fn parse(path: &Path) -> Result<Device, Error> {
    let raw = Value::Table(read(path)?);
    let root = path.parent().unwrap_or(Path::new("."));
    located(
        path,
        build(&raw, root).and_then(|device| check(device, root)),
    )
}

/// A simulator test model: a device without flash or a build.
pub fn parse_test_model(path: &Path) -> Result<Model, Error> {
    let raw = Value::Table(read(path)?);
    located(path, test_model(&raw, path))
}

fn test_model(raw: &Value, path: &Path) -> Result<Model, Error> {
    let top = table(
        raw,
        "the model",
        &["device", "panel", "controls", "fitted"],
        &["owned"],
    )?;
    let empty = Value::Table(Vec::new());
    let owned = table(
        get(top, "owned").unwrap_or(&empty),
        "[owned]",
        &[],
        &REGIONS,
    )?;
    let ranges = owned
        .iter()
        .map(|(region, value)| owned_range(region, value))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(flash) = ranges.iter().find(|r| r.durable()) {
        refuse!(
            "owned range {} must be memory-backed: a test model has no flash",
            flash.region()
        );
    }
    let model = build_model(top, ranges)?;
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if model.name != stem {
        refuse!(
            "[device].name {:?} must match its file name {stem:?}",
            model.name
        );
    }
    check_model(&model)?;
    Ok(model)
}

fn build(raw: &Value, root: &Path) -> Result<Device, Error> {
    let top = table(
        raw,
        "the manifest",
        &[
            "device",
            "build",
            "partitions",
            "owned",
            "panel",
            "controls",
            "fitted",
        ],
        &[],
    )?;
    let spec = table(
        field(top, "build"),
        "[build]",
        &[
            "chip",
            "target",
            "package",
            "bin",
            "flash",
            "app_partition",
            "stack_budget",
            "app_stack",
        ],
        &["variants", "ram_only"],
    )?;
    let flash = table(
        field(spec, "flash"),
        "[build].flash",
        &["size", "mode", "freq"],
        &[],
    )?;
    let layout = table(
        field(top, "partitions"),
        "[partitions]",
        &["table", "rows"],
        &[],
    )?;
    let partitions = array(field(layout, "rows"), "[partitions].rows")?
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let place = format!("[partitions] row {index}");
            let row = table(
                row,
                &place,
                &["name", "type", "subtype", "offset", "size"],
                &[],
            )?;
            Ok(Partition {
                name: string(field(row, "name"), &format!("{place} name"))?,
                kind: string(field(row, "type"), &format!("{place} type"))?,
                subtype: string(field(row, "subtype"), &format!("{place} subtype"))?,
                offset: uint(field(row, "offset"), &format!("{place} offset"))?,
                size: uint(field(row, "size"), &format!("{place} size"))?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let owned = table(field(top, "owned"), "[owned]", &REGIONS, &[])?
        .iter()
        .map(|(region, value)| owned_range(region, value))
        .collect::<Result<Vec<_>, _>>()?;
    let memory = owned.iter().filter(|r| !r.durable()).cloned().collect();
    let model = build_model(top, memory)?;
    let variants = match get(spec, "variants") {
        None => Vec::new(),
        Some(Value::Table(entries)) => entries
            .iter()
            .map(|(name, feature)| {
                Ok((
                    name.clone(),
                    string(feature, &format!("[build].variants.{name}"))?,
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?,
        Some(_) => refuse!("[build].variants must be a table"),
    };
    Ok(Device {
        root: root.to_owned(),
        chip: string(field(spec, "chip"), "[build].chip")?,
        target: string(field(spec, "target"), "[build].target")?,
        package: string(field(spec, "package"), "[build].package")?,
        bin: string(field(spec, "bin"), "[build].bin")?,
        flash_size: size_bytes(&string(field(flash, "size"), "[build].flash.size")?)?,
        flash_mode: string(field(flash, "mode"), "[build].flash.mode")?,
        flash_freq: string(field(flash, "freq"), "[build].flash.freq")?,
        app_partition: string(field(spec, "app_partition"), "[build].app_partition")?,
        stack_budget: uint(field(spec, "stack_budget"), "[build].stack_budget")?,
        app_stack: uint(field(spec, "app_stack"), "[build].app_stack")?,
        ram_only: match get(spec, "ram_only") {
            None => Vec::new(),
            Some(names) => array(names, "[build].ram_only")?
                .iter()
                .map(|name| string(name, "[build].ram_only entry"))
                .collect::<Result<_, _>>()?,
        },
        variants,
        partition_table: uint(field(layout, "table"), "[partitions].table")?,
        partitions,
        owned,
        model,
    })
}

fn size_bytes(text: &str) -> Result<u64, Error> {
    match text.strip_suffix("MB") {
        Some(megabytes)
            if !megabytes.is_empty() && megabytes.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Ok(megabytes.parse::<u64>().map_err(|e| Error(e.to_string()))? << 20)
        }
        _ => refuse!("flash size {text:?} must be a whole number of MB, such as \"16MB\""),
    }
}

fn owned_range(region: &str, value: &Value) -> Result<Owned, Error> {
    let place = format!("[owned].{region}");
    if let Value::Table(entries) = value
        && get(entries, "memory").is_some()
    {
        let range = table(value, &place, &["memory", "size"], &[])?;
        let memory = string(
            field(range, "memory"),
            &format!("owned range {region} memory"),
        )?;
        let size = match field(range, "size") {
            Value::Int(size) if *size > 0 => *size as u64,
            _ => 0,
        };
        return Ok(Owned::Memory {
            region: region.to_owned(),
            memory,
            size,
        });
    }
    let range = table(value, &place, &["offset", "size", "within"], &[])?;
    Ok(Owned::Flash {
        region: region.to_owned(),
        offset: uint(field(range, "offset"), &format!("{place}.offset"))?,
        size: uint(field(range, "size"), &format!("{place}.size"))?,
        within: string(field(range, "within"), &format!("{place}.within"))?,
    })
}

fn build_model(top: &Table, memory: Vec<Owned>) -> Result<Model, Error> {
    let identity = table(
        field(top, "device"),
        "[device]",
        &["name", "product", "fit_product"],
        &[],
    )?;
    let panel = table(field(top, "panel"), "[panel]", &["width", "height"], &[])?;
    let controls = table(
        field(top, "controls"),
        "[controls]",
        &["touch", "buttons"],
        &[],
    )?;
    let buttons = array(field(controls, "buttons"), "[controls].buttons")?
        .iter()
        .enumerate()
        .map(|(index, button)| fixture(index, button))
        .collect::<Result<Vec<_>, _>>()?;
    let fitted = table(field(top, "fitted"), "[fitted]", &FITTED, &[])?;
    let wrong: Vec<&str> = FITTED
        .iter()
        .copied()
        .filter(|fact| !matches!(field(fitted, fact), Value::Bool(_)))
        .collect();
    if !wrong.is_empty() {
        refuse!("[fitted] {} must be true or false", wrong.join(", "));
    }
    let product = match field(identity, "product") {
        Value::Str(product) => product.clone(),
        other => refuse!(
            "[device].product {other} must be printable ASCII: the FIT product name is ASCII"
        ),
    };
    let fit_product = match field(identity, "fit_product") {
        Value::Int(fit) if (0..=MAX_FIT_PRODUCT as i64).contains(fit) => *fit as u64,
        other => {
            refuse!("[device].fit_product {other} must be an integer from 0 to {MAX_FIT_PRODUCT}")
        }
    };
    let touch = match field(controls, "touch") {
        Value::Bool(touch) => *touch,
        other => refuse!("[controls].touch {other} must be true or false"),
    };
    Ok(Model {
        name: string(field(identity, "name"), "[device].name")?,
        product,
        fit_product,
        width: uint(field(panel, "width"), "[panel].width")?,
        height: uint(field(panel, "height"), "[panel].height")?,
        touch,
        buttons,
        fitted: FITTED
            .iter()
            .map(|fact| {
                (
                    (*fact).to_owned(),
                    field(fitted, fact) == &Value::Bool(true),
                )
            })
            .collect(),
        memory,
    })
}

fn fixture(index: usize, button: &Value) -> Result<Fixture, Error> {
    let entries = table(
        button,
        &format!("[controls] button {index}"),
        &["id", "edge", "at"],
        &["role"],
    )?;
    let id = match field(entries, "id") {
        Value::Int(id) if (0..=MAX_BUTTON_ID as i64).contains(id) => *id as u64,
        _ => refuse!("button ids are integers from 0 to {MAX_BUTTON_ID}"),
    };
    let edge = match field(entries, "edge") {
        Value::Str(edge) if SIDES.contains(&edge.as_str()) => edge.clone(),
        other => refuse!(
            "button {id} edge {other} must be one of {}",
            SIDES.join(", ")
        ),
    };
    let at = match field(entries, "at") {
        Value::Int(at) if (0..=ALONG as i64).contains(at) => *at as u64,
        other => refuse!(
            "button {id} at {other} must be an integer from 0 to {ALONG}, thousandths along its edge"
        ),
    };
    let role = match get(entries, "role") {
        None => None,
        Some(Value::Str(role)) => Some(role.clone()),
        Some(other) => refuse!("button {id} role {other} must be a string"),
    };
    Ok(Fixture { id, edge, at, role })
}

fn check(device: Device, root: &Path) -> Result<Device, Error> {
    let directory = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if device.name() != directory {
        refuse!(
            "[device].name {:?} must match its directory {directory:?}",
            device.name()
        );
    }
    check_cargo(&device, &root.join("Cargo.toml"))?;
    check_partitions(&device)?;
    check_owned(&device)?;
    check_model(&device.model)?;
    Ok(device)
}

pub(crate) fn check_model(model: &Model) -> Result<(), Error> {
    check_name(model)?;
    check_product(model)?;
    check_panel(model)?;
    check_buttons(model)?;
    check_memory(model)
}

fn check_name(model: &Model) -> Result<(), Error> {
    let name = &model.name;
    let mut bytes = name.bytes();
    let valid = bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && name.len() <= MAX_NAME;
    if !valid {
        refuse!("[device].name {name:?} must match [a-z][a-z0-9-]{{0,15}}");
    }
    if RESERVED_NAMES.contains(&name.as_str()) {
        refuse!("[device].name {name:?} is reserved for the simulator's sized shell sessions");
    }
    Ok(())
}

fn check_product(model: &Model) -> Result<(), Error> {
    let product = &model.product;
    if !product.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        refuse!(
            "[device].product {product:?} must be printable ASCII: the FIT product name is ASCII"
        );
    }
    if !(1..=MAX_PRODUCT_BYTES).contains(&product.len()) {
        refuse!(
            "[device].product {product:?} must be 1 to {MAX_PRODUCT_BYTES} bytes: the FIT product name is 16 bytes with its terminator"
        );
    }
    Ok(())
}

fn check_memory(model: &Model) -> Result<(), Error> {
    for range in &model.memory {
        let Owned::Memory {
            region,
            memory,
            size,
        } = range
        else {
            continue;
        };
        if !MEMORIES.contains(&memory.as_str()) {
            refuse!("owned range {region} must name memory \"psram\" or \"ram\", not {memory:?}");
        }
        if *size == 0 || !aligned(&[*size]) {
            refuse!(
                "owned range {region} must be a nonzero run of whole {ERASE_SECTOR:#x}-byte erase sectors"
            );
        }
    }
    if model.memory.iter().any(|r| r.region() == "data") && !model.fitted("wifi") {
        refuse!("a memory-backed data range needs Wi-Fi: only the phone can keep its rides");
    }
    Ok(())
}

fn check_cargo(device: &Device, path: &Path) -> Result<(), Error> {
    let cargo = &read(path)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let package = lookup(cargo, &["package", "name"]);
    if package != Some(&Value::Str(device.package.clone())) {
        refuse!(
            "[build].package {:?} is not the crate in {name}",
            device.package
        );
    }
    let bins: Vec<&Value> = match get(cargo, "bin") {
        Some(Value::Array(bins)) => bins
            .iter()
            .filter_map(|bin| match bin {
                Value::Table(entries) => get(entries, "name"),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if !bins.contains(&&Value::Str(device.bin.clone())) {
        refuse!(
            "[build].bin {:?} is not a [[bin]] of {}",
            device.bin,
            device.package
        );
    }
    let features: Vec<&str> = match get(cargo, "features") {
        Some(Value::Table(entries)) => entries.iter().map(|(key, _)| key.as_str()).collect(),
        _ => Vec::new(),
    };
    for feature in
        std::iter::once(HARDWARE_FEATURE).chain(device.variants.iter().map(|(_, f)| f.as_str()))
    {
        if !features.contains(&feature) {
            refuse!("feature {feature:?} is not declared in {name}");
        }
    }
    if device
        .variants
        .iter()
        .any(|(variant, _)| variant == "dirty" || variant == "dev")
    {
        refuse!(
            "a variant may not be named \"dirty\" or \"dev\": archived ELF names use -dirty for unclean builds and -dev for dev builds"
        );
    }
    let chip = Value::Str(device.chip.clone());
    if !matches!(lookup(cargo, &["dependencies", "esp-hal", "features"]), Some(Value::Array(list)) if list.contains(&chip))
    {
        refuse!(
            "[build].chip {:?} is not an esp-hal feature in {name}",
            device.chip
        );
    }
    if !device.target.split('-').any(|part| part == device.chip) {
        refuse!(
            "[build].target {:?} does not name the chip {:?}",
            device.target,
            device.chip
        );
    }
    if !ARCHITECTURES.iter().any(|a| a.target == device.target) {
        refuse!(
            "[build].target {:?} has no known stack symbols or binutils",
            device.target
        );
    }
    Ok(())
}

fn lookup<'a>(table: &'a Table, path: &[&str]) -> Option<&'a Value> {
    let (last, parents) = path.split_last()?;
    let mut current = table;
    for key in parents {
        match get(current, key)? {
            Value::Table(next) => current = next,
            _ => return None,
        }
    }
    get(current, last)
}

fn aligned(values: &[u64]) -> bool {
    values.iter().all(|value| value % ERASE_SECTOR == 0)
}

fn check_partitions(device: &Device) -> Result<(), Error> {
    let mut previous_end = device.partition_table + ERASE_SECTOR;
    let mut names: Vec<&str> = Vec::new();
    for p in &device.partitions {
        let known = PARTITION_TYPES
            .iter()
            .any(|(kind, subtypes)| *kind == p.kind && subtypes.contains(&p.subtype.as_str()));
        if !known {
            refuse!(
                "partition {} has unknown type {}/{}",
                p.name,
                p.kind,
                p.subtype
            );
        }
        if names.contains(&p.name.as_str()) {
            refuse!("partition {} is declared twice", p.name);
        }
        names.push(&p.name);
        if !aligned(&[p.offset, p.size]) || p.size == 0 {
            refuse!(
                "partition {} must be a nonzero run of whole {ERASE_SECTOR:#x}-byte sectors",
                p.name
            );
        }
        if p.offset < previous_end {
            refuse!(
                "partition {} overlaps the one before it or the partition table",
                p.name
            );
        }
        previous_end = p.end();
    }
    if previous_end > device.flash_size {
        refuse!("the partitions extend past the flash size");
    }
    let slots = device.slots();
    let subtypes: Vec<&str> = slots.iter().map(|p| p.subtype.as_str()).collect();
    if subtypes != ["ota_0", "ota_1"] || slots[0].size != slots[1].size {
        refuse!("there must be slots ota_0 then ota_1 of equal size, so either holds any image");
    }
    let Some(otadata) = device
        .partition("otadata")
        .filter(|p| p.end() <= slots[0].offset)
    else {
        refuse!("an otadata partition must come before the application slots");
    };
    if otadata.size != 2 * ERASE_SECTOR {
        refuse!("otadata must be two sectors, one per OTA selection record");
    }
    if !slots.iter().any(|p| p.name == device.app_partition) {
        refuse!(
            "[build].app_partition {:?} is not an application slot",
            device.app_partition
        );
    }
    Ok(())
}

fn check_owned(device: &Device) -> Result<(), Error> {
    for (region, offset, size, within) in device.flash() {
        let Some(partition) = device.partition(within) else {
            refuse!("owned range {region} is within unknown partition {within:?}");
        };
        if !(partition.offset <= offset
            && offset < offset + size
            && offset + size <= partition.end())
            || size == 0
        {
            refuse!("owned range {region} must lie inside its partition {within}");
        }
        if !aligned(&[offset, size]) {
            refuse!(
                "owned range {region} must be aligned to the {ERASE_SECTOR:#x}-byte erase sector"
            );
        }
    }
    let mut ranges: Vec<(&str, u64, u64, &str)> = device.flash().collect();
    ranges.sort_by_key(|(_, offset, _, _)| *offset);
    for pair in ranges.windows(2) {
        let ((a, a_offset, a_size, _), (b, b_offset, _, _)) = (pair[0], pair[1]);
        if a_offset + a_size > b_offset {
            refuse!("owned ranges {a} and {b} overlap");
        }
    }
    let slots = device.slots();
    let mut holding: Vec<&str> = ranges
        .iter()
        .map(|(_, _, _, within)| *within)
        .filter(|within| slots.iter().any(|s| s.name == *within))
        .collect();
    holding.dedup();
    if !ranges.is_empty() && holding.len() != 1 {
        refuse!(
            "owned ranges must close exactly one application slot, so a flash preserves one span"
        );
    }
    for slot in &slots {
        let inside: Vec<_> = ranges
            .iter()
            .filter(|(_, _, _, within)| *within == slot.name)
            .collect();
        let ends = inside
            .iter()
            .skip(1)
            .map(|(_, offset, _, _)| *offset)
            .chain([slot.end()]);
        if inside
            .iter()
            .zip(ends)
            .any(|((_, offset, size, _), end)| offset + size != end)
        {
            refuse!(
                "owned ranges in {} must close the slot back to back, above the image",
                slot.name
            );
        }
    }
    if device.image_cap() == 0 {
        refuse!("owned ranges leave no room for the application image");
    }
    Ok(())
}

fn check_panel(model: &Model) -> Result<(), Error> {
    let (width, height) = (model.width, model.height);
    if !((16..=MAX_PANEL.0).contains(&width) && (16..=MAX_PANEL.1).contains(&height)) {
        refuse!(
            "panel {width}x{height} is outside 16x16 to {}x{}",
            MAX_PANEL.0,
            MAX_PANEL.1
        );
    }
    let quarters = (4 * width / BASE_PANEL.0).min(4 * height / BASE_PANEL.1);
    if quarters < MIN_SCALE_QUARTERS {
        refuse!("panel {width}x{height} would lay out below 3/4 scale");
    }
    Ok(())
}

fn check_buttons(model: &Model) -> Result<(), Error> {
    let ids: Vec<u64> = model.buttons.iter().map(|b| b.id).collect();
    if ids.len() < MIN_BUTTONS {
        refuse!("a device needs at least {MIN_BUTTONS} buttons, one per role");
    }
    if ids.len() > MAX_BUTTONS {
        refuse!("a device has at most {MAX_BUTTONS} buttons, device_api::input::MAX_BUTTONS");
    }
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() != ids.len() {
        refuse!("two buttons share an id");
    }
    let mut roles: Vec<&str> = model
        .buttons
        .iter()
        .filter_map(|b| b.role.as_deref())
        .collect();
    let mut unknown: Vec<&str> = roles
        .iter()
        .copied()
        .filter(|r| !ROLES.contains(r))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        unknown.dedup();
        refuse!("unknown button roles: {}", unknown.join(", "));
    }
    roles.sort_unstable();
    if roles != ROLES {
        refuse!(
            "each of {} must be mapped to exactly one button",
            ROLES.join(", ")
        );
    }
    Ok(())
}

/// The stack-frame budget rules of a `stack-frames.toml`, in file order.
pub fn parse_rules(path: &Path) -> Result<Vec<(String, u64)>, Error> {
    read(path)?
        .into_iter()
        .map(|(pattern, budget)| Ok((pattern.clone(), located(path, uint(&budget, &pattern))?)))
        .collect()
}
