//! The MMC volumes through the transfer session: the volume table, the
//! TERRAIN pack, the FILES store and STORE. Writes reach only the TERRAIN
//! pack's data sectors in order and its header commit, the FILES store and
//! deletes in STORE; RIDES is never touched.
//!
//! A terrain write is resumable: a pack left `writing` with the same length,
//! CRC, SHA-256 and tag is read back chunk by chunk against the file and
//! continues from the first mismatch. It becomes `ready` only after every
//! sector was written or verified and the device's running CRC matches.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::transfer::{Link, MAX_PAYLOAD, Op, Session, Status, u32_at, u64_at};

const SECTOR: usize = 512;
const VERIFY_SECTORS: usize = 256;
const NAME: usize = 40;
const ENTRY: usize = 2 + NAME + 12;
const STORE_ENTRY: usize = NAME + 8;
/// `STORE_LIST` entries per reply.
pub(crate) const STORE_PAGE: usize = MAX_PAYLOAD / STORE_ENTRY;
const STORE_RECORDS: u32 = 16;
pub const TRACES: &str = "traces/";
/// The FILES name VANA reads today's workout from (`workout::today::FILE`).
pub const TODAY_WORKOUT: &str = "workouts/today.vw";

fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

/// A reply's new position, which must move past `from` and stay within `end`.
fn advanced(op: Op, from: u64, to: u64, end: u64) -> Result<u64> {
    if to <= from || to > end {
        return Err(format!(
            "{op:?} answered position {to} after {from} (end {end}); the device did not move on"
        ));
    }
    Ok(to)
}

fn records(op: Op, data: &[u8], count: u32, size: usize) -> Result<&[u8]> {
    data.get(..count as usize * size).ok_or(format!(
        "{op:?} answered {count} entries in {} bytes",
        data.len()
    ))
}

fn decode_volumes(data: &[u8]) -> Value {
    let layout = match data[0] {
        0 => "blank".to_owned(),
        1 => "volumes".to_owned(),
        2 => "foreign".to_owned(),
        3 => "lost".to_owned(),
        other => other.to_string(),
    };
    let volumes: Vec<Value> = data[40..]
        .as_chunks::<24>().0.iter()
        .map(|entry| json!({"name": text(&entry[..8]), "start": u64_at(entry, 8), "sectors": u64_at(entry, 16)}))
        .collect();
    let mut result = json!({"layout": layout, "sectors": u64_at(data, 8), "volumes": volumes});
    if layout == "volumes" {
        result["generation"] = json!(u64_at(data, 16));
        result["planned"] = json!(u64_at(data, 24));
        result["unallocated"] = json!(u64_at(data, 32));
    }
    result
}

#[derive(Debug, PartialEq)]
struct Terrain {
    state: &'static str,
    capacity: u64,
    length: u64,
    crc32: u32,
    tag: String,
    sha256: [u8; 32],
    generation: u64,
    stamp: u64,
    cursor: u64,
}

impl Terrain {
    fn decode(data: &[u8]) -> Result<Terrain> {
        if data.len() < 93 {
            return Err(format!("a terrain status of {} bytes", data.len()));
        }
        Ok(Terrain {
            state: match data[0] {
                0 => "empty",
                1 => "writing",
                2 => "ready",
                _ => "unknown",
            },
            generation: u64_at(data, 1),
            length: u64_at(data, 9),
            crc32: u32_at(data, 17),
            tag: text(&data[21..37]),
            sha256: data[37..69].try_into().unwrap(),
            stamp: u64_at(data, 69),
            capacity: u64_at(data, 77),
            cursor: u64_at(data, 85),
        })
    }

    fn json(&self) -> Value {
        let mut result = json!({"state": self.state, "capacity": self.capacity});
        if self.state != "empty" {
            result["generation"] = json!(self.generation);
            result["length"] = json!(self.length);
            result["crc32"] = json!(format!("{:08x}", self.crc32));
            result["tag"] = json!(self.tag);
            result["sha256"] = json!(crate::layout::hex(&self.sha256));
            result["stamp"] = json!(self.stamp);
            result["cursor"] = json!(self.cursor);
        }
        result
    }
}

fn decode_entry(data: &[u8]) -> Value {
    json!({
        "slot": u16::from_le_bytes([data[0], data[1]]),
        "name": text(&data[2..2 + NAME]),
        "length": u32_at(data, 2 + NAME),
        "crc32": format!("{:08x}", u32_at(data, 6 + NAME)),
        "revision": u32_at(data, 10 + NAME),
    })
}

