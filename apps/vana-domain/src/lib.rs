//! VANA's domain: rides, courses, workouts, sensors and what VANA keeps on
//! FILES. Nothing here draws or reaches the app; it takes what it needs as
//! arguments.
#![no_std]

#[cfg(all(feature = "invariants", target_os = "none"))]
compile_error!("invariants checks run in the simulator and never reach a device");

#[cfg(any(test, feature = "invariants", feature = "testing"))]
extern crate std;

#[macro_export]
macro_rules! invariants {
    ($vis:vis enum $name:ident of $this:ident: $owner:ty {
        $($rule:ident: $text:literal if $broken:expr,)+
    }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $name {
            $($rule,)+
        }

        impl $name {
            #[cfg(any(test, feature = "testing"))]
            pub const ALL: &[Self] = &[$(Self::$rule,)+];

            $vis fn of($this: &$owner) -> Option<Self> {
                $(if $broken {
                    return Some(Self::$rule);
                })+
                None
            }
        }

        impl core::fmt::Display for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(match self {
                    $(Self::$rule => $text,)+
                })
            }
        }
    };
}

#[macro_export]
macro_rules! state {
    ($owner:ty = $name:literal) => {
        #[cfg(not(target_os = "none"))]
        impl firmware_services::why::State for $owner {
            fn fields(&self, out: &mut firmware_services::why::Fields<'_>) {
                out.field($name, self);
            }
        }
    };
    ($owner:ty { $($field:ident),+ $(,)? }) => {
        #[cfg(not(target_os = "none"))]
        impl firmware_services::why::State for $owner {
            fn fields(&self, out: &mut firmware_services::why::Fields<'_>) {
                $(out.field(::core::stringify!($field), &self.$field);)+
            }
        }
    };
}

/// What a device calls itself: the FIT file's product and the phone's
/// device name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Product {
    /// At most 15 bytes: the FIT product-name field holds 16 with its end.
    pub name: &'static str,
    pub fit_id: u16,
}

pub mod kept;
pub mod ride;
pub mod sensors;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod workout;
