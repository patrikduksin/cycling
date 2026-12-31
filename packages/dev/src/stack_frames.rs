//! Every windowed-ABI Xtensa function opens with `entry a1, N`, which moves
//! the stack pointer down by its whole N-byte frame. LLVM caps that immediate
//! at 32,760 B; a larger frame opens with `entry a1, 32` and subtracts the rest
//! from a literal before `movsp a1`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const MIN_MARGIN: u64 = 1024;
const LARGE_FRAME_ENTRY: u64 = 32;
const CATCH_ALL: &str = "*";
const PROLOGUE: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub pattern: String,
    pub budget: u64,
}

impl Rule {
    fn matches(&self, name: &str) -> bool {
        let mut parts = self.pattern.split('*');
        let first = parts.next().unwrap_or("");
        let Some(mut rest) = name.strip_prefix(first) else {
            return false;
        };
        let parts: Vec<&str> = parts.collect();
        let Some((last, middle)) = parts.split_last() else {
            return rest.is_empty();
        };
        for part in middle {
            match rest.find(part) {
                Some(at) => rest = &rest[at + part.len()..],
                None => return false,
            }
        }
        rest.len() >= last.len() && rest.ends_with(last)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub name: String,
    pub size: u64,
    pub rule: Option<usize>,
}

fn margin(size: u64) -> u64 {
    MIN_MARGIN.max(size.div_ceil(10))
}

fn over(frame: &Frame, rules: &[Rule]) -> bool {
    frame
        .rule
        .is_some_and(|rule| frame.size > rules[rule].budget)
}

fn thousands_separated(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn label(line: &str) -> Option<&str> {
    let (address, rest) = line.split_once(' ')?;
    if address.is_empty()
        || !address
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    rest.strip_prefix('<')?.strip_suffix(">:")
}

fn instruction(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let (address, rest) = line.split_once(':')?;
    if address.is_empty()
        || !address
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (op, args) = rest.split_at(end);
    if op.is_empty() {
        return None;
    }
    Some((op, args.trim_start()))
}

fn number(text: &str) -> Option<u64> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

fn frame_size(name: &str, prologue: &[(&str, &str)]) -> Result<Option<u64>, String> {
    let Some(((op, args), rest)) = prologue.split_first() else {
        return Ok(None);
    };
    if *op != "entry" {
        return Ok(None);
    }
    let Some((register, size)) = args.split_once(',') else {
        return Err(format!("unrecognised entry in {name}: {args}"));
    };
    if register.trim() != "a1" {
        return Ok(None);
    }
    let size =
        number(size.trim()).ok_or_else(|| format!("unrecognised entry in {name}: {args}"))?;
    let rest = &rest[..rest.len().min(3)];
    let subtracts = rest
        .iter()
        .any(|(op, args)| *op == "sub" && args.contains(", a1, "));
    let moves = rest
        .iter()
        .any(|(op, args)| *op == "movsp" && args.starts_with("a1,"));
    if !subtracts && !(size == LARGE_FRAME_ENTRY && moves) {
        return Ok(Some(size));
    }
    let ops: Vec<&str> = rest.iter().map(|(op, _)| *op).collect();
    let literal = rest.first().and_then(|(_, args)| {
        args.split('(').skip(1).find_map(|after| {
            let (value, _) = after.split_once(" <")?;
            u64::from_str_radix(value, 16).ok()
        })
    });
    match literal {
        Some(literal) if size == LARGE_FRAME_ENTRY && ops == ["l32r", "sub", "movsp"] => {
            Ok(Some(size + literal))
        }
        _ => Err(format!(
            "unrecognised large-frame prologue in {name}: {prologue:?}"
        )),
    }
}

pub fn parse(disassembly: &str) -> Result<BTreeMap<String, u64>, String> {
    let mut prologues: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
    for line in disassembly.lines() {
        if let Some(name) = label(line) {
            prologues.push((name, Vec::new()));
        } else if let Some((_, prologue)) = prologues.last_mut()
            && prologue.len() < PROLOGUE
            && let Some(instruction) = instruction(line)
        {
            prologue.push(instruction);
        }
    }
    let mut sizes = BTreeMap::new();
    for (name, prologue) in prologues {
        if let Some(size) = frame_size(name, &prologue)? {
            let largest = sizes.entry(name.to_owned()).or_insert(0);
            *largest = size.max(*largest);
        }
    }
    Ok(sizes)
}

pub fn assess(sizes: &BTreeMap<String, u64>, rules: &[Rule]) -> Vec<Frame> {
    let mut frames: Vec<Frame> = sizes
        .iter()
        .map(|(name, size)| Frame {
            name: name.clone(),
            size: *size,
            rule: rules.iter().position(|rule| rule.matches(name)),
        })
        .collect();
    frames.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    frames
}

pub fn warnings(frames: &[Frame], rules: &[Rule], budgets: &str) -> Vec<String> {
    rules
        .iter()
        .enumerate()
        .filter(|(index, _)| !frames.iter().any(|frame| frame.rule == Some(*index)))
        .map(|(_, rule)| {
            format!(
                "WARNING: stack frame rule \"{}\" in {budgets} matches no function; update or delete it.",
                rule.pattern
            )
        })
        .collect()
}

pub fn report(frames: &[Frame], rules: &[Rule], top: usize, notes: &[String]) -> String {
    let mut rows = vec![
        "#### Largest stack frames".to_owned(),
        String::new(),
        "| frame | bytes | budget | rule |".to_owned(),
        "| --- | ---: | ---: | --- |".to_owned(),
    ];
    for frame in frames.iter().take(top) {
        let rule = frame.rule.map(|index| &rules[index]);
        let budget = rule.map_or("none".to_owned(), |rule| thousands_separated(rule.budget));
        let named = match rule {
            Some(rule) if rule.pattern != frame.name => format!("`{}`", rule.pattern),
            _ => String::new(),
        };
        let mark = if over(frame, rules) { " ❌" } else { "" };
        rows.push(format!(
            "| `{}` | {}{mark} | {budget} | {named} |",
            frame.name,
            thousands_separated(frame.size)
        ));
    }
    if !notes.is_empty() {
        rows.push(String::new());
        rows.extend(notes.iter().cloned());
    }
    rows.join("\n") + "\n"
}

pub fn failures(frames: &[Frame], rules: &[Rule], budgets: &str) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| over(frame, rules))
        .map(|frame| {
            let rule = &rules[frame.rule.expect("an over frame has a rule")];
            format!(
                "Stack frame over budget: {} is {} B, budget {} B (rule \"{}\" in {budgets}).",
                frame.name,
                thousands_separated(frame.size),
                thousands_separated(rule.budget),
                rule.pattern
            )
        })
        .collect()
}

