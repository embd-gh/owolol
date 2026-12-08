use owowon::{
    data::head::Channel,
    device::{get_signal, Device, Io},
    export::csv,
    scaled_number::ScaledNumber,
    sweep::{Sweep, SweepConfig},
};
use std::time::Instant;

const USAGE: &str = "\
Usage:
  owolol-cli              read SCPI commands from standard input, one per line
  owolol-cli COMMAND...   send SCPI commands, print the replies of queries (ending in ?)
  owolol-cli csv          print the on-screen waveform as CSV (time_s, ch1_v, ch2_v)
  owolol-cli capture      the same for the whole memory of the oscilloscope (about 8000
                          samples per channel; stops it for some seconds to read them)
  owolol-cli sweep START STOP POINTS [OPTION...]
                                 drive a piezo with the generator at POINTS frequencies from START
                                 to STOP and print gain and phase of the response as CSV

Options of sweep (the reference channel is on the generator's signal, the other is the response):
  amplitude=VOLTS   amplitude of the sine (default 1)
  settle=SECONDS    wait after each change of frequency (default 0.1)
  reference=ch2     the channel on the generator's signal (default ch1)
  resistor=OHMS     series resistor between generator and piezo: adds the impedance columns
  log               logarithmic spacing of the frequencies

Examples:
  owolol-cli '*IDN?'
  owolol-cli ':HORIzontal:SCALe 1ms' ':CH1:SCALe?'
  owolol-cli csv > capture.csv
  owolol-cli sweep 30k 50k 201 resistor=1k > piezo.csv";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = run().await {
        // `Display`, which has the readable messages (returning the error would print `Debug`)
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }

    // settings are checked before touching the device
    let sweep_request = match args.split_first() {
        Some((command, rest)) if command == "sweep" => Some(sweep_settings(rest)?),
        _ => None,
    };

    let device = Device::from_first_vid_pid_match().await?;
    let mut io = device.raw_io()?;
    io.init().await?;

    if let Some((config, resistor)) = sweep_request {
        let mut points = Vec::new();
        let mut running = Sweep::start(&mut io, config).await?;
        // put the generator output back even if a measurement fails
        let outcome = async {
            while let Some((point, _)) = running.step(&mut io).await? {
                let (done, total) = running.progress();
                eprintln!(
                    "{done}/{total}  {}Hz  {:.2} dB  {:.1}°{}",
                    ScaledNumber(point.frequency),
                    point.gain_db(),
                    point.phase_deg(),
                    if point.uncertain { "  (uncertain)" } else { "" }
                );
                points.push(point);
            }
            Ok::<(), owowon::device::RunError>(())
        }
        .await;
        running.finish(&mut io).await?;
        print!("{}", owowon::sweep::csv(&points, resistor));
        for line in sweep_summary(&points, resistor) {
            eprintln!("{line}");
        }
        outcome?;
    } else if args == ["csv"] {
        // read the settings first: like the GUI, only ask for the channels that are displayed
        let head = get_signal(&mut io, false, false).await?.header;
        let shown = |ch: usize| head.channels[ch].display.into();
        let signal = get_signal(&mut io, shown(0), shown(1)).await?;
        print!(
            "{}",
            csv(
                &signal.header,
                signal.ch0_data.as_deref().unwrap_or(&[]),
                signal.ch1_data.as_deref().unwrap_or(&[]),
            )
        );
    } else if args == ["capture"] {
        match owowon::device::capture(&mut io).await? {
            Ok(capture) => print!("{}", capture.csv()),
            Err(reason) => return Err(reason.into()),
        }
    } else if args.is_empty() {
        interactive(&mut io).await?;
    } else {
        let mut buf = [0u8; 10240];
        for command in &args {
            io.send(command.as_bytes()).await?;
            if command.ends_with('?') {
                let reply = io.recv(&mut buf).await?;
                println!("{}", String::from_utf8_lossy(reply).trim_end());
            }
        }
    }

    Ok(())
}

/// Shows replies as hex dumps with timing, for poking at the protocol.
async fn interactive(io: &mut Io) -> Result<(), Box<dyn std::error::Error>> {
    let mut buf = [0u8; 10240];

    for line in std::io::stdin().lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }

        let time = Instant::now();

        io.raw_send_nowait(line.as_bytes()).await?;

        if line.ends_with('?') {
            let msg = io.recv(&mut buf).await?;

            println!("{}", pretty_hex::pretty_hex(&msg));
        }

        println!("{} ms", time.elapsed().as_millis());
    }

    Ok(())
}