pub fn inspect<L: Link>(session: &mut Session<L>) -> Result<Value> {
    let mut result = decode_volumes(&session.call(Op::Volumes, 0, 0, &[], &[])?.data);
    if result["layout"] != "volumes" {
        return Ok(result);
    }
    let unready = [Status::UNINITIALIZED, Status::FOREIGN, Status::CORRUPT];
    let terrain = session.call(Op::TerrainStatus, 0, 0, &[], &[Status::FOREIGN])?;
    result["terrain"] = if terrain.status == Status::OK {
        Terrain::decode(&terrain.data)?.json()
    } else {
        json!({"state": terrain.status.name()})
    };
    let files = session.call(Op::FilesStatus, 0, 0, &[], &unready)?;
    result["files"] = if files.status == Status::OK {
        let data = &files.data;
        json!({
            "state": "ready",
            "files": u32_at(data, 16),
            "capacity": u32_at(data, 20),
            "max_file": u32_at(data, 24),
            "generation": u64_at(data, 0),
            "store": format!("{:016x}", u64_at(data, 8)),
            "data_sectors": u64_at(data, 28),
        })
    } else {
        json!({"state": files.status.name()})
    };
    let store = session.call(Op::StoreStatus, 0, 0, &[], &unready)?;
    result["store"] = if store.status == Status::OK {
        let data = &store.data;
        json!({
            "state": "ready",
            "files": u32_at(data, 16),
            "capacity": u32_at(data, 20),
            "chunks": u32_at(data, 24),
            "free_chunks": u32_at(data, 28),
            "chunk_bytes": u64::from(u32_at(data, 32)) * u64::from(u32_at(data, 36)),
            "generation": u64_at(data, 0),
            "store": format!("{:016x}", u64_at(data, 8)),
        })
    } else {
        json!({"state": store.status.name()})
    };
    Ok(result)
}

pub struct PackDigest {
    crc32: u32,
    sha256: [u8; 32],
    length: u64,
}

pub fn digest_file(path: &Path) -> Result<PackDigest> {
    let mut file = File::open(path).map_err(io(path))?;
    let (mut crc, mut sha, mut length) = (crc32fast::Hasher::new(), Sha256::new(), 0u64);
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).map_err(io(path))?;
        if read == 0 {
            break;
        }
        crc.update(&buffer[..read]);
        sha.update(&buffer[..read]);
        length += read as u64;
    }
    Ok(PackDigest {
        crc32: crc.finalize(),
        sha256: sha.finalize().into(),
        length,
    })
}

fn sectors_of(file: &mut File, first: usize, count: usize) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start((first * SECTOR) as u64))?;
    let mut data = Vec::with_capacity(count * SECTOR);
    std::io::Read::by_ref(file)
        .take((count * SECTOR) as u64)
        .read_to_end(&mut data)?;
    data.resize(count * SECTOR, 0);
    Ok(data)
}

fn progress(label: &str, done: u64, total: u64, started: Instant) {
    let rate = done as f64 / started.elapsed().as_secs_f64().max(1e-3);
    let eta = if rate > 0.0 {
        (total - done.min(total)) as f64 / rate
    } else {
        0.0
    };
    let mib = |bytes: u64| bytes as f64 / f64::from(1 << 20);
    eprint!(
        "\r{label} {:.1}/{:.1} MiB {:.0} KiB/s eta {eta:.0}s",
        mib(done),
        mib(total),
        rate / 1024.0
    );
}

fn tag_bytes(tag: &str) -> Result<[u8; 16]> {
    let raw = tag.as_bytes();
    if raw.is_empty() || raw.len() > 16 || !raw.iter().all(|b| (33..127).contains(b)) {
        return Err("--tag must be 1 to 16 printable ASCII characters".into());
    }
    let mut padded = [0u8; 16];
    padded[..raw.len()].copy_from_slice(raw);
    Ok(padded)
}

pub struct TerrainWrite<'a> {
    pub path: &'a Path,
    /// None keeps the tag of an installed pack with the same bytes.
    pub tag: Option<&'a str>,
    pub digest: &'a PackDigest,
    pub resume: bool,
    pub verify: bool,
    pub force: bool,
}

