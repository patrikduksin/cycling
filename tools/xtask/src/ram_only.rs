//! Functions a device marks `[build].ram_only` run while the other core has
//! the flash cache off. Each must be a leaf in RAM: no call, and no jump
//! target, literal or branch that lands in a cached window.

use std::path::Path;
use std::process::Command;

/// Refuses the build when a `ram_only` function calls, sits behind the
/// cache, or names a cached address.
pub fn check(
    nm: &Path,
    objdump: &Path,
    elf: &Path,
    names: &[String],
    cached: &[(u64, u64)],
) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let symbols = output(Command::new(nm).args(["-C", "-S"]).arg(elf))?;
    let mut faults = Vec::new();
    for name in names {
        let (start, size) = symbols
            .lines()
            .find_map(|line| locate(line, name))
            .ok_or(format!(
                "ram_only function {name} is not in {}",
                elf.display()
            ))?;
        let disassembly = output(
            Command::new(objdump)
                .args(["-d", "--no-show-raw-insn"])
                .arg(format!("--start-address={start:#x}"))
                .arg(format!("--stop-address={:#x}", start + size))
                .arg(elf),
        )?;
        if inside(start, cached) {
            faults.push(format!("{name}: placed at {start:#x}, behind the cache"));
        }
        faults.extend(
            reaches(&disassembly, cached)
                .into_iter()
                .map(|line| format!("{name}: {line}")),
        );
    }
    if faults.is_empty() {
        return Ok(());
    }
    Err(format!(
        "[build].ram_only functions reach flash or PSRAM, which a flash write on the other core \
         turns off. Keep them #[ram], inline what they use, and call nothing:\n{}",
        faults.join("\n")
    ))
}

/// `nm -C -S` line `addr size type name` for exactly `name`.
fn locate(line: &str, name: &str) -> Option<(u64, u64)> {
    let mut fields = line.splitn(4, ' ');
    let address = u64::from_str_radix(fields.next()?, 16).ok()?;
    let size = u64::from_str_radix(fields.next()?, 16).ok()?;
    fields.next()?;
    (fields.next()? == name).then_some((address, size))
}

/// Instruction lines that call, or name an address in a cached window.
fn reaches(disassembly: &str, cached: &[(u64, u64)]) -> Vec<String> {
    disassembly
        .lines()
        .filter_map(|line| {
            let (address, instruction) = line.split_once(":\t")?;
            u64::from_str_radix(address.trim(), 16).ok()?;
            let mnemonic = instruction.split_whitespace().next()?;
            let named = instruction
                .split(|c: char| !c.is_ascii_hexdigit())
                .filter(|word| word.len() == 8)
                .filter_map(|word| u64::from_str_radix(word, 16).ok());
            let reaches =
                mnemonic.starts_with("call") || named.into_iter().any(|a| inside(a, cached));
            reaches.then(|| instruction.trim().to_owned())
        })
        .collect()
}

fn inside(address: u64, windows: &[(u64, u64)]) -> bool {
    windows
        .iter()
        .any(|&(start, end)| (start..end).contains(&address))
}

fn output(command: &mut Command) -> Result<String, String> {
    let out = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{command:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{command:?} printed non-UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::{locate, reaches};

    const S3: &[(u64, u64)] = &[(0x3C00_0000, 0x3E00_0000), (0x4200_0000, 0x4400_0000)];

    /// `answer_radio` as built, masking with an inlined `xsr.intenable`.
    const LEAF: &str = "\
40378ee8 <answer_radio>:
40378ee8:\tentry\ta1, 32
40378eeb:\tl32r\ta8, 4037846c <sym_sidata+0x34> (600c0038 <_rtc_slow_bss_end+0x100c0038>)
40378ef7:\txsr.intenable\ta8
40378f00:\tl32r\ta10, 40378460 <sym_sidata+0x28> (3fca5deb <ANSWERED>)
40378f0e:\tl8ui\ta13, a11, 0
40378f14:\tbeqz\ta13, 40378f0e <answer_radio+0x26>
40378f2f:\tretw.n
";

    /// The same handler raising its run level through esp-hal, which
    /// compiled to a call into flash.
    const CALLS_FLASH: &str = "\
40378ef0 <answer_radio>:
40378ef0:\tentry\ta1, 32
40378eff:\tl32r\ta8, 40378460 <sym_sidata+0x28> (421ec460 <change_current_runlevel>)
40378f02:\tcallx8\ta8
40378f3d:\tretw.n
";

    #[test]
    fn a_ram_leaf_passes_and_a_call_into_flash_is_named() {
        assert!(reaches(LEAF, S3).is_empty());
        assert_eq!(
            reaches(CALLS_FLASH, S3),
            [
                "l32r\ta8, 40378460 <sym_sidata+0x28> (421ec460 <change_current_runlevel>)",
                "callx8\ta8",
            ]
        );
    }

    #[test]
    fn a_rodata_literal_is_named() {
        let rodata = "40378f00:\tl32r\ta10, 40378460 <x> (3c0a1234 <MESSAGE>)\n";
        assert_eq!(reaches(rodata, S3).len(), 1);
    }

    #[test]
    fn nm_lines_match_only_the_exact_name() {
        let line = "40378ee8 00000048 t c606_firmware::cores::device::answer_radio";
        assert_eq!(
            locate(line, "c606_firmware::cores::device::answer_radio"),
            Some((0x4037_8ee8, 0x48))
        );
        assert_eq!(locate(line, "c606_firmware::cores::device::answer"), None);
    }
}