/// The key figures of a sweep, for the terminal.
fn sweep_summary(points: &[owowon::sweep::SweepPoint], resistor: Option<f64>) -> Vec<String> {
    use owowon::sweep::{equivalent_circuit, impedance_summary, resonance};

    let mut lines = Vec::new();
    match resistor {
        Some(resistor) => {
            if let Some(found) = impedance_summary(points, resistor) {
                lines.push(format!(
                    "resonance {}Hz ({}ohm), anti-resonance {}Hz ({}ohm){}",
                    ScaledNumber(found.resonance.0),
                    ScaledNumber(found.resonance.1),
                    ScaledNumber(found.antiresonance.0),
                    ScaledNumber(found.antiresonance.1),
                    found
                        .coupling
                        .map_or(String::new(), |k| format!(", coupling k = {k:.3}"))
                ));
            }
            if let Some(circuit) = equivalent_circuit(points, resistor) {
                lines.push(format!(
                    "equivalent circuit: C0 = {}F parallel to R1 = {}ohm, L1 = {}H, C1 = {}F in series; Q = {:.0}",
                    ScaledNumber(circuit.c0),
                    ScaledNumber(circuit.r1),
                    ScaledNumber(circuit.l1),
                    ScaledNumber(circuit.c1),
                    circuit.q
                ));
            }
        }
        None => {
            if let Some(found) = resonance(points) {
                lines.push(format!(
                    "peak {}Hz at {:.1} dB{}",
                    ScaledNumber(found.frequency),
                    found.gain_db,
                    found.q.map_or(String::new(), |q| format!(", Q = {q:.1}"))
                ));
            }
        }
    }
    lines
}

/// The settings of `sweep START STOP POINTS [OPTION...]`, and the series resistor if one was given.
fn sweep_settings(args: &[String]) -> Result<(SweepConfig, Option<f64>), String> {
    // "30k", "30kHz", "1.5"
    let number = |text: &str, what: &str| {
        text.trim_end_matches(|c: char| c.is_alphabetic() && !"pnumkKMG".contains(c))
            .trim_end_matches("H") // of "Hz", where the z is already gone
            .parse::<ScaledNumber>()
            .map(|n| n.0)
            .map_err(|_| format!("{what} \"{text}\" is not a number\n\n{USAGE}"))
    };
    let [start, stop, points, options @ ..] = args else {
        return Err(format!("sweep needs START STOP POINTS\n\n{USAGE}"));
    };
    let mut config = SweepConfig {
        start: number(start, "START")?,
        stop: number(stop, "STOP")?,
        points: points
            .parse()
            .map_err(|_| format!("POINTS \"{points}\" is not a whole number\n\n{USAGE}"))?,
        logarithmic: false,
        amplitude: 1.0,
        settle: std::time::Duration::from_millis(100),
        reference: Channel::Ch1,
    };
    let mut resistor = None;
    for option in options {
        match option.split_once('=') {
            None if option == "log" => config.logarithmic = true,
            Some(("amplitude", value)) => config.amplitude = number(value, "amplitude")?,
            Some(("settle", value)) => {
                let seconds = number(value, "settle")?;
                if !(0.0..=60.0).contains(&seconds) {
                    return Err("settle must be between 0 and 60 seconds".into());
                }
                config.settle = std::time::Duration::from_secs_f64(seconds);
            }
            Some(("reference", "ch1" | "CH1")) => config.reference = Channel::Ch1,
            Some(("reference", "ch2" | "CH2")) => config.reference = Channel::Ch2,
            Some(("resistor", value)) => {
                let ohms = number(value, "resistor")?;
                if ohms <= 0.0 {
                    return Err("resistor must be above 0 ohms".into());
                }
                resistor = Some(ohms);
            }
            _ => return Err(format!("unknown option \"{option}\"\n\n{USAGE}")),
        }
    }
    config.frequencies()?;
    Ok((config, resistor))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn sweep_settings_from_the_command_line() {
        let (config, resistor) = sweep_settings(&args("30k 50kHz 201")).unwrap();
        assert_eq!(
            (config.start, config.stop, config.points),
            (30e3, 50e3, 201)
        );
        assert_eq!((config.amplitude, config.reference), (1.0, Channel::Ch1));
        assert!(!config.logarithmic && resistor.is_none());

        let (config, resistor) = sweep_settings(&args(
            "1k 1M 50 log amplitude=2.5V settle=0.25 reference=ch2 resistor=1k",
        ))
        .unwrap();
        assert_eq!((config.start, config.stop, config.points), (1e3, 1e6, 50));
        assert!(config.logarithmic);
        assert_eq!(config.amplitude, 2.5);
        assert_eq!(config.settle, std::time::Duration::from_millis(250));
        assert_eq!(config.reference, Channel::Ch2);
        assert_eq!(resistor, Some(1000.0));

        assert!(sweep_settings(&args("30k 50k"))
            .unwrap_err()
            .contains("START STOP POINTS"));
        assert!(sweep_settings(&args("50k 30k 10"))
            .unwrap_err()
            .contains("stop frequency"));
        assert!(sweep_settings(&args("30k 50k 10 speed=9"))
            .unwrap_err()
            .contains("unknown option"));
        assert!(sweep_settings(&args("fast 50k 10"))
            .unwrap_err()
            .contains("not a number"));
    }
}
