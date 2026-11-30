//! Decode code addresses in device output into functions, files and lines.
//!
//! A panic prints `0x42xxxxxx` return addresses and keeps them in the crash
//! record `CRASH` reads back. Each line with code addresses is followed by
//! what they are in the ELF the image came from: the `elf=` the input names
//! (from the primary checkout's `.local/elf`), else `.local/cycling.elf`. A
//! `commit=` must be in that ELF, or decoding stops rather than name the
//! wrong functions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;

use crate::{Paths, Result};

fn is_code(address: u32) -> bool {
    (0x4037_0000..0x403E_0000).contains(&address) || (0x4200_0000..0x4400_0000).contains(&address)
}

static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0x(4[0-3][0-9a-fA-F]{6})\b").unwrap());

fn addresses(line: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for capture in CODE.captures_iter(line) {
        let text = capture[1].to_lowercase();
        if u32::from_str_radix(&text, 16).is_ok_and(is_code)
            && !found.contains(&format!("0x{text}"))
        {
            found.push(format!("0x{text}"));
        }
    }
    found
}

/// The ELF the input names, else the last build's; and the commit it must hold.
fn choose_elf(text: &str, paths: &Paths) -> (PathBuf, Option<String>) {
    let commit = Regex::new(r"\bcommit=([0-9a-f]{7,40})\b").unwrap();
    // The whole name, so an unknown suffix never shortens to another build's ELF.
    let elf = Regex::new(r"\belf=([0-9a-f]{7,40}(?:-[a-z0-9]+)*)(?:[^\w-]|$)").unwrap();
    let commit = commit.captures(text).map(|found| found[1].to_owned());
    if let Some(named) = elf.captures(text) {
        let path = paths
            .device_local
            .join("elf")
            .join(format!("{}.elf", &named[1]));
        if path.is_file() {
            return (path, commit);
        }
        eprintln!("no ELF kept as {}; trying the last build", &named[1]);
    }
    (paths.root.join(".local/cycling.elf"), commit)
}

fn resolve(elf: &Path, addresses: &[String]) -> Result<BTreeMap<String, Vec<String>>> {
    if addresses.is_empty() {
        return Ok(BTreeMap::new());
    }
    let toolchain = std::env::var("CYCLING_ESP_TOOLCHAIN")
        .map_err(|_| "Enter the dev shell first: the decoder comes with the Xtensa toolchain")?;
    let tool = Path::new(&toolchain).join("xtensa-esp-elf/bin/xtensa-esp32s3-elf-addr2line");
    let out = Command::new(&tool)
        .args(["-e"])
        .arg(elf)
        .args(["-a", "-f", "-i", "-C", "-p"])
        .args(addresses)
        .output()
        .map_err(|error| format!("{}: {error}", tool.display()))?;
    if !out.status.success() {
        return Err(format!(
            "addr2line failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let head = Regex::new(r"^0x0*([0-9a-f]+): (.*)").unwrap();
    let mut frames: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(found) = head.captures(line) {
            let address = format!("0x{}", &found[1]);
            frames.insert(address.clone(), vec![found[2].to_owned()]);
            current = Some(address);
        } else if let Some(address) = &current
            && line.trim().starts_with("(inlined by)")
        {
            frames
                .get_mut(address)
                .unwrap()
                .push(line.trim().to_owned());
        }
    }
    Ok(frames)
}

pub fn run(paths: &Paths, logs: &[PathBuf], elf: Option<PathBuf>) -> Result<()> {
    let mut text = String::new();
    if logs.is_empty() {
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|error| error.to_string())?;
    }
    for log in logs {
        let bytes = std::fs::read(log).map_err(|error| format!("{}: {error}", log.display()))?;
        text.push_str(&String::from_utf8_lossy(&bytes));
    }
    let (elf, commit) = match elf {
        Some(elf) => (elf, None),
        None => choose_elf(&text, paths),
    };
    if !elf.is_file() {
        return Err(format!(
            "{} is missing: build the image that crashed first (cargo dev build)",
            elf.display()
        ));
    }
    if let Some(commit) = commit {
        let bytes = std::fs::read(&elf).map_err(|error| format!("{}: {error}", elf.display()))?;
        if !bytes
            .windows(commit.len())
            .any(|window| window == commit.as_bytes())
        {
            return Err(format!(
                "{} was not built from commit {commit}: build that commit, or pass --elf",
                elf.display()
            ));
        }
    }
    let mut all: Vec<String> = Vec::new();
    for line in text.lines() {
        for address in addresses(line) {
            if !all.contains(&address) {
                all.push(address);
            }
        }
    }
    let frames = resolve(&elf, &all)?;
    for line in text.lines() {
        println!("{line}");
        for address in addresses(line) {
            for frame in frames
                .get(&address)
                .into_iter()
                .flatten()
                .filter(|frame| !frame.contains("??"))
            {
                if frame.starts_with('(') {
                    println!("        {frame}");
                } else {
                    println!("    {address} {frame}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_instruction_addresses_are_decoded_once_each() {
        assert_eq!(
            addresses("pc 0x42001234 sp 0x3fc81000 ra 0x42001234 0x40375000 0x43ffffff"),
            ["0x42001234", "0x40375000", "0x43ffffff"]
        );
    }

    #[test]
    fn a_crash_record_picks_its_own_elf_and_commit() {
        let dir = std::env::temp_dir().join(format!("backtrace-{}", crate::nanos()));
        std::fs::create_dir_all(dir.join(".local/elf")).unwrap();
        std::fs::write(dir.join(".local/elf/abc1234-dirty.elf"), b"").unwrap();
        let paths = Paths {
            root: dir.clone(),
            device_local: dir.join(".local"),
        };
        let (elf, commit) = choose_elf("CRASH commit=abc1234 elf=abc1234-dirty uptime=3", &paths);
        assert_eq!(elf, dir.join(".local/elf/abc1234-dirty.elf"));
        assert_eq!(commit.as_deref(), Some("abc1234"));
        let (elf, _) = choose_elf("elf=abc1234-maintenance", &paths);
        assert_eq!(elf, dir.join(".local/cycling.elf"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
