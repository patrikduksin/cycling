//! Hunt only: the app core was held parked by the radio core for more than
//! 1 s. From its answer handler (interrupts masked, RAM code) it keeps in
//! RTC-fast memory what it can see of the radio core, then resets the chip.
//! `TEST 51` prints the record on any later boot.
//!
//! Words: 0 magic, 1 seq, 2..10 park state from `cores.rs`, 10, 11 unused, 12 core 1 INTERRUPT,
//! 13..17 core 0 matrix status 0..3, 17 USB_DEVICE int_raw, 18 int_ena,
//! 19..25 core 0 debug assist (inst, status, data, ls0stat, ls0addr,
//! ls0data), 25 pending count, 26..38 pending sources (source | core 0
//! map << 8 | core 1 map << 16), 38..70 16 fast (pc, sp) samples about 2 µs
//! apart, 70..86 8 slow (pc, sp) samples 100 ms apart, 86..134 48 words of
//! core 0's stack from the last fast sample's SP.

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

const MAGIC: u32 = 0x504B_5354;
const STATE: usize = 8;
const PENDING: usize = 12;
const FAST: usize = 16;
const SLOW: usize = 8;
const STACK: usize = 48;
const PENDING_AT: usize = 26;
const FAST_AT: usize = PENDING_AT + PENDING;
const SLOW_AT: usize = FAST_AT + 2 * FAST;
const STACK_AT: usize = SLOW_AT + 2 * SLOW;
const WORDS: usize = STACK_AT + STACK;
const SOURCES: usize = 99;
const MHZ: u32 = 240;

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut PARK_STUCK: [u32; WORDS] = [0; WORDS];

#[inline(always)]
fn put(at: usize, word: u32) {
    // SAFETY: only `keep` writes, once, on the app core, before a reset.
    unsafe { write_volatile(addr_of_mut!(PARK_STUCK[at]), word) };
}

#[inline(always)]
fn wait(cycles: u32) {
    let began = esp_hal::xtensa_lx::timer::get_cycle_count();
    while esp_hal::xtensa_lx::timer::get_cycle_count().wrapping_sub(began) < cycles {
        core::hint::spin_loop();
    }
}

#[inline(always)]
pub(super) fn keep(state: [u32; STATE]) -> ! {
    // SAFETY: fixed register blocks, read only but for the debug assist
    // recording switch and the reset.
    let debug = unsafe { &*esp32s3::ASSIST_DEBUG::ptr() }.cpu(0);
    let matrix0 = unsafe { &*esp32s3::INTERRUPT_CORE0::ptr() };
    let matrix1 = unsafe { &*esp32s3::INTERRUPT_CORE1::ptr() };
    let usb = unsafe { &*esp32s3::USB_DEVICE::ptr() };
    debug.rcd_pdebugenable().write(|w| w.rcd_pdebugenable().set_bit());
    debug.rcd_recording().write(|w| w.rcd_recording().set_bit());
    // SAFETY: as in `put`.
    let seq = unsafe { read_volatile(addr_of!(PARK_STUCK[1])) };
    let seq = if unsafe { read_volatile(addr_of!(PARK_STUCK[0])) } == MAGIC {
        seq.wrapping_add(1)
    } else {
        1
    };
    put(0, 0);
    put(1, seq);
    let mut at = 2;
    while at < 2 + STATE {
        put(at, state[at - 2]);
        at += 1;
    }
    put(10, 0);
    put(11, 0);
    put(12, esp_hal::xtensa_lx::interrupt::get());
    let mut status = [0u32; 4];
    let mut n = 0;
    while n < 4 {
        status[n] = matrix0.core_0_intr_status(n).read().bits();
        put(13 + n, status[n]);
        n += 1;
    }
    put(17, usb.int_raw().read().bits());
    put(18, usb.int_ena().read().bits());
    put(19, debug.rcd_pdebuginst().read().bits());
    put(20, debug.rcd_pdebugstatus().read().bits());
    put(21, debug.rcd_pdebugdata().read().bits());
    put(22, debug.rcd_pdebugls0stat().read().bits());
    put(23, debug.rcd_pdebugls0addr().read().bits());
    put(24, debug.rcd_pdebugls0data().read().bits());
    let mut pending = 0;
    let mut source = 0;
    while source < SOURCES {
        if status[source / 32] >> (source % 32) & 1 == 1 {
            if pending < PENDING {
                put(
                    PENDING_AT + pending,
                    source as u32
                        | matrix0.core_0_intr_map(source).read().bits() << 8
                        | matrix1.core_1_intr_map(source).read().bits() << 16,
                );
            }
            pending = (pending + 1).min(SOURCES);
        }
        source += 1;
    }
    put(25, pending as u32);
    let mut sp = 0;
    let mut sample = 0;
    while sample < FAST {
        let pc = debug.rcd_pdebugpc().read().bits();
        sp = debug.rcd_sp().read().bits();
        put(FAST_AT + 2 * sample, pc);
        put(FAST_AT + 2 * sample + 1, sp);
        wait(2 * MHZ);
        sample += 1;
    }
    if (0x3FC8_8000..0x3FD0_0000 - 4 * STACK as u32).contains(&sp) && sp % 4 == 0 {
        let mut word = 0;
        while word < STACK {
            // SAFETY: inside internal DRAM, word aligned; core 0 is stuck.
            let value = unsafe { read_volatile((sp as *const u32).add(word)) };
            put(STACK_AT + word, value);
            word += 1;
        }
    }
    sample = 0;
    while sample < SLOW {
        wait(100_000 * MHZ);
        put(SLOW_AT + 2 * sample, debug.rcd_pdebugpc().read().bits());
        put(SLOW_AT + 2 * sample + 1, debug.rcd_sp().read().bits());
        sample += 1;
    }
    put(0, MAGIC);
    // SAFETY: a system reset; nothing is stalled in hardware, and RTC-fast
    // memory survives it.
    unsafe { &*esp32s3::RTC_CNTL::ptr() }
        .options0()
        .modify(|_, w| w.sw_sys_rst().set_bit());
    loop {
        core::hint::spin_loop();
    }
}

/// `TEST 51`: the last record, `none` without one.
pub fn report(out: &mut dyn core::fmt::Write) {
    // SAFETY: as in `put`; written only before a reset.
    let words = unsafe { read_volatile(addr_of!(PARK_STUCK)) };
    if words[0] != MAGIC {
        let _ = out.write_str("park_stuck=none");
        return;
    }
    let _ = out.write_str("park_stuck=");
    for word in &words[1..] {
        let _ = write!(out, "{word:x},");
    }
}
