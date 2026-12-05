use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, Subcommand};
use rustic6502::netlist::{Netlist, Visual6502Options, glob_match};
use rustic6502::{Cpu6502, InputPin, NodeTracer, Probe, Stimulus, TraceFormat};

#[derive(Parser)]
#[command(
    version,
    about = "Transistor-level 6502 simulator using the Visual6502 netlist"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a program on the simulated chip.
    Run(RunArgs),
    /// Convert Visual6502 JS data (segdefs.js, transdefs.js, nodenames.js)
    /// into the native netlist format.
    Convert {
        /// Directory containing the three .js files.
        dir: PathBuf,
        /// Output file (stdout if omitted).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Chip name recorded in the output.
        #[arg(long, default_value = "6502")]
        chip: String,
        /// Name of the power supply node.
        #[arg(long, default_value = "vcc")]
        vcc: String,
        /// Name of the ground node (default: vss, then gnd).
        #[arg(long)]
        vss: Option<String>,
        /// Keep transistors flagged as weak.
        #[arg(long)]
        keep_weak: bool,
        /// Clock input toggles per CPU half-cycle, for chips with an on-chip
        /// clock divider (12 for the NTSC 2A03).
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        clock_ratio: u32,
    },
    /// Print statistics about a netlist.
    Info {
        /// Netlist to load: a built-in name (see `rustic6502 netlists`), a
        /// native .netlist file or a Visual6502 data directory. A path that
        /// exists wins over a built-in name. Defaults to the built-in 6502.
        #[arg(long)]
        netlist: Option<String>,
    },
    /// List the named nodes of a netlist, one `name node` pair per line.
    Nodes {
        /// Netlist to load: a built-in name (see `rustic6502 netlists`), a
        /// native .netlist file or a Visual6502 data directory. A path that
        /// exists wins over a built-in name. Defaults to the built-in 6502.
        #[arg(long)]
        netlist: Option<String>,
        /// Group by node instead: `node name1 name2 ...` per line, in node
        /// order.
        #[arg(long)]
        by_node: bool,
        /// Only list names matching these patterns (`*` and `?` wildcards).
        patterns: Vec<String>,
    },
    /// List the netlists built into the binary, which `--netlist` accepts
    /// by name.
    Netlists,
}

