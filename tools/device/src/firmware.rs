use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::console::{self, Console, REPLY_SECONDS};
use crate::layout::{
    Backup, Contents, CyclingImage, InactiveSlot, Layout, Metadata, Range, SECTOR, Slot, Write,
    differing_sectors, image_length, image_span, is_cycling, sha256_hex,
};
use crate::rom::Rom;
use crate::usb::Port;
use crate::{Paths, Result, maintenance, nanos};

enum Booted {
    Ready,
    NotAdmitted(String),
}

const BOOT_CAPTURE: Duration = Duration::from_secs(3);

pub enum Action {
    Backup,
    Flash(PathBuf),
    Rollback,
    Stock { confirmed: bool },
    StockSelect,
}

struct Session<'a> {
    layout: &'a Layout,
    local: PathBuf,
    resolve: &'a dyn Fn() -> Result<Port>,
}

pub fn run(
    paths: &Paths,
    layout: &Layout,
    resolve: &dyn Fn() -> Result<Port>,
    action: Action,
) -> Result<()> {
    let local = paths.device_local.join("device");
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&local)
            .and_then(|()| std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o700)))
            .map_err(|error| format!("{}: {error}", local.display()))?;
    }
    let session = Session {
        layout,
        local,
        resolve,
    };
    match action {
        Action::Backup => session.backup(),
        Action::Flash(image) => {
            let bytes =
                std::fs::read(&image).map_err(|error| format!("{}: {error}", image.display()))?;
            let image = CyclingImage::parse(bytes, layout)?;
            session.flash(Some(image))
        }
        Action::Rollback => session.flash(None),
        Action::Stock { confirmed } => {
            confirm_restore(confirmed)?;
            let backup = Backup::load(&session.local, layout)?;
            session.restore(&backup)
        }
        Action::StockSelect => session.stock_select(),
    }
}

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned())
    }
}