pub fn suggest(frames: &[Frame], rules: &[Rule]) -> String {
    let mut lines = Vec::new();
    for (index, rule) in rules.iter().enumerate() {
        let matched = frames.iter().filter(|frame| frame.rule == Some(index));
        if rule.pattern == CATCH_ALL {
            lines.extend(
                matched
                    .filter(|frame| over(frame, rules))
                    .map(|f| format!("\"{}\" = {}", f.name, f.size + margin(f.size))),
            );
            lines.push(format!("\"{}\" = {}", rule.pattern, rule.budget));
        } else if let Some(largest) = matched.map(|frame| frame.size).max() {
            lines.push(format!(
                "\"{}\" = {}",
                rule.pattern,
                largest + margin(largest)
            ));
        }
    }
    lines.join("\n") + "\n"
}

pub fn disassemble(objdump: &Path, elf: &Path) -> Result<String, String> {
    let out = Command::new(objdump)
        .args(["-d", "-C", "--no-show-raw-insn"])
        .arg(elf)
        .output()
        .map_err(|e| format!("{}: {e}", objdump.display()))?;
    if !out.status.success() {
        return Err(format!(
            "{} failed: {}",
            objdump.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("objdump printed non-UTF-8: {e}"))
}

pub fn load_rules(budgets: &Path) -> Result<Vec<Rule>, String> {
    Ok(firmware_build::parse_rules(budgets)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(pattern, budget)| Rule { pattern, budget })
        .collect())
}

pub fn check_blood(disassembly: &str, top: usize) -> Result<(), String> {
    const RUN_DEVICE: &str = "blood$c606_c606.run_device$";
    let header = disassembly.trim_start().lines().next().unwrap_or_default();
    if !header.ends_with("file format elf32-xtensa-le") {
        return Err("expected a native C606 Blood ELF (elf32-xtensa-le)".into());
    }
    let sizes = parse(disassembly)?;
    for entry in ["app_main", "vana_run"] {
        if !sizes.contains_key(entry) {
            return Err(format!("missing C606 Blood entry frame {entry}"));
        }
    }
    if !sizes.keys().any(|name| name.starts_with(RUN_DEVICE)) {
        return Err(format!("missing C606 Blood entry frame {RUN_DEVICE}*"));
    }

    // Largest dev or release frame plus 1 KiB. Keep the C606 default for other frames.
    let rules = [
        (format!("{RUN_DEVICE}*"), 9376 + MIN_MARGIN),
        ("blood$c606_c606.drive_*".into(), 5696 + MIN_MARGIN),
        ("blood$vana_vana.phone.serve_*".into(), 6560 + MIN_MARGIN),
        (CATCH_ALL.into(), 5520),
    ]
    .map(|(pattern, budget)| Rule { pattern, budget });
    let frames = assess(&sizes, &rules);
    print!("{}", report(&frames, &rules, top, &[]));
    let errors = failures(&frames, &rules, "C606 Blood");
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRMWARE: &str = "
/home/patrik/cycling/.local/elf/e28aae10feb5.elf:     file format elf32-xtensa-le


Disassembly of section .rwtext:

40378418 <sym_main>:
40378418:\t.byte\t0xc4
40378419:\taddi.n\ta0, a8, 15
4037841b:\t.byte\t0x42

Disassembly of section .flash.text:

4211de14 <<vana::screens::workout::View>::new>:
4211de14:\tentry\ta1, 0x2af0
4211de17:\tmov.n\ta8, a7
4211de19:\tmov.n\ta7, a1

421217b8 <<vana::screens::workout::View>::prepare>:
421217b8:\tentry\ta1, 0x110
421217bb:\tmov.n\ta7, a1
421217bd:\tl32r\ta8, 420ef04c <<qrcodegen_no_heap::QrCode>::encode_segments_to_codewords+0x2784> (2970 <VECTORS_SIZE+0x2570>)
421217c0:\tadd.n\ta8, a2, a8
421217c2:\tl8ui\ta8, a8, 0

42121be8 <vana::screens::workout::fill::<<vana::screens::workout::View>::prepare::{closure#0}>>:
42121be8:\tentry\ta1, 0xe00
42121beb:\tmov.n\ta7, a1
42121bed:\tmovi.n\ta8, 0

42121c1c <vana::screens::workout::fill::<<vana::screens::workout::View>::prepare::{closure#1}>>:
42121c1c:\tentry\ta1, 0x1c20
42121c1f:\tmov.n\ta7, a1
42121c21:\tmov.n\ta3, a2

420c3600 <<c606_firmware::drivers::sdmmc::Host>::reset_card>:
420c3600:\tentry\ta1, 64
420c3603:\tmov.n\ta7, a1
420c3605:\taddi\ta8, a1, -4
420c3608:\tmovsp\ta1, a8
420c360b:\tmovi.n\ta11, 0

4037d000 <lmacEndFrameExchangeSequence>:
4037d025:\tbnone\ta3, a14, 4037d065 <lmacEndFrameExchangeSequence+0x15>
4037d028:\tentry\ta7, 0x1f0
4037d02b:\tmovi.n\ta12, 50
";

    const LARGE: &str = "
00400088 <big>:
  400088:\tentry\ta1, 32
  40008b:\tl32r\ta8, 400080 <big-0x8> (9c50 <big-0x3f6438>)
  40008e:\tsub\ta8, a1, a8
  400091:\tmovsp\ta1, a8
";

    const BLOOD: &str = "
c606-firmware.elf:     file format elf32-xtensa-le
420098d4 <app_main>:
420098d4: entry a1, 64
4208ec28 <vana_run>:
4208ec28: entry a1, 160
420a9dc0 <blood$c606_c606.run_device$abc>:
420a9dc0: entry a1, 10400
420a4e80 <blood$c606_c606.drive_abc$def>:
420a4e80: entry a1, 6720
42110580 <blood$vana_vana.phone.serve_def$abc>:
42110580: entry a1, 7584
";

    #[test]
    fn blood_requires_native_entry_frames() {
        for missing in ["elf32-xtensa-le", "app_main", "vana_run", "run_device"] {
            let error = check_blood(&BLOOD.replace(missing, "other"), 1).unwrap_err();
            assert!(error.contains(missing), "{error}");
        }
    }

    #[test]
    fn blood_checks_even_frames_outside_the_report() {
        check_blood(BLOOD, 1).unwrap();
        for (limit, over, expected) in [
            ("10400", "10416", "10,416 B, budget 10,400 B"),
            ("6720", "6736", "6,736 B, budget 6,720 B"),
            ("7584", "7600", "7,600 B, budget 7,584 B"),
            ("160", "5536", "vana_run is 5,536 B, budget 5,520 B"),
        ] {
            let error = check_blood(&BLOOD.replace(limit, over), 1).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    fn rule(pattern: &str, budget: u64) -> Rule {
        Rule {
            pattern: pattern.to_owned(),
            budget,
        }
    }

    #[test]
    fn each_windowed_entry_names_its_frame_and_other_code_none() {
        let sizes = parse(FIRMWARE).unwrap();
        let expected = [
            ("<vana::screens::workout::View>::new", 0x2af0),
            ("<vana::screens::workout::View>::prepare", 0x110),
            (
                "vana::screens::workout::fill::<<vana::screens::workout::View>::prepare::{closure#0}>",
                0xe00,
            ),
            (
                "vana::screens::workout::fill::<<vana::screens::workout::View>::prepare::{closure#1}>",
                0x1c20,
            ),
            ("<c606_firmware::drivers::sdmmc::Host>::reset_card", 64),
        ];
        let expected: BTreeMap<String, u64> = expected
            .iter()
            .map(|(n, s)| ((*n).to_owned(), *s))
            .collect();
        assert_eq!(sizes, expected);
    }

    #[test]
    fn a_frame_past_the_entry_immediate_adds_its_literal() {
        assert_eq!(parse(LARGE).unwrap()["big"], 32 + 0x9c50);
    }

    #[test]
    fn a_label_with_parentheses_before_the_literal_still_names_it() {
        let tuple = LARGE.replace("<big-0x8>", "<<(u8, u16) as core::fmt::Debug>::fmt+0x40>");
        assert_eq!(parse(&tuple).unwrap()["big"], 32 + 0x9c50);
    }

    #[test]
    fn a_subtracting_prologue_of_another_shape_is_refused() {
        let odd = LARGE.replace("entry\ta1, 32", "entry\ta1, 48");
        assert!(
            parse(&odd)
                .unwrap_err()
                .contains("unrecognised large-frame prologue in big")
        );
    }

    #[test]
    fn the_first_matching_rule_judges_a_frame() {
        let rules = [
            rule("<vana::screens::workout::View>::new", 11_000),
            rule("vana::screens::workout::fill::<*>", 4_000),
            rule("*", 5_000),
        ];
        let frames = assess(&parse(FIRMWARE).unwrap(), &rules);
        let judged: Vec<(&str, Option<usize>, bool)> = frames
            .iter()
            .map(|f| (f.name.as_str(), f.rule, over(f, &rules)))
            .collect();
        assert_eq!(
            judged[0],
            ("<vana::screens::workout::View>::new", Some(0), false)
        );
        assert_eq!(judged[1].1, Some(1));
        assert!(
            judged[1].2,
            "the 7,200 B closure is over its 4,000 B budget"
        );
        assert_eq!(judged[2].1, Some(1));
        assert!(!judged[2].2);
        assert_eq!(
            judged[3],
            ("<vana::screens::workout::View>::prepare", Some(2), false)
        );
    }

    #[test]
    fn a_star_matches_any_text_and_only_a_star_does() {
        assert!(rule("a*c", 0).matches("ac"));
        assert!(rule("a*c", 0).matches("abbc"));
        assert!(!rule("a*c", 0).matches("abcd"));
        assert!(rule("*", 0).matches(""));
        assert!(!rule("a.c", 0).matches("abc"));
        assert!(rule("a*b*a", 0).matches("aba"));
        assert!(!rule("ab*ba", 0).matches("aba"));
    }

    #[test]
    fn the_report_marks_frames_over_budget_and_names_rules_that_match_nothing() {
        let rules = [
            rule("vana::screens::workout::fill::<*>", 4_000),
            rule("gone", 1),
            rule("*", 20_000),
        ];
        let frames = assess(&parse(FIRMWARE).unwrap(), &rules);
        let notes = warnings(&frames, &rules, "stack-frames.toml");
        assert_eq!(
            notes,
            [
                "WARNING: stack frame rule \"gone\" in stack-frames.toml matches no function; update or delete it."
            ]
        );
        let table = report(&frames, &rules, 2, &notes);
        assert_eq!(
            table,
            "#### Largest stack frames\n\n| frame | bytes | budget | rule |\n| --- | ---: | ---: | --- |\n\
             | `<vana::screens::workout::View>::new` | 10,992 | 20,000 | `*` |\n\
             | `vana::screens::workout::fill::<<vana::screens::workout::View>::prepare::{closure#1}>` | 7,200 ❌ | 4,000 | `vana::screens::workout::fill::<*>` |\n\
             \nWARNING: stack frame rule \"gone\" in stack-frames.toml matches no function; update or delete it.\n"
        );
        assert_eq!(
            failures(&frames, &rules, "stack-frames.toml"),
            [
                "Stack frame over budget: vana::screens::workout::fill::<<vana::screens::workout::View>::prepare::{closure#1}> is 7,200 B, budget 4,000 B (rule \"vana::screens::workout::fill::<*>\" in stack-frames.toml)."
            ]
        );
    }

    #[test]
    fn suggest_resets_named_budgets_and_names_frames_over_the_catch_all() {
        let rules = [
            rule("vana::screens::workout::fill::<*>", 4_000),
            rule("gone", 1),
            rule("*", 5_000),
        ];
        let frames = assess(&parse(FIRMWARE).unwrap(), &rules);
        assert_eq!(
            suggest(&frames, &rules),
            "\"vana::screens::workout::fill::<*>\" = 8224\n\
             \"<vana::screens::workout::View>::new\" = 12092\n\
             \"*\" = 5000\n"
        );
    }

    #[test]
    fn thousands_group_in_threes() {
        assert_eq!(thousands_separated(0), "0");
        assert_eq!(thousands_separated(999), "999");
        assert_eq!(thousands_separated(1_000), "1,000");
        assert_eq!(thousands_separated(1_234_567), "1,234,567");
    }
}
