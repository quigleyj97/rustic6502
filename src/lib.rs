//! A transistor-level 6502 simulator driven by the Visual6502 netlist.
//!
//! * [`netlist`] loads netlists (Visual6502 JS data or a compact native
//!   format), so other 6502 variants can be plugged in.
//! * [`sim`] is the switch-level simulation engine.
//! * [`cpu`] clocks a 6502-compatible netlist against 64 KiB of memory.
//! * [`trace`] records chosen nodes over time (VCD or a plain table), to
//!   check another implementation of the chip against this one.
//! * [`stimulus`] drives the input pins from a VCD, so both
//!   implementations can be given the same inputs.

pub mod cpu;
pub mod netlist;
pub mod sim;
pub mod stimulus;
pub mod trace;

pub use cpu::{Cpu6502, InputPin, Status};
pub use netlist::Netlist;
pub use sim::Sim;
pub use stimulus::Stimulus;
pub use trace::{NodeTracer, Probe, TraceFormat};

/// The default built-in netlist, in native format: the NMOS 6502 from
/// visual6502.org (`netlists/6502.netlist`).
pub const BUILTIN_NETLIST: &str = include_str!("../netlists/6502.netlist");

/// Parse [`BUILTIN_NETLIST`].
pub fn builtin_netlist() -> Netlist {
    Netlist::from_native(BUILTIN_NETLIST).expect("built-in netlist is valid")
}

/// A netlist compiled into the library, so a binary built from it needs no
/// data files at run time.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinNetlist {
    /// Short name, such as `2a03`. The CLI's `--netlist` accepts it.
    pub name: &'static str,
    /// One-line description of the chip.
    pub description: &'static str,
    /// The netlist, in native format.
    pub text: &'static str,
}

impl BuiltinNetlist {
    /// Parse [`text`](Self::text).
    pub fn parse(&self) -> Netlist {
        Netlist::from_native(self.text).expect("built-in netlist is valid")
    }
}

/// Every netlist compiled into the library. The first is the default,
/// [`BUILTIN_NETLIST`].
pub const BUILTIN_NETLISTS: &[BuiltinNetlist] = &[
    BuiltinNetlist {
        name: "6502",
        description: "NMOS 6502, revision D, from Visual6502",
        text: BUILTIN_NETLIST,
    },
    BuiltinNetlist {
        name: "2a03",
        description: "Ricoh 2A03, the NES CPU, from Quietust's Visual6502 fork",
        text: include_str!("../netlists/ricoh_2a03.netlist"),
    },
];

/// The built-in netlist called `name`, ignoring ASCII case.
pub fn find_builtin_netlist(name: &str) -> Option<&'static BuiltinNetlist> {
    BUILTIN_NETLISTS
        .iter()
        .find(|b| b.name.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_netlists_parse_and_have_6502_pads() {
        for b in BUILTIN_NETLISTS {
            cpu::Pins::from_netlist(&b.parse()).unwrap_or_else(|e| panic!("{}: {e}", b.name));
        }
    }

    #[test]
    fn find_builtin_netlist_by_name() {
        for b in BUILTIN_NETLISTS {
            // `find` returns the first match, so this also checks that no two
            // entries share a name.
            let found = find_builtin_netlist(&b.name.to_uppercase()).unwrap();
            assert!(std::ptr::eq(found, b), "duplicate name {}", b.name);
        }
        assert!(find_builtin_netlist("z80").is_none());
    }
}