impl Session<'_> {
    fn connect(&self, strict: bool) -> Result<(Rom, Metadata, String)> {
        let port = (self.resolve)()?;
        let (rom, identity) = Rom::enter(&port, &self.local)?;
        let (rom, metadata) = self.or_reset(rom, |rom| {
            let metadata = Metadata(rom.read(self.layout.metadata)?);
            if strict {
                metadata.check_partitions(self.layout)?;
                metadata.check_records(self.layout)?;
            }
            Ok(metadata)
        })?;
        Ok((rom, metadata, identity))
    }

    fn reconnect(&self) -> Result<(Rom, Metadata, String)> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match self.connect(true) {
                Ok(connected) => return Ok(connected),
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    fn or_reset<T>(
        &self,
        mut rom: Rom,
        check: impl FnOnce(&mut Rom) -> Result<T>,
    ) -> Result<(Rom, T)> {
        match check(&mut rom) {
            Ok(value) => Ok((rom, value)),
            Err(error) => Err(match self.reboot(rom) {
                Ok(()) => format!(
                    "{error} (nothing was selected; the device was reset into the slot it ran)"
                ),
                Err(reset) => format!("{error}; the reset after it failed too: {reset}"),
            }),
        }
    }

    fn baseline(&self, rom: &mut Rom, identity: &str, metadata: &Metadata) -> Result<Backup> {
        let backup = Backup::load(&self.local, self.layout)?;
        require(
            identity == backup.identity,
            "Connected device does not match the backup",
        )?;
        require(
            metadata.0[..SECTOR as usize] == *backup.metadata_sector(self.layout),
            "Partition table changed since backup",
        )?;
        let bootloader = rom.read(self.layout.bootloader())?;
        require(
            sha256_hex(&bootloader) == backup.bootloader_sha256(),
            "Bootloader changed since backup",
        )?;
        Ok(backup)
    }

    fn header(&self, rom: &mut Rom, slot: Slot) -> Result<Vec<u8>> {
        rom.read(Range {
            offset: self.layout.slot(slot).offset,
            size: SECTOR,
        })
    }

    fn read_image(&self, rom: &mut Rom, slot: Slot) -> Result<CyclingImage> {
        let invalid = |error: String| {
            format!(
                "Slot {} does not hold a valid cycling image: {error}",
                slot.name()
            )
        };
        let cap = self.layout.image_cap;
        let mut size = 0x10_0000.min(cap);
        loop {
            let data = rom.read(Range {
                offset: self.layout.slot(slot).offset,
                size,
            })?;
            let span = image_span(&data).map_err(invalid)?;
            if let Some(span) = span
                && span <= data.len()
            {
                return CyclingImage::parse(data[..span].to_vec(), self.layout).map_err(invalid);
            }
            let need = span.unwrap_or(0) as u32;
            if size >= cap || need > cap {
                return Err(invalid("Image exceeds the slot cap".into()));
            }
            size = cap.min((size * 2).max(need.div_ceil(SECTOR) * SECTOR));
        }
    }

    fn reboot(&self, rom: Rom) -> Result<()> {
        let Some(captured) = rom.reboot(self.resolve, BOOT_CAPTURE) else {
            println!("USB boot capture unavailable after reset.");
            return Ok(());
        };
        let log = self.local.join(format!("{}-boot.log", nanos()));
        let _ = std::fs::write(&log, &captured);
        let text = String::from_utf8_lossy(&captured);
        require(
            !text.contains("waiting for download") && !text.contains("DOWNLOAD(USB/UART0)"),
            &format!(
                "Device is still in ROM download mode; inspect {}",
                log.display()
            ),
        )
    }

    fn select(&self, mut rom: Rom, metadata: &Metadata, slot: Slot) -> Result<()> {
        let selection = metadata.selection(self.layout, slot)?;
        rom.write(&Write::Selection(&selection), self.layout)?;
        let after = Metadata(rom.read(self.layout.metadata)?);
        require(
            after == selection.expected,
            "Boot selection readback does not match the planned change",
        )?;
        self.reboot(rom)?;
        println!("Slot {} selected; watchdog reset sent.", slot.name());
        Ok(())
    }

    fn backup(&self) -> Result<()> {
        let (rom, metadata, identity) = self.connect(true)?;
        if self.local.join("manifest.json").exists() {
            let (rom, backup) =
                self.or_reset(rom, |rom| self.baseline(rom, &identity, &metadata))?;
            let differing = differing_sectors(
                &metadata.0,
                &backup.flash
                    [self.layout.metadata.offset as usize..self.layout.metadata.end() as usize],
            );
            let differing: Vec<String> = differing
                .iter()
                .map(|offset| format!("{:#x}", offset + self.layout.metadata.offset))
                .collect();
            println!(
                "The private backup is verified (flash, stock and bootloader hashes, stock in slot A, its \
                 partition table) and matches this device's identity, partition table and bootloader. \
                 Sectors after the table that differ from it: [{}] (NVS and the OTA selection change after \
                 stock). Not overwritten.",
                differing.join(", ")
            );
            self.reboot(rom)?;
            let ready = console::ready(
                self.resolve,
                &self.local.join(format!("{}-console.log", nanos())),
            )?;
            println!(
                "Reset into slot {}; ready for work after {:.1} s.",
                ready.info.get("slot").map_or("?", String::as_str),
                ready.waited.as_secs_f64()
            );
            return Ok(());
        }
        let (rom, (flash, stock_length)) = self.or_reset(rom, |rom| {
            require(
                metadata.selected(self.layout)? == Slot::A,
                "Boot stock slot A before making the baseline backup",
            )?;
            let refusal = format!(
                "Slot A holds cycling firmware, so it cannot become the stock baseline; copy the existing \
                 verified backup (flash.bin, stock.bin, manifest.json) into {} instead",
                self.local.display()
            );
            require(!is_cycling(&self.header(rom, Slot::A)?, self.layout), &refusal)?;
            println!(
                "Reading the full {} MiB flash. This takes about two minutes.",
                self.layout.flash_size >> 20
            );
            let flash = rom.read(Range {
                offset: 0,
                size: self.layout.flash_size,
            })?;
            require(rom.holds(0, &flash)?, "Device digest mismatch")?;
            let slot_a = self.layout.slots[0];
            let stock = &flash[slot_a.offset as usize..slot_a.end() as usize];
            let stock_length = image_length(stock)?;
            require(!is_cycling(&stock[..stock_length], self.layout), &refusal)?;
            Ok((flash, stock_length))
        })?;
        let slot_a = self.layout.slots[0].offset as usize;
        let stock = &flash[slot_a..slot_a + stock_length];
        let write = |name: &str, data: &[u8]| {
            let path = self.local.join(name);
            private_write(&path, data)
        };
        write("flash.bin", &flash)?;
        write("stock.bin", stock)?;
        let manifest = serde_json::json!({
            "identity": identity,
            "flash_sha256": sha256_hex(&flash),
            "stock_sha256": sha256_hex(stock),
            "stock_length": stock.len(),
            "bootloader_region_sha256": sha256_hex(&flash[..self.layout.metadata.offset as usize]),
        });
        write("manifest.json", format!("{manifest:#}\n").as_bytes())?;
        self.reboot(rom)?;
        println!("Full backup verified; stock watchdog reset sent. Confirm the screen.");
        Ok(())
    }

    fn flash(&self, image: Option<CyclingImage>) -> Result<()> {
        let started = Instant::now();
        let (rom, metadata, identity) = self.connect(true)?;
        let running = metadata.selected(self.layout)?;
        let target = InactiveSlot::of(&metadata, self.layout)?;
        let (rom, (image, running_contents)) = self.or_reset(rom, |rom| {
            let backup = self.baseline(rom, &identity, &metadata)?;
            let running_contents = Contents::of(&self.header(rom, running)?, &backup.stock, self.layout);
            let image = match image {
                None => {
                    let image = self.read_image(rom, target.slot())?;
                    println!(
                        "Slot {} is selected; returning to the cycling image in slot {}.",
                        running.name(),
                        target.slot().name()
                    );
                    image
                }
                Some(image) => {
                    let held = Contents::of(&self.header(rom, target.slot())?, &backup.stock, self.layout);
                    let note = if held == Contents::Stock { "; stock stays in the verified backup" } else { "" };
                    println!(
                        "Slot {} ({}) is selected; writing slot {} (held {}{note}).",
                        running.name(),
                        running_contents.word(),
                        target.slot().name(),
                        held.word()
                    );
                    let before = self.owned_digests(rom)?;
                    rom.write(&Write::Image { slot: target, image: &image }, self.layout)?;
                    require(
                        self.owned_digests(rom)? == before,
                        "The flash changed the ride and settings reservations",
                    )?;
                    println!(
                        "Slot {} written and verified; every owned range ({}) is unchanged (stub MD5).",
                        target.slot().name(),
                        self.layout.owned.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")
                    );
                    image
                }
            };
            Ok((image, running_contents))
        })?;
        self.boot(
            rom,
            &metadata,
            target.slot(),
            running,
            &image,
            running_contents,
        )?;
        println!(
            "Ready for work {:.1} s after the task started.",
            started.elapsed().as_secs_f64()
        );
        Ok(())
    }

    fn owned_digests(&self, rom: &mut Rom) -> Result<Vec<u128>> {
        self.layout
            .owned
            .iter()
            .map(|(_, range)| rom.digest(*range))
            .collect()
    }

    fn boot(
        &self,
        rom: Rom,
        metadata: &Metadata,
        slot: Slot,
        previous: Slot,
        image: &CyclingImage,
        previous_contents: Contents,
    ) -> Result<()> {
        if let Err(error) = self.select(rom, metadata, slot) {
            return self.switch_back(
                slot,
                previous,
                &format!("failed after selection ({error})"),
                previous_contents,
            );
        }
        let problem = match self.await_boot(slot, image.maintenance) {
            Ok(Booted::Ready) => return Ok(()),
            Ok(Booted::NotAdmitted(why)) => {
                return Err(format!(
                    "Slot {} booted and stays selected: {why}",
                    slot.name()
                ));
            }
            Err(problem) => problem,
        };
        self.switch_back(slot, previous, &problem, previous_contents)
    }

    /// Err means the slot did not come up as itself: the caller switches back.
    fn await_boot(&self, slot: Slot, maintenance: bool) -> std::result::Result<Booted, String> {
        if maintenance {
            let deadline = Instant::now() + console::BOOT_SECONDS;
            let mut last = String::new();
            while Instant::now() < deadline {
                match (self.resolve)().and_then(|port| maintenance::info(&port)) {
                    Ok(bytes) => {
                        println!(
                            "Running slot {} per OTA selection (the maintenance image does not report its slot); \
                             protocol=maintenance medium={bytes} bytes",
                            slot.name()
                        );
                        return Ok(Booted::Ready);
                    }
                    Err(error) => last = error,
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            return Err(format!(
                "did not answer the maintenance INFO frame within {} s ({last})",
                console::BOOT_SECONDS.as_secs()
            ));
        }
        let log = self.local.join(format!("{}-console.log", nanos()));
        let started = Instant::now();
        let (mut console, info) = console::answer(self.resolve, &log)?;
        let reported = info.get("slot").cloned().unwrap_or_default();
        if reported != slot.name().to_string() {
            return Err(format!("was selected but INFO reports slot {reported}"));
        }
        let commit = info.get("commit").map_or("?", String::as_str);
        if let Err(why) = console::admit(&mut console) {
            return Ok(Booted::NotAdmitted(format!(
                "commit={commit} answers INFO, but {why}"
            )));
        }
        drop(console);
        println!(
            "Running slot {} per INFO; commit={commit}; ready for work {:.1} s after the reset.",
            slot.name(),
            started.elapsed().as_secs_f64()
        );
        match (self.resolve)().and_then(|port| set_clock(&port, &log)) {
            Ok(time) => println!("Clock set from this machine: {time}"),
            Err(error) => println!("Clock not set ({error}); run cargo dev time-sync"),
        }
        Ok(Booted::Ready)
    }

    fn switch_back(
        &self,
        slot: Slot,
        previous: Slot,
        problem: &str,
        previous_contents: Contents,
    ) -> Result<()> {
        println!(
            "Slot {} {problem}; switching back to slot {}.",
            slot.name(),
            previous.name()
        );
        let reselected = self
            .reconnect()
            .and_then(|(rom, current, _)| self.select(rom, &current, previous));
        if let Err(error) = reselected {
            return Err(format!(
                "Slot {} {problem}, and switching back to slot {} failed: {error}. \
                 Reconnect, then run cargo dev rollback or cargo dev stock. Logs: {}",
                slot.name(),
                previous.name(),
                self.local.display()
            ));
        }
        let state = match previous_contents {
            Contents::Cycling { maintenance } => match self.await_boot(previous, maintenance) {
                Ok(_) => format!("slot {} answers again", previous.name()),
                Err(error) => format!("its console fails too ({error})"),
            },
            _ => "it holds stock; confirm the screen".into(),
        };
        Err(format!(
            "Slot {} {problem}. Reselected slot {}; {state}. Logs: {}",
            slot.name(),
            previous.name(),
            self.local.display()
        ))
    }

    fn restore(&self, backup: &Backup) -> Result<()> {
        let (rom, _, identity) = self.connect(false)?;
        let (mut rom, ()) = self.or_reset(rom, |_| {
            require(
                identity == backup.identity,
                "Connected device does not match the backup",
            )
        })?;
        let whole = Range {
            offset: 0,
            size: self.layout.flash_size,
        };
        println!("Reading the full flash before restore. This takes about two minutes.");
        let current = rom.read(whole)?;
        let plan = backup.restore_plan(&current, self.layout)?;
        let sectors: u32 = plan.iter().map(|run| run.range.size / SECTOR).sum();
        println!(
            "Restoring {sectors} differing sectors in {} writes.",
            plan.len()
        );
        for run in &plan {
            rom.write(&Write::Restore(run), self.layout)?;
        }
        println!("Reading the full flash back for sector-wise verification.");
        let after = rom.read(whole)?;
        let bad = differing_sectors(&after, &backup.flash);
        if let Some(first) = bad.first() {
            return Err(format!(
                "{} sectors differ from the backup, first at {first:#x}; rerun cargo dev stock",
                bad.len()
            ));
        }
        self.reboot(rom)?;
        println!(
            "Full stock restore verified; watchdog reset sent. Stock can remove USB: confirm the screen."
        );
        Ok(())
    }

    fn stock_select(&self) -> Result<()> {
        let (rom, metadata, identity) = self.connect(true)?;
        let (rom, ()) = self.or_reset(rom, |rom| {
            let backup = self.baseline(rom, &identity, &metadata)?;
            let slot_a = self.layout.slots[0].offset;
            require(
                rom.holds(slot_a, &backup.stock)?,
                "Slot A no longer holds stock; use cargo dev stock for the full restore",
            )
        })?;
        self.select(rom, &metadata, Slot::A)?;
        println!("Stock can remove USB: confirm the screen.");
        Ok(())
    }
}

/// Backup files hold the owner's flash: readable by the owner only.
fn private_write(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::fs::PermissionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(data)
        })
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn confirm_restore(confirmed: bool) -> Result<()> {
    if confirmed {
        return Ok(());
    }
    // SAFETY: isatty only inspects the descriptor.
    require(
        unsafe { libc::isatty(0) } == 1,
        "A full stock restore rewrites the whole flash; pass --confirm-restore",
    )?;
    println!("This rewrites the whole flash with the verified stock backup (eFuses untouched).");
    print!("Cycling rides and settings on the device are lost. Type RESTORE to continue: ");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    require(line.trim() == "RESTORE", "Restore cancelled")
}

pub fn set_clock(port: &Port, log: &Path) -> Result<String> {
    let mut console = Console::open(port, log)?;
    for _ in 0..20 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let second = now.as_secs() + 1;
        std::thread::sleep(Duration::from_secs(second) - now);
        let reply = console.command(&format!("TIME SET {second}"), REPLY_SECONDS)?;
        match reply.status.as_str() {
            "OK" => {
                return console
                    .command("TIME", REPLY_SECONDS)
                    .map(|reply| reply.data);
            }
            "BUSY" => std::thread::sleep(Duration::from_millis(500)),
            _ => return Err(format!("TIME SET answered {} {}", reply.status, reply.data)),
        }
    }
    Err("TIME SET stayed BUSY for 30 s".into())
}
