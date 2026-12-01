use owowon::{
    device::{get_signal, Device, Io},
    export::csv,
};
use std::time::Instant;

const USAGE: &str = "\
Usage:
  owowon-tinker-cli              read SCPI commands from standard input, one per line
  owowon-tinker-cli COMMAND...   send SCPI commands, print the replies of queries (ending in ?)
  owowon-tinker-cli csv          print the on-screen waveform as CSV (time_s, ch1_v, ch2_v)

Examples:
  owowon-tinker-cli '*IDN?'
  owowon-tinker-cli ':HORIzontal:SCALe 1ms' ':CH1:SCALe?'
  owowon-tinker-cli csv > capture.csv";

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

    let device = Device::from_first_vid_pid_match().await?;
    let mut io = device.raw_io()?;
    io.init().await?;

    if args == ["csv"] {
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