#[derive(clap::Args)]
struct RunArgs {
    /// Netlist to simulate: a built-in name (see `rustic6502 netlists`), a
    /// native .netlist file or a Visual6502 data directory. A path that
    /// exists wins over a built-in name. Defaults to the built-in 6502.
    #[arg(long)]
    netlist: Option<String>,
    /// Clock input toggles per CPU half-cycle, overriding the netlist's
    /// `clock-ratio` (12 for the NTSC 2A03).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    clock_ratio: Option<u32>,
    /// Load a binary file into memory: ADDR:FILE (ADDR in hex).
    #[arg(long, value_name = "ADDR:FILE")]
    load: Vec<String>,
    /// Write bytes into memory: ADDR:HEXBYTES, e.g. 0000:a9ff8d0010.
    #[arg(long, value_name = "ADDR:BYTES")]
    poke: Vec<String>,
    /// Set the reset vector ($FFFC) to this address (hex).
    #[arg(long, value_parser = parse_hex16)]
    reset_vector: Option<u16>,
    /// Maximum number of clock cycles to run.
    #[arg(long, default_value_t = 1_000_000)]
    cycles: u64,
    /// Print the chip status every half-cycle.
    #[arg(long)]
    trace: bool,
    /// Print the chip status at every opcode fetch.
    #[arg(long)]
    trace_instructions: bool,
    /// Record these nodes every half-cycle: names, wildcard patterns (`ab*`,
    /// `*` for every named node) or node numbers; repeat or comma-separate.
    /// Use `rustic6502 nodes` to list the names.
    #[arg(long, value_name = "NODES")]
    trace_node: Vec<String>,
    /// File to write the node trace to (stdout if omitted).
    #[arg(long, value_name = "FILE", requires = "trace_node")]
    trace_out: Option<PathBuf>,
    /// Node trace format: `vcd` (Value Change Dump) or `table`.
    #[arg(long, default_value = "vcd", requires = "trace_node")]
    trace_format: TraceFormat,
    /// Drive the input pins (res, irq, nmi, rdy, so) from a Value Change
    /// Dump, with the same timing as the --trace-node VCD: times are
    /// half-cycles after reset and values are pin levels, so 0 asserts /RES,
    /// /IRQ and /NMI. A change at time T is made once half-cycle T has
    /// settled, before it is traced.
    #[arg(long, value_name = "FILE")]
    stimulus: Option<PathBuf>,
    /// Stop when an opcode is fetched from this address (hex).
    #[arg(long, value_parser = parse_hex16)]
    stop_pc: Vec<u16>,
    /// Stop when the program jumps or branches to itself. While a --stimulus
    /// still has changes to make, such a loop may be waiting for one (an
    /// interrupt, say), so it only counts once they are all made.
    #[arg(long)]
    stop_on_trap: bool,
    /// Bytes written to this address (hex) are printed to stdout.
    #[arg(long, value_parser = parse_hex16)]
    putc: Option<u16>,
    /// Hex-dump memory at exit: ADDR:LEN (both hex).
    #[arg(long, value_name = "ADDR:LEN")]
    dump: Vec<String>,
    /// Print a status line to stderr every N cycles.
    #[arg(long, value_name = "N")]
    progress: Option<u64>,
    /// Exit with status 1 unless the run stopped at this PC (hex).
    #[arg(long, value_parser = parse_hex16)]
    expect_pc: Option<u16>,
}

fn parse_hex16(s: &str) -> Result<u16, String> {
    let s = s.trim_start_matches("0x").trim_start_matches('$');
    u16::from_str_radix(s, 16).map_err(|e| format!("bad hex address '{s}': {e}"))
}

fn split_addr(s: &str) -> Result<(u16, &str), String> {
    let (a, rest) = s
        .split_once(':')
        .ok_or_else(|| format!("expected ADDR:..., got '{s}'"))?;
    Ok((parse_hex16(a)?, rest))
}

