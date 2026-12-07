//! Stress test for the firmware: polls like the GUI does, with or without setting changes and
//! pauses, to see what makes it lock up. Run without arguments for the usage.
use owowon::{
    consts::TIME_BASES,
    data::units::Time,
    device::{get_signal, Device},
};
use std::time::{Duration, Instant};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<u64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().unwrap())
        .collect();
    // mode 0: waveform and settings queries sent back to back, like the GUI; 1: one query at a
    // time, each answered before the next; 2: settings only, no waveform data
    let [changes, frames, before, after, mode, frame_pause] = args[..] else {
        panic!("usage: stress <changes> <frames between> <pause before ms> <pause after ms> <mode> <pause between frames ms>")
    };
    let mut big = [0u8; 2048];
    let mut buf = [0u8; 256];
    let device = Device::from_first_vid_pid_match().await.expect("open");
    let mut io = device.raw_io().expect("io");
    io.init().await.expect("init");

    if mode == 8 {
        // how settings and waveform line up after a change of the CH1 scale: for each frame the
        // reported scale and offset, and the range of the samples
        for scale in [
            "1.00V", "500mV", "200mV", "500mV", "1.00V", "2.00V", "5.00V", "2.00V", "1.00V",
        ] {
            io.send(format!(":CH1:SCALe {scale}").as_bytes())
                .await
                .expect("send");
            io.send(b":CH1:SCALe?").await.expect("send");
            io.recv(&mut buf).await.expect("recv");
            println!("set {scale}");
            for frame in 0..5 {
                let signal = get_signal(&mut io, true, false).await.expect("signal");
                let ch = signal.header.channels[0];
                let data = signal.ch0_data.unwrap();
                let (min, max) = data.iter().fold((127, -128), |(lo, hi), &v| {
                    ((v as i8).min(lo), (v as i8).max(hi))
                });
                println!(
                    "  frame {frame}: reports {:>7.3} V/div, offset {:>4}; samples {min:>4}..{max:<4} = {:>6.2} V high",
                    ch.scale.0 * ch.probe.0 as f64,
                    ch.offset,
                    (max as f64 - ch.offset as f64) * ch.scale_per_unit()
                );
                tokio::time::sleep(Duration::from_millis(frame_pause)).await;
            }
        }
        return;
    }

    if mode == 9 {
        // ask for the settings and leave without reading the answer
        io.raw_send_nowait(b":DATa:WAVe:SCReen:HEAD?")
            .await
            .expect("send");
        println!("sent a query, not reading the reply");
        return;
    }

    // up and down between 200 ns and 50 us, where the crash was seen
    let low = TIME_BASES.iter().position(|t| t.0 == 200e-9).unwrap();
    let high = TIME_BASES.iter().position(|t| t.0 == 50e-6).unwrap();
    let span = high - low;
    let start = Instant::now();
    let mut previous = Time(0.0);
    for i in 0..changes as usize {
        let step = i % (2 * span);
        let time = TIME_BASES[low + if step <= span { step } else { 2 * span - step }];
        let fail = |what: &str, e: &dyn std::fmt::Display| -> ! {
            println!(
                "LOCKED UP at change {} of {changes} ({previous} -> {time}) after {:.1} s, during {what}: {e}",
                i + 1,
                start.elapsed().as_secs_f32()
            );
            std::process::exit(2)
        };

        for frame in 0..frames {
            if frame_pause > 0 {
                tokio::time::sleep(Duration::from_millis(frame_pause)).await;
            }
            if (frame + 1) % 250 == 0 {
                println!(
                    "  {} frames ok, {:.1} s",
                    frame + 1,
                    start.elapsed().as_secs_f32()
                );
            }
            if mode == 0 || mode == 3 {
                // mode 3: both channels, with the library's own pause before the second one
                if let Err(e) = get_signal(&mut io, true, mode == 3).await {
                    fail("reading the waveform", &e);
                }
                continue;
            }
            let queries: &[&[u8]] = if mode == 1 {
                &[b":DATa:WAVe:SCReen:CH1?", b":DATa:WAVe:SCReen:HEAD?"]
            } else {
                &[b":DATa:WAVe:SCReen:HEAD?"]
            };
            for query in queries {
                let name = String::from_utf8_lossy(query).into_owned();
                if let Err(e) = io.raw_send_nowait(query).await {
                    fail(&format!("sending {name}"), &e);
                }
                if let Err(e) = io.recv(&mut big).await {
                    fail(&format!("reading the reply to {name}"), &e);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(before)).await;
        if let Err(e) = io
            .send(format!(":HORIzontal:SCALe {time:#}").as_bytes())
            .await
        {
            fail("sending the time base", &e);
        }
        // leave the oscilloscope alone while it applies the change
        tokio::time::sleep(Duration::from_millis(after)).await;
        if let Err(e) = io.send(b":HORIzontal:SCALe?").await {
            fail("sending the readback query", &e);
        }
        if let Err(e) = io.recv(&mut buf).await {
            fail("reading the readback", &e);
        }
        previous = time;
        if (i + 1) % 50 == 0 {
            println!(
                "  {} changes ok, {:.1} s",
                i + 1,
                start.elapsed().as_secs_f32()
            );
        }
    }
    let _ = io.send(b":HORIzontal:SCALe 500us").await;
    println!(
        "SURVIVED {changes} changes in {:.1} s",
        start.elapsed().as_secs_f32()
    );
}