pub fn terrain_write<L: Link>(session: &mut Session<L>, write: &TerrainWrite) -> Result<Value> {
    let digest = write.digest;
    let total = digest.length.div_ceil(SECTOR as u64) as usize;
    let status = Terrain::decode(&session.call(Op::TerrainStatus, 0, 0, &[], &[])?.data)?;
    let same_bytes = status.state != "empty"
        && status.length == digest.length
        && status.crc32 == digest.crc32
        && status.sha256 == digest.sha256;
    let tag_text = match write.tag {
        Some(tag) => tag,
        None if same_bytes => status.tag.as_str(),
        None => {
            return Err(format!(
                "the installed terrain pack is not {}; --tag names the new one",
                write.path.display()
            ));
        }
    };
    let tag = tag_bytes(tag_text)?;
    // The tag is part of the identity: the same bytes under another format tag are another pack.
    let same = same_bytes && status.tag == tag_text;
    if same && status.state == "ready" && !write.force {
        eprintln!("terrain pack already installed");
        if write.verify {
            terrain_verify(session, write.path, digest)?;
        }
        return Ok(status.json());
    }
    if digest.length > status.capacity {
        return Err(format!(
            "a pack of {} bytes exceeds the TERRAIN capacity of {}",
            digest.length, status.capacity
        ));
    }
    let mut file = File::open(write.path).map_err(io(write.path))?;
    let mut cursor = 0usize;
    let started = Instant::now();
    if same && status.state == "writing" && write.resume {
        session.call(Op::TerrainResume, 0, 0, &[], &[])?;
        while cursor < total {
            let count = VERIFY_SECTORS.min(total - cursor);
            let expected =
                crc32fast::hash(&sectors_of(&mut file, cursor, count).map_err(io(write.path))?);
            let answer = session.call(
                Op::TerrainVerify,
                cursor as u64,
                count as u32,
                &expected.to_le_bytes(),
                &[],
            )?;
            if answer.count == 0 {
                break;
            }
            cursor = advanced(Op::TerrainVerify, cursor as u64, answer.arg, total as u64)? as usize;
            progress("verified", (cursor * SECTOR) as u64, digest.length, started);
        }
        eprintln!("\nresuming at sector {cursor} of {total}");
    } else {
        let mut spec = Vec::with_capacity(68);
        spec.extend_from_slice(&digest.length.to_le_bytes());
        spec.extend_from_slice(&digest.crc32.to_le_bytes());
        spec.extend_from_slice(&tag);
        spec.extend_from_slice(&digest.sha256);
        spec.extend_from_slice(&((crate::nanos() / 1_000_000_000) as u64).to_le_bytes());
        session.call(Op::TerrainBegin, 0, 0, &spec, &[])?;
    }
    let started = Instant::now();
    let step = MAX_PAYLOAD / SECTOR;
    while cursor < total {
        let count = step.min(total - cursor);
        let data = sectors_of(&mut file, cursor, count).map_err(io(write.path))?;
        let to = session
            .call(Op::TerrainWrite, cursor as u64, 0, &data, &[])?
            .arg;
        cursor = advanced(Op::TerrainWrite, cursor as u64, to, total as u64)? as usize;
        if cursor.is_multiple_of(2048) || cursor == total {
            let done = ((cursor * SECTOR) as u64).min(digest.length);
            progress("written", done, digest.length, started);
        }
    }
    eprintln!();
    let result = Terrain::decode(&session.call(Op::TerrainCommit, 0, 0, &[], &[])?.data)?;
    if write.verify {
        terrain_verify(session, write.path, digest)?;
    }
    Ok(result.json())
}

/// Compare the ready pack with `path` as device-side CRCs of every chunk.
pub fn terrain_verify<L: Link>(
    session: &mut Session<L>,
    path: &Path,
    digest: &PackDigest,
) -> Result<Value> {
    let status = Terrain::decode(&session.call(Op::TerrainStatus, 0, 0, &[], &[])?.data)?;
    if status.state != "ready" {
        return Err(format!("the terrain pack is {}", status.state));
    }
    if (status.length, status.crc32, status.sha256) != (digest.length, digest.crc32, digest.sha256)
    {
        return Err("the installed terrain pack is a different file".into());
    }
    let total = digest.length.div_ceil(SECTOR as u64) as usize;
    let mut file = File::open(path).map_err(io(path))?;
    let started = Instant::now();
    for first in (0..total).step_by(VERIFY_SECTORS) {
        let count = VERIFY_SECTORS.min(total - first);
        let answer = session.call(Op::TerrainCrc, first as u64, count as u32, &[], &[])?;
        let expected = crc32fast::hash(&sectors_of(&mut file, first, count).map_err(io(path))?);
        if answer.data.len() < 4 || u32_at(&answer.data, 0) != expected {
            return Err(format!(
                "terrain sectors {first}..{} differ from the file",
                first + count
            ));
        }
        let done = (((first + count) * SECTOR) as u64).min(digest.length);
        progress("verified", done, digest.length, started);
    }
    eprintln!();
    Ok(status.json())
}

