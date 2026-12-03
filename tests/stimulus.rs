//! Driving the input pins from a VCD stimulus, through the library and the
//! `run --stimulus` CLI.

use std::path::PathBuf;
use std::process::Command;

use rustic6502::stimulus::Change;
use rustic6502::{Cpu6502, InputPin, Netlist, Stimulus, builtin_netlist};

fn ricoh_2a03() -> Netlist {
    Netlist::from_native(include_str!("../netlists/ricoh_2a03.netlist")).unwrap()
}

/// Resolve the canonical pin names, as for any netlist using them.
fn canonical(name: &str) -> Option<InputPin> {
    InputPin::ALL.into_iter().find(|p| p.name() == name)
}

/// A pulse on /RES released at an even half-cycle (in phi1) restarts the
/// program 18 half-cycles later, as power-on reset does, on both chips.
#[test]
fn res_pulse_restarts_like_power_on_reset() {
    let vcd = "$var wire 1 ! res $end\n$enddefinitions $end\n#40\n0!\n#56\n1!\n";
    for nl in [builtin_netlist(), ricoh_2a03()] {
        let mut cpu = Cpu6502::new(&nl).unwrap();
        // $C000: INC $10; JMP $C002
        cpu.load(0xc000, &[0xe6, 0x10, 0x4c, 0x02, 0xc0]);
        cpu.load(0xfffc, &[0x00, 0xc0]);
        let mut stim =
            Stimulus::parse_vcd(vcd, |n| InputPin::resolve(&nl, &cpu.pins, n)).unwrap();
        cpu.reset();
        stim.apply(&mut cpu);
        let mut starts = Vec::new();
        while cpu.half_cycles < 200 {
            if !cpu.clk0() && cpu.sync() && cpu.address_bus() == 0xc000 {
                starts.push(cpu.half_cycles);
            }
            cpu.half_step();
            stim.apply(&mut cpu);
        }
        assert!(stim.is_done());
        assert_eq!(starts, [0, 56 + 18], "{}: program start half-cycles", nl.chip);
        assert_eq!(cpu.memory[0x10], 2, "{}: INC ran once per start", nl.chip);
    }
}

#[test]
fn resolves_netlist_names() {
    // Rename the reset pad, as `Pins` allows.
    let text = rustic6502::BUILTIN_NETLIST.replace("\nn res ", "\nn reset ");
    let nl = Netlist::from_native(&text).unwrap();
    let pins = rustic6502::cpu::Pins::from_netlist(&nl).unwrap();
    assert_eq!(InputPin::resolve(&nl, &pins, "reset"), Some(InputPin::Res));
    assert_eq!(InputPin::resolve(&nl, &pins, "res"), Some(InputPin::Res));
    assert_eq!(InputPin::resolve(&nl, &pins, "irq"), Some(InputPin::Irq));
    assert_eq!(InputPin::resolve(&nl, &pins, "clk0"), None);
    assert_eq!(InputPin::resolve(&nl, &pins, "nope"), None);
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustic6502-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rustic6502"))
        .arg("run")
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

/// Tracing the input pins while playing a stimulus records every change at
/// the half-cycle the stimulus gave it, so the trace replays as the same
/// stimulus.
#[test]
fn cli_trace_of_inputs_matches_stimulus() {
    let dir = TempDir::new("stim-roundtrip");
    let stim = dir.write(
        "in.vcd",
        "$scope module tb $end
$var wire 1 R res $end
$var wire 1 I irq $end
$var wire 1 N nmi $end
$var wire 1 Y rdy $end
$var wire 1 S so $end
$upscope $end
$enddefinitions $end
#0
$dumpvars 1R 1I 1N 1Y 0S $end
#7 0I
#10 0N
#13 1N 1I
#20 0Y
#25 1Y 1S
#31 0S
#40 0R
#56 1R
",
    );
    let trace = dir.0.join("out.vcd");
    let (ok, _, err) = run(&[
        "--poke",
        "0000:4c0000", // JMP $0000, also the reset and NMI target
        "--cycles",
        "60",
        "--stimulus",
        stim.to_str().unwrap(),
        "--trace-node",
        "res,irq,nmi,rdy,so",
        "--trace-out",
        trace.to_str().unwrap(),
    ]);
    assert!(ok, "{err}");

    let after_0 = |text: &str| -> Vec<Change> {
        let s = Stimulus::parse_vcd(text, canonical).unwrap();
        s.changes().iter().filter(|c| c.half_cycle > 0).copied().collect()
    };
    let want = after_0(&std::fs::read_to_string(&stim).unwrap());
    let got = after_0(&std::fs::read_to_string(&trace).unwrap());
    assert_eq!(want.len(), 10);
    // A trace writes a time's changes in probe order, so compare as sets.
    let key = |c: &Change| (c.half_cycle, c.pin.name(), c.high);
    let mut want: Vec<_> = want.iter().map(key).collect();
    let mut got: Vec<_> = got.iter().map(key).collect();
    want.sort();
    got.sort();
    assert_eq!(got, want);
}

/// `--stop-on-trap` keeps running while the stimulus has changes left, so a
/// program idling in `JMP *` until an interrupt gets the interrupt.
#[test]
fn cli_stop_on_trap_waits_for_stimulus() {
    let dir = TempDir::new("stim-trap");
    let stim = dir.write(
        "nmi.vcd",
        "$var wire 1 ! nmi $end\n$enddefinitions $end\n#200 0!\n#210 1!\n",
    );
    let (ok, out, err) = run(&[
        // $0000: JMP $0000. $0200: INC $30; RTI. NMI vector $0200.
        "--poke",
        "0000:4c0000",
        "--poke",
        "0200:e63040",
        "--poke",
        "fffa:0002",
        "--stop-on-trap",
        "--expect-pc",
        "0000",
        "--dump",
        "0030:1",
        "--stimulus",
        stim.to_str().unwrap(),
    ]);
    assert!(ok, "{err}");
    assert_eq!(out, "0030: 01\n", "the NMI handler ran once");
}

#[test]
fn cli_reports_stimulus_errors() {
    let dir = TempDir::new("stim-error");
    let stim = dir.write("bad.vcd", "$var wire 1 ! sync $end\n$enddefinitions $end\n");
    let (ok, _, err) = run(&["--stimulus", stim.to_str().unwrap()]);
    assert!(!ok);
    assert!(
        err.contains("bad.vcd: line 1: 'sync' is not an input pin"),
        "{err}"
    );
}
