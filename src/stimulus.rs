//! Drive the chip's input pins from a schedule of changes, read from a
//! Value Change Dump.
//!
//! The VCD uses the same conventions as the one [`crate::trace`] writes, so
//! a trace of the input pins can be played back as a stimulus:
//!
//! * One time unit is one half-cycle, and time 0 is the state
//!   [`Cpu6502::reset`] leaves the chip in. `$timescale` is ignored.
//! * Values are pin levels, the same values a trace records: `0` asserts
//!   the active-low /RES, /IRQ and /NMI.
//! * A change at time `t` is made once half-cycle `t` has settled (its
//!   clock edge and bus access are done) and before it is sampled, so a
//!   trace shows it at `t`. The next clock edge is the first one that
//!   happens with the new level.
//!
//! Signals are matched to pins by name, ignoring `$scope`: `res`, `irq`,
//! `nmi`, `rdy` and `so`, or any other name the netlist gives those nodes
//! (see [`InputPin::resolve`]). Only a subset of VCD is accepted, and
//! anything outside it is an error rather than being skipped: every `$var`
//! must be a 1-bit input pin, every value `0` or `1` (scalar `0!` or vector
//! `b1 !`), and time must not go backwards. `$dumpvars`, `$dumpall`,
//! `$dumpon` and `$dumpoff` hold ordinary value changes; other sections
//! (`$date`, `$comment`, `$scope`, ...) are skipped.
//!
//! ```text
//! $scope module tb $end
//! $var wire 1 ! irq $end
//! $var wire 1 " res $end
//! $upscope $end
//! $enddefinitions $end
//! #100
//! 0!
//! #140
//! 1!
//! #200
//! 0"
//! #216
//! 1"
//! ```

use std::collections::HashMap;

use crate::cpu::{Cpu6502, InputPin};

/// One scheduled pin change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub half_cycle: u64,
    pub pin: InputPin,
    pub high: bool,
}

/// A time-ordered list of pin changes, and how far through it a run is.
#[derive(Debug, Clone, Default)]
pub struct Stimulus {
    changes: Vec<Change>,
    next: usize,
}

impl Stimulus {
    /// A stimulus making `changes`. Changes at the same half-cycle are made
    /// in the order given, so the last one for a pin wins.
    pub fn new(mut changes: Vec<Change>) -> Self {
        changes.sort_by_key(|c| c.half_cycle);
        Stimulus { changes, next: 0 }
    }