pub fn files_list<L: Link>(session: &mut Session<L>) -> Result<Value> {
    let mut entries = Vec::new();
    let mut slot = 0u64;
    while slot < 128 {
        let answer = session.call(Op::FilesList, slot, 128, &[], &[])?;
        slot = advanced(Op::FilesList, slot, answer.arg, 128)?;
        entries.extend(
            records(Op::FilesList, &answer.data, answer.count, ENTRY)?
                .as_chunks::<ENTRY>()
                .0
                .iter()
                .map(|entry| decode_entry(entry)),
        );
    }
    Ok(Value::Array(entries))
}

fn file_name(name: &str) -> Result<&[u8]> {
    if name.is_empty() || name.len() > NAME {
        return Err(format!("a file name is 1..{NAME} bytes: {name}"));
    }
    Ok(name.as_bytes())
}

/// Write `data` as `name`, then read the committed file back and compare.
pub fn files_put<L: Link>(session: &mut Session<L>, name: &str, data: &[u8]) -> Result<Value> {
    let name_bytes = file_name(name)?;
    let data_crc = crc32fast::hash(data);
    session.call(Op::FilesBegin, 0, data.len() as u32, name_bytes, &[])?;
    let mut written = 0usize;
    while written < data.len() {
        let end = (written + MAX_PAYLOAD).min(data.len());
        let to = session
            .call(Op::FilesWrite, written as u64, 0, &data[written..end], &[])?
            .arg;
        written = advanced(Op::FilesWrite, written as u64, to, data.len() as u64)? as usize;
    }
    let mut entry = decode_entry(&session.call(Op::FilesCommit, 0, data_crc, &[], &[])?.data);
    let read = files_read(session, name)?;
    if read.1 != data {
        return Err(format!(
            "{name}: the committed file reads back different bytes"
        ));
    }
    entry["name"] = json!(name);
    Ok(entry)
}

fn files_read<L: Link>(session: &mut Session<L>, name: &str) -> Result<(Value, Vec<u8>)> {
    let name_bytes = file_name(name)?;
    let stat = decode_entry(&session.call(Op::FilesStat, 0, 0, name_bytes, &[])?.data);
    let length = stat["length"].as_u64().unwrap_or(0) as usize;
    let mut data = Vec::with_capacity(length);
    while data.len() < length {
        let chunk = session
            .call(
                Op::FilesRead,
                data.len() as u64,
                MAX_PAYLOAD as u32,
                name_bytes,
                &[],
            )?
            .data;
        if chunk.is_empty() {
            return Err(format!("{name}: short file read"));
        }
        data.extend_from_slice(&chunk);
    }
    if format!("{:08x}", crc32fast::hash(&data)) != stat["crc32"] {
        return Err(format!("{name}: the file read does not match its CRC"));
    }
    Ok((stat, data))
}

pub fn files_get<L: Link>(session: &mut Session<L>, name: &str, output: &Path) -> Result<Value> {
    let (mut stat, data) = files_read(session, name)?;
    write_atomically(output, &data)?;
    stat["name"] = json!(name);
    Ok(stat)
}

fn write_atomically(output: &Path, data: &[u8]) -> Result<()> {
    create_parent(output)?;
    let partial = partial(output);
    std::fs::write(&partial, data).map_err(io(&partial))?;
    std::fs::rename(&partial, output).map_err(io(output))
}

fn create_parent(output: &Path) -> Result<()> {
    match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            std::fs::create_dir_all(parent).map_err(io(parent))
        }
        _ => Ok(()),
    }
}