/// Load `--netlist`: a path if one exists, else a built-in by name, else the
/// default built-in when the option is absent.
fn load_netlist(arg: Option<&str>) -> Result<Netlist, String> {
    let Some(arg) = arg else {
        return Ok(rustic6502::builtin_netlist());
    };
    if Path::new(arg).exists() {
        return Netlist::load(arg).map_err(|e| e.to_string());
    }
    match rustic6502::find_builtin_netlist(arg) {
        Some(b) => Ok(b.parse()),
        None => {
            let names: Vec<&str> = rustic6502::BUILTIN_NETLISTS
                .iter()
                .map(|b| b.name)
                .collect();
            Err(format!(
                "{arg}: no such file or directory, and no built-in netlist by that name \
                 (built-in: {})",
                names.join(", ")
            ))
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let res = match cli.cmd {
        Cmd::Run(args) => run(args),
        Cmd::Convert {
            dir,
            output,
            chip,
            vcc,
            vss,
            keep_weak,
            clock_ratio,
        } => (|| {
            let opts = Visual6502Options {
                chip,
                vcc_name: vcc,
                vss_name: vss,
                ignore_weak: !keep_weak,
                clock_ratio,
            };
            let nl = Netlist::from_visual6502_dir(&dir, &opts).map_err(|e| e.to_string())?;
            let text = nl.to_native();
            match output {
                Some(o) => std::fs::write(&o, text).map_err(|e| format!("{}: {e}", o.display()))?,
                None => print!("{text}"),
            }
            eprintln!(
                "{} nodes, {} transistors, {} names",
                nl.node_count,
                nl.transistors.len(),
                nl.names.len()
            );
            Ok(true)
        })(),
        Cmd::Info { netlist } => load_netlist(netlist.as_deref()).map(|nl| {
            println!("chip:        {}", nl.chip);
            println!("nodes:       {}", nl.node_count);
            println!("transistors: {}", nl.transistors.len());
            println!("pull-ups:    {}", nl.pullup.iter().filter(|&&p| p).count());
            println!("names:       {}", nl.names.len());
            println!("vcc/vss:     {}/{}", nl.vcc, nl.vss);
            println!("clock ratio: {}", nl.clock_ratio);
            match rustic6502::cpu::Pins::from_netlist(&nl) {
                Ok(p) => println!(
                    "6502 pads:   ok (registers {})",
                    if p.regs.is_some() { "found" } else { "missing" }
                ),
                Err(e) => println!("6502 pads:   {e}"),
            }
            true
        }),
        Cmd::Nodes {
            netlist,
            by_node,
            patterns,
        } => load_netlist(netlist.as_deref()).map(|nl| {
            let mut out = std::io::BufWriter::new(std::io::stdout().lock());
            let keep =
                |name: &str| patterns.is_empty() || patterns.iter().any(|p| glob_match(p, name));
            if by_node {
                for (node, names) in nl.names_by_node() {
                    let names: Vec<&str> = names.into_iter().filter(|n| keep(n)).collect();
                    if !names.is_empty() {
                        let _ = writeln!(out, "{node} {}", names.join(" "));
                    }
                }
            } else {
                for (name, node) in &nl.names {
                    if keep(name) {
                        let _ = writeln!(out, "{name} {node}");
                    }
                }
            }
            true
        }),
        Cmd::Netlists => {
            let builtins = rustic6502::BUILTIN_NETLISTS;
            let width = builtins.iter().map(|b| b.name.len()).max().unwrap_or(0);
            for (i, b) in builtins.iter().enumerate() {
                let default = if i == 0 { " (default)" } else { "" };
                println!("{:width$}  {}{default}", b.name, b.description);
            }
            Ok(true)
        }
    };
    match res {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(args: RunArgs) -> Result<bool, String> {
    let nl = load_netlist(args.netlist.as_deref())?;
    let mut cpu = Cpu6502::new(&nl)?;
    if let Some(r) = args.clock_ratio {
        cpu.clock_ratio = r;
    }
    for l in &args.load {
        let (addr, file) = split_addr(l)?;
        let data = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
        cpu.load(addr, &data);
    }
    for p in &args.poke {
        let (addr, hex) = split_addr(p)?;
        let hex: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
        if !hex.len().is_multiple_of(2) {
            return Err(format!("odd number of hex digits in '{p}'"));
        }
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|e| format!("'{p}': {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        cpu.load(addr, &bytes);
    }
    if let Some(v) = args.reset_vector {
        cpu.load(0xfffc, &v.to_le_bytes());
    }
    if let Some(port) = args.putc {
        cpu.on_write = Some(Box::new(move |a, d| {
            if a == port {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&[d]);
                let _ = out.flush();
            }
        }));
    }

    let mut tracer = if args.trace_node.is_empty() {
        None
    } else {
        if args.trace_out.is_none()
            && (args.trace
                || args.trace_instructions
                || args.putc.is_some()
                || !args.dump.is_empty())
        {
            return Err(
                "--trace-node writes to stdout, which --trace, --trace-instructions, \
                        --putc and --dump also use; pass --trace-out FILE"
                    .into(),
            );
        }
        let probes = Probe::resolve(&nl, &args.trace_node)?;
        let out: Box<dyn std::io::Write> = match &args.trace_out {
            Some(path) => Box::new(std::io::BufWriter::new(
                std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?,
            )),
            None => Box::new(std::io::BufWriter::new(std::io::stdout())),
        };
        let t = NodeTracer::new(out, args.trace_format, probes, &nl.chip)
            .map_err(|e| format!("node trace: {e}"))?;
        Some(t)
    };
    let trace_err = |e: std::io::Error| format!("node trace: {e}");

    let mut stimulus = match &args.stimulus {
        None => None,
        Some(path) => {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let s = Stimulus::parse_vcd(&text, |name| InputPin::resolve(&nl, &cpu.pins, name))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Some(s)
        }
    };

    cpu.reset();
    if let Some(s) = stimulus.as_mut() {
        s.apply(&mut cpu);
    }
    if let Some(t) = tracer.as_mut() {
        t.sample(&cpu.sim, cpu.half_cycles).map_err(trace_err)?;
    }
    let start = Instant::now();
    let mut last_fetch: Option<(u16, u64)> = None;
    let mut stopped_at = None;
    let max_half = args.cycles.saturating_mul(2);
    while cpu.half_cycles < max_half {
        cpu.half_step();
        if let Some(s) = stimulus.as_mut() {
            s.apply(&mut cpu);
        }
        if let Some(t) = tracer.as_mut() {
            t.sample(&cpu.sim, cpu.half_cycles).map_err(trace_err)?;
        }
        if let Some(every) = args.progress
            && every > 0
            && cpu.half_cycles % (every * 2) == 0
        {
            let secs = start.elapsed().as_secs_f64();
            eprintln!(
                "[{:>8.1}s] {} cycles, {:.1} kHz, PC ${:04X}",
                secs,
                cpu.half_cycles / 2,
                cpu.half_cycles as f64 / 2.0 / secs / 1000.0,
                cpu.pc()
            );
        }
        if args.trace {
            println!("{}", cpu.status());
        }
        // An opcode fetch: SYNC high while the address is valid in phi2.
        if cpu.clk0() && cpu.sync() {
            let pc = cpu.address_bus();
            if args.trace_instructions && !args.trace {
                println!("{}", cpu.status());
            }
            if args.stop_pc.contains(&pc) {
                stopped_at = Some(pc);
                break;
            }
            if args.stop_on_trap {
                // A JMP-to-self or branch-to-self fetches the same opcode
                // again within a few cycles with nothing else happening.
                if let Some((prev, at)) = last_fetch
                    && prev == pc
                    && cpu.half_cycles - at <= 8
                    && stimulus.as_ref().is_none_or(Stimulus::is_done)
                {
                    stopped_at = Some(pc);
                    break;
                }
            }
            last_fetch = Some((pc, cpu.half_cycles));
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    if let Some(t) = tracer {
        t.finish().map_err(trace_err)?;
    }
    let cycles = cpu.half_cycles / 2;
    eprintln!();
    match stopped_at {
        Some(pc) => eprintln!("stopped at PC ${pc:04X} after {cycles} cycles"),
        None => eprintln!("cycle limit reached after {cycles} cycles"),
    }
    eprintln!("{}", cpu.status());
    eprintln!(
        "{:.2}s, {:.1} kHz{}",
        elapsed,
        cycles as f64 / elapsed.max(1e-9) / 1000.0,
        if cpu.sim.unstable_events > 0 {
            format!(", {} unstable recalcs", cpu.sim.unstable_events)
        } else {
            String::new()
        }
    );
    for d in &args.dump {
        let (addr, len) = split_addr(d)?;
        let len = usize::from_str_radix(len, 16).map_err(|e| format!("'{d}': {e}"))?;
        for row in (0..len).step_by(16) {
            let a = addr as usize + row;
            let bytes: Vec<String> = (a..(a + 16).min(addr as usize + len))
                .map(|i| format!("{:02x}", cpu.memory[i & 0xffff]))
                .collect();
            println!("{:04x}: {}", a & 0xffff, bytes.join(" "));
        }
    }
    Ok(match args.expect_pc {
        Some(want) => stopped_at == Some(want),
        None => true,
    })
}