    /// Read a stimulus from VCD text (see the [module docs](self)).
    /// `resolve` maps a signal's name to the pin it drives, or `None` if it
    /// isn't an input pin; [`InputPin::resolve`] does this for a netlist.
    /// Errors give the 1-based line number.
    pub fn parse_vcd(
        text: &str,
        resolve: impl Fn(&str) -> Option<InputPin>,
    ) -> Result<Self, String> {
        let mut toks = text
            .lines()
            .enumerate()
            .flat_map(|(i, l)| l.split_whitespace().map(move |t| (i + 1, t)));
        let mut codes: HashMap<&str, Vec<InputPin>> = HashMap::new();
        let mut in_header = true;
        let mut time = 0;
        let mut changes = Vec::new();
        let mut last_line = 0;

        while let Some((line, tok)) = toks.next() {
            last_line = line;
            let err = |msg: String| format!("line {line}: {msg}");
            if let Some(kw) = tok.strip_prefix('$') {
                // Everything up to the section's `$end`.
                let mut section = || -> Result<Vec<&str>, String> {
                    let mut fields = Vec::new();
                    for (_, t) in toks.by_ref() {
                        if t == "$end" {
                            return Ok(fields);
                        }
                        fields.push(t);
                    }
                    Err(err(format!("${kw} has no $end")))
                };
                match kw {
                    "var" => {
                        let fields = section()?;
                        if !in_header {
                            return Err(err("$var after $enddefinitions".into()));
                        }
                        let [_kind, size, code, name] = fields[..] else {
                            return Err(err(format!(
                                "expected `$var <type> 1 <code> <name> $end` (no bit-select), got `$var {} $end`",
                                fields.join(" ")
                            )));
                        };
                        let name = name.strip_prefix('\\').unwrap_or(name);
                        if size != "1" {
                            return Err(err(format!(
                                "'{name}' is {size} bits wide; only 1-bit signals are supported"
                            )));
                        }
                        let pin = resolve(name).ok_or_else(|| {
                            let names: Vec<_> = InputPin::ALL.iter().map(|p| p.name()).collect();
                            err(format!(
                                "'{name}' is not an input pin (the inputs are {})",
                                names.join(", ")
                            ))
                        })?;
                        codes.entry(code).or_default().push(pin);
                    }
                    "enddefinitions" => {
                        section()?;
                        in_header = false;
                    }
                    // Their contents are ordinary value changes; the closing
                    // `$end` is skipped below.
                    "dumpvars" | "dumpall" | "dumpon" | "dumpoff" if !in_header => {}
                    "end" => {}
                    _ => {
                        section()?;
                    }
                }
                continue;
            }
            if in_header {
                return Err(err(format!("unexpected '{tok}' before $enddefinitions")));
            }
            if let Some(t) = tok.strip_prefix('#') {
                let t: u64 = t
                    .parse()
                    .map_err(|_| err(format!("bad time '{tok}'")))?;
                if t < time {
                    return Err(err(format!("time #{t} goes backwards (after #{time})")));
                }
                time = t;
                continue;
            }
            let (value, code) = match tok.as_bytes()[0] {
                b'b' | b'B' => {
                    let Some((_, code)) = toks.next() else {
                        return Err(err(format!("'{tok}' has no identifier code")));
                    };
                    (&tok[1..], code)
                }
                b'r' | b'R' | b's' | b'S' => {
                    return Err(err(format!("real and string values are not supported: '{tok}'")));
                }
                _ => tok.split_at(tok.chars().next().map_or(0, char::len_utf8)),
            };
            let high = match value {
                "0" => false,
                "1" => true,
                "x" | "X" | "z" | "Z" => {
                    return Err(err(format!("'{value}' is not a level a pin can be driven to; use 0 or 1")));
                }
                _ => return Err(err(format!("unexpected '{tok}'"))),
            };
            let pins = codes
                .get(code)
                .ok_or_else(|| err(format!("undeclared identifier code '{code}'")))?;
            changes.extend(pins.iter().map(|&pin| Change {
                half_cycle: time,
                pin,
                high,
            }));
        }
        if in_header {
            return Err(format!("line {last_line}: no $enddefinitions"));
        }
        Ok(Self::new(changes))
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Make every change scheduled up to `cpu.half_cycles` that hasn't been
    /// made yet. Call it after [`Cpu6502::reset`] and after each
    /// [`Cpu6502::half_step`], before sampling a trace.
    pub fn apply(&mut self, cpu: &mut Cpu6502) {
        while let Some(c) = self.changes.get(self.next)
            && c.half_cycle <= cpu.half_cycles
        {
            cpu.set_input(c.pin, c.high);
            self.next += 1;
        }
    }

    /// Whether every change has been made.
    pub fn is_done(&self) -> bool {
        self.next == self.changes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use InputPin::*;

    fn parse(text: &str) -> Result<Vec<Change>, String> {
        let resolve = |n: &str| InputPin::ALL.into_iter().find(|p| p.name() == n);
        Stimulus::parse_vcd(text, resolve).map(|s| s.changes)
    }

    fn ch(half_cycle: u64, pin: InputPin, high: bool) -> Change {
        Change {
            half_cycle,
            pin,
            high,
        }
    }

    #[test]
    fn parses_a_dump() {
        let text = "\
$date today $end
$version
   some tool
$end
$comment one time unit = one half-cycle $end
$timescale 1ns $end
$scope module tb $end
$scope module cpu $end
$var wire 1 ! irq $end
$var reg 1 \" \\rdy $end
$upscope $end
$var wire 1 # nmi $end
$var wire 1 # so $end
$upscope $end
$enddefinitions $end
#0
$dumpvars
1!
1\"
$end
#10
0! 1#
#12 b0 \"
$comment a mid-stream comment $end
#12
1!
";
        assert_eq!(
            parse(text).unwrap(),
            [
                ch(0, Irq, true),
                ch(0, Rdy, true),
                ch(10, Irq, false),
                // Two signals sharing a code both change.
                ch(10, Nmi, true),
                ch(10, So, true),
                ch(12, Rdy, false),
                ch(12, Irq, true),
            ]
        );
    }

    #[test]
    fn empty_stimulus() {
        assert_eq!(parse("$enddefinitions $end").unwrap(), []);
    }

    #[test]
    fn rejects_what_it_cannot_play() {
        let header = "$var wire 1 ! irq $end\n$enddefinitions $end\n";
        let cases = [
            ("$var wire 1 ! foo $end", "line 1: 'foo' is not an input pin (the inputs are res, irq, nmi, rdy, so)"),
            ("$var wire 2 ! irq $end", "line 1: 'irq' is 2 bits wide"),
            ("$var wire 1 ! irq [0] $end", "line 1: expected `$var <type> 1 <code> <name> $end`"),
            ("$var wire 1 ! irq", "line 1: $var has no $end"),
            ("$var wire 1 ! irq $end\n0!", "line 2: unexpected '0!' before $enddefinitions"),
            ("$var wire 1 ! irq $end", "line 1: no $enddefinitions"),
            (&format!("{header}#5\n#4"), "line 4: time #4 goes backwards (after #5)"),
            (&format!("{header}#x"), "line 3: bad time '#x'"),
            (&format!("{header}x!"), "line 3: 'x' is not a level"),
            (&format!("{header}z!"), "line 3: 'z' is not a level"),
            (&format!("{header}b10 !"), "line 3: unexpected 'b10'"),
            (&format!("{header}b1"), "line 3: 'b1' has no identifier code"),
            (&format!("{header}r1.5 !"), "line 3: real and string values"),
            (&format!("{header}1\""), "line 3: undeclared identifier code '\"'"),
            (&format!("{header}1"), "line 3: undeclared identifier code ''"),
            (&format!("{header}$var wire 1 \" nmi $end"), "line 3: $var after $enddefinitions"),
        ];
        for (text, want) in cases {
            let got = parse(text).expect_err(text);
            assert!(got.starts_with(want), "{text:?}: got {got:?}, want {want:?}");
        }
    }
}
