//! Stack high-water marks. Startup paints a stack's unused words, and STATUS
//! counts the words still painted, so a report shows the least free stack
//! seen since boot rather than a reserved size.
use core::ptr::{addr_of, read_volatile, write_volatile};

unsafe extern "C" {
    static _stack_start_cpu0: u32;
    static _stack_end_cpu0: u32;
}

const PAINT: u32 = 0x5354_4b21;
/// esp-hal watches a guard word 60 bytes above the stack's end; never write it.
const GUARD_BYTES: usize = 64;
/// With interrupts disabled, nothing runs further than this below the
/// painter's own frame.
const MARGIN: usize = 512;

/// One stack's bounds: it grows down from `high` to its end below `low`.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    /// The lowest word that may be painted, above the guard.
    low: usize,
    high: usize,
}

impl Region {
    /// The stack `main` runs on, core 0's.
    pub fn main() -> Self {
        Self {
            low: addr_of!(_stack_end_cpu0) as usize + GUARD_BYTES,
            high: addr_of!(_stack_start_cpu0) as usize,
        }
    }

    /// A stack of `bytes` from `bottom` up, such as the app core's.
    pub fn of(bottom: usize, bytes: usize) -> Self {
        Self {
            low: bottom + GUARD_BYTES,
            high: bottom + bytes,
        }
    }

    /// The top of the free words: below the caller's frame when it runs on
    /// this stack, else the whole stack.
    fn free_top(self, here: usize) -> usize {
        if (self.low..self.high).contains(&here) {
            here.saturating_sub(MARGIN) & !3
        } else {
            self.high & !3
        }
    }

    fn fill(self, high: usize) {
        let mut word = self.low;
        while word < high {
            // SAFETY: the words between the guard and `high` belong to this
            // stack below every live frame, and interrupts that could use
            // them are disabled while painting.
            unsafe { write_volatile(word as *mut u32, PAINT) };
            word += 4;
        }
    }

    /// Paint the stack below the caller. Call once, before anything runs
    /// deep on it.
    #[inline(never)]
    pub fn paint(self) {
        let here = 0u32;
        let high = self.free_top(addr_of!(here) as usize);
        esp_hal::xtensa_lx::interrupt::free(|| self.fill(high));
    }

    /// Bytes at the bottom of the stack that nothing has written since
    /// [`Region::paint`].
    pub fn untouched(self) -> usize {
        let mut word = self.low;
        // SAFETY: reads stay within this stack and stop at the first written
        // word, which lies below every live frame, or at its top.
        while word < self.high && unsafe { read_volatile(word as *const u32) } == PAINT {
            word += 4;
        }
        word - self.low
    }

    /// The lowest address a script call may reach: `guard` bytes above the
    /// stack's end, room for what a host call takes below WAMR's last check.
    pub fn floor(self, guard: usize) -> usize {
        self.low + guard
    }

    /// The bytes of this stack, the caller's, that `run` takes below this
    /// frame. The free stack is painted and `run` runs with this core's
    /// interrupts masked, so nothing else writes it; the other core never
    /// runs on this stack and is not held. STATUS's `stack_untouched` counts
    /// from this repaint on.
    #[inline(never)]
    pub fn depth(self, run: &mut dyn FnMut()) -> usize {
        let here = 0u32;
        let here = addr_of!(here) as usize;
        let high = self.free_top(here);
        esp_hal::xtensa_lx::interrupt::free(|| {
            self.fill(high);
            run();
        });
        here - (self.low + self.untouched())
    }
}