fn partial(output: &Path) -> PathBuf {
    let mut name = output.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

pub fn files_delete<L: Link>(session: &mut Session<L>, name: &str) -> Result<Value> {
    session.call(Op::FilesDelete, 0, 0, file_name(name)?, &[])?;
    Ok(json!({"deleted": name}))
}

/// Files in `directory` (a prefix ending in `/`, or empty for all) and below, oldest first.
pub fn store_list<L: Link>(session: &mut Session<L>, directory: &str) -> Result<Vec<Value>> {
    let mut entries: Vec<Value> = Vec::new();
    loop {
        let skip = entries.len() as u64;
        let answer = session.call(Op::StoreList, skip, 0, directory.as_bytes(), &[])?;
        entries.extend(
            records(Op::StoreList, &answer.data, answer.count, STORE_ENTRY)?
                .as_chunks::<STORE_ENTRY>()
                .0
                .iter()
                .map(|entry| {
                    json!({
                        "name": text(&entry[..NAME]),
                        "id": u32_at(entry, NAME),
                        "chunks": u32_at(entry, NAME + 4),
                    })
                }),
        );
        if (answer.count as usize) < STORE_PAGE {
            break;
        }
    }
    entries.sort_by_key(|entry| entry["id"].as_u64());
    Ok(entries)
}

/// Pull every record of `name` that reads back into `output`.
///
/// The pull skips the records the medium lost and lists each hole with its
/// byte offset in `output`. A sector read that fails ends the pull: `output`
/// keeps every record before it and the result marks it incomplete. Any
/// other failure, or one before the first record, leaves `output` as it was.
pub fn store_get<L: Link>(session: &mut Session<L>, name: &str, output: &Path) -> Result<Value> {
    let name_bytes = file_name(name)?;
    create_parent(output)?;
    let partial = partial(output);
    let pulled = (|| -> Result<Value> {
        let mut out = File::create(&partial).map_err(io(&partial))?;
        let (mut record, mut records, mut length) = (0u64, 0u64, 0u64);
        let (mut holes, mut incomplete) = (Vec::new(), None);
        let mut batch = STORE_RECORDS;
        loop {
            let answer = session.call(
                Op::StoreRead,
                record,
                batch,
                name_bytes,
                &[Status::HOLE, Status::MEDIA],
            )?;
            if answer.status == Status::MEDIA {
                if batch > 1 {
                    // The device drops a whole request at a failed read; retry
                    // one record at a time to keep the records before it.
                    batch = 1;
                    continue;
                }
                if records == 0 {
                    return Err(format!("{name}: StoreRead failed: media"));
                }
                incomplete = Some(json!({"record": record}));
                break;
            }
            batch = STORE_RECORDS;
            if answer.status == Status::HOLE {
                let next = answer.arg + u64::from(answer.count);
                if next <= record {
                    return Err(format!(
                        "StoreRead reported a hole that does not move on: {} from {}",
                        answer.count, answer.arg
                    ));
                }
                holes
                    .push(json!({"record": answer.arg, "records": answer.count, "offset": length}));
                record = next;
                continue;
            }
            if answer.count == 0 {
                break;
            }
            out.write_all(&answer.data).map_err(io(&partial))?;
            record = advanced(Op::StoreRead, record, answer.arg, u64::MAX)?;
            records += u64::from(answer.count);
            length += answer.data.len() as u64;
        }
        let mut result = json!({"name": name, "records": records, "bytes": length});
        if !holes.is_empty() {
            result["holes"] = Value::Array(holes);
        }
        if let Some(incomplete) = incomplete {
            result["incomplete"] = incomplete;
        }
        Ok(result)
    })();
    match pulled {
        Ok(result) => {
            std::fs::rename(&partial, output).map_err(io(output))?;
            Ok(result)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            Err(error)
        }
    }
}

pub fn store_delete<L: Link>(session: &mut Session<L>, name: &str) -> Result<Value> {
    session.call(Op::StoreDelete, 0, 0, file_name(name)?, &[])?;
    Ok(json!({"deleted": name}))
}

/// The sequence a trace name starts with: `traces/000042-1a2b3c4d.trace` is `000042`.
pub fn sequence(name: &str) -> &str {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.split('-').next().unwrap_or(base)
}

/// Pull the ride trace `name` from STORE into `directory`, or the newest when no name is given.
pub fn trace_pull<L: Link>(
    session: &mut Session<L>,
    name: Option<&str>,
    directory: &Path,
) -> Result<Value> {
    let name = match name {
        Some(name) if name.contains('/') => name.to_owned(),
        Some(name) => format!("{TRACES}{name}"),
        None => store_list(session, TRACES)?
            .iter()
            .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
            .max_by(|a, b| sequence(a).cmp(sequence(b)))
            .ok_or(format!("STORE holds no file in {TRACES}"))?,
    };
    std::fs::create_dir_all(directory).map_err(io(directory))?;
    let path = directory.join(name.rsplit('/').next().unwrap_or(&name));
    let mut result = store_get(session, &name, &path)?;
    result["path"] = json!(path.display().to_string());
    Ok(result)
}

pub fn lost(result: &Value) -> Option<String> {
    let mut problems: Vec<String> = result["holes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hole| {
            format!(
                "the device lost {} record(s) from record {}",
                hole["records"], hole["record"]
            )
        })
        .collect();
    if let Some(record) = result["incomplete"].get("record") {
        problems.push(format!(
            "a sector read failed at record {record}, so the pull stopped there"
        ));
    }
    if problems.is_empty() {
        return None;
    }
    Some(format!(
        "{}: {}; {} holds the {} records that read back",
        result["name"].as_str().unwrap_or("?"),
        problems.join("; "),
        result["path"].as_str().unwrap_or("the output"),
        result["records"]
    ))
}
