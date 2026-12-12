use arrayvec::ArrayVec;
use egui::Context;
use owowon::{
    capture::Capture,
    consts::{GRID_DIV_SIZE, SAMPLES},
    data::{
        head::{ChannelDisplay, DataHeader, RunStatus},
        measurement::{
            self, Amplitude, Average, Measurements, PeakToPeak, PeakWidth, Period, RiseTime,
        },
        units::{SamplingRate, Time, Voltage},
    },
    device::{run_device_loop, Device, RunError},
    scaled_number::ScaledNumber,
    scopefun::{self, ScopeFun},
    sweep::{run_now, SimulatedPiezo, Sweep, SweepEvent},
    InitialDeviceRunConfig, OscilloscopeCommand, OscilloscopeData, OscilloscopeMessage,
    OscilloscopeRunCommand, OscilloscopeRunSetting, SignalData,
};
use std::{
    f64::consts::TAU,
    thread,
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc::{self, error::TryRecvError},
    task::LocalSet,
};

#[derive(Debug, Default)]
pub enum DeviceRunState {
    #[default]
    Stopped,
    Running(DeviceRun),
    Error(RunError),
}

impl DeviceRunState {
    pub fn is_running(&self) -> bool {
        matches!(self, DeviceRunState::Running(_))
    }

    pub fn update(&mut self) {
        match self {
            DeviceRunState::Stopped => {}
            DeviceRunState::Running(run) => {
                if !run.is_active() {
                    match run.join() {
                        None | Some(Ok(_)) => *self = DeviceRunState::Stopped,
                        Some(Err(e)) => *self = DeviceRunState::Error(e),
                    }
                }
            }
            DeviceRunState::Error(_) => {}
        }
    }

    pub fn stop(&mut self) {
        match self {
            DeviceRunState::Stopped => {}
            DeviceRunState::Running(run) => {
                // Dropping the run, including the channels, makes the other thread exit after the
                // frame it is in. Give it the time for that: an oscilloscope that is left with a
                // reply nobody reads locks up (seen on a HDS272S when the program was killed in
                // the middle of a frame). Don't wait longer though, or a device that stopped
                // answering would freeze the window until its timeout.
                let thread = run.data_thread.take();
                *self = DeviceRunState::Stopped;
                let give_up = Instant::now() + Duration::from_millis(1500);
                while thread.as_ref().is_some_and(|t| !t.is_finished()) && Instant::now() < give_up
                {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            DeviceRunState::Error(_) => {}
        }
    }
}

#[derive(Debug)]
pub struct DeviceRun {
    data_thread: Option<thread::JoinHandle<Result<(), RunError>>>,
    message_rx: mpsc::Receiver<OscilloscopeMessage>,
    command_tx: mpsc::UnboundedSender<OscilloscopeRunCommand>,
}

impl DeviceRun {
    pub fn new(device: Device, egui_ctx: &Context, initial_config: InitialDeviceRunConfig) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();

        let (message_tx, message_rx) = mpsc::channel(32);
        let (command_tx, command_rx) = mpsc::unbounded_channel();

        let egui_ctx = egui_ctx.clone();
        let data_thread = thread::Builder::new()
            .name("device-io".into())
            .spawn(move || {
                let local = LocalSet::new();

                let run = local.run_until(async move {
                    run_device_loop(device, message_tx, command_rx, initial_config, move || {
                        egui_ctx.request_repaint()
                    })
                    .await
                });

                rt.block_on(run)
            })
            .unwrap();

        let _ = command_tx.send(OscilloscopeRunCommand::RunSetting(
            owowon::OscilloscopeRunSetting::ReadAwgConfig,
        ));

        Self {
            data_thread: Some(data_thread),
            message_rx,
            command_tx,
        }
    }

    /// A ScopeFun in place of an Owon.
    pub fn scopefun(scope: ScopeFun, egui_ctx: &Context) -> Self {
        let (message_tx, message_rx) = mpsc::channel(32);
        let (command_tx, command_rx) = mpsc::unbounded_channel();

        let egui_ctx = egui_ctx.clone();
        let data_thread = thread::Builder::new()
            .name("scopefun-io".into())
            .spawn(move || {
                let repaint = move || egui_ctx.request_repaint();
                Ok(scopefun::run_loop(scope, message_tx, command_rx, repaint)?)
            })
            .unwrap();

        let _ = command_tx.send(OscilloscopeRunSetting::ReadAwgConfig.into());

        Self {
            data_thread: Some(data_thread),
            message_rx,
            command_tx,
        }
    }

    /// A simulated oscilloscope (1 kHz sine on CH1, 3 kHz square on CH2), to try the UI without a
    /// device. It follows the scale, offset and display settings, but does not trigger.
    pub fn demo(egui_ctx: &Context) -> Self {
        let (message_tx, message_rx) = mpsc::channel(32);
        let (command_tx, mut command_rx) = mpsc::unbounded_channel();

        let egui_ctx = egui_ctx.clone();
        let data_thread = thread::Builder::new()
            .name("demo".into())
            .spawn(move || {
                let mut head = DataHeader::default();
                head.time_base.scale = Time(500e-6);
                head.channels[0].scale = Voltage(0.05);
                head.channels[1].scale = Voltage(0.05);
                head.channels[1].offset = -50;
                head.run_status = RunStatus::Triggering;
                let mut measurements_enabled = false;
                let mut noise = 1u32;
                let mut sweep: Option<(Sweep, SimulatedPiezo)> = None;
                // while stopped, every frame starts from the same noise: the picture stands still
                let mut stopped_at: Option<u32> = None;
                let mut dmm_enabled = false;

                loop {
                    loop {
                        match command_rx.try_recv() {
                            Ok(OscilloscopeRunCommand::Command(cmd)) => cmd.apply_to(&mut head),
                            Ok(OscilloscopeRunCommand::RunSetting(setting)) => match setting {
                                OscilloscopeRunSetting::SetMeasurementsEnabled(enabled) => {
                                    measurements_enabled = enabled
                                }
                                OscilloscopeRunSetting::SetRunning(run) => {
                                    stopped_at = (!run).then_some(noise);
                                    head.run_status = if run {
                                        RunStatus::Triggering
                                    } else {
                                        RunStatus::Stopped
                                    };
                                }
                                OscilloscopeRunSetting::SetDmmEnabled(enabled) => {
                                    dmm_enabled = enabled
                                }
                                OscilloscopeRunSetting::Capture => {
                                    // as the oscilloscope does it: a tenth of the time base,
                                    // two samples per column
                                    let dt = head.time_base.scale.0 / 500.0;
                                    let capture =
                                        OscilloscopeMessage::Capture(Ok(demo_capture(dt)));
                                    let _ = message_tx.blocking_send(capture);
                                }
                                OscilloscopeRunSetting::StartSweep(config) => {
                                    let mut piezo = SimulatedPiezo::new(config.reference);
                                    let Ok(started) = run_now(Sweep::start(&mut piezo, config));
                                    sweep = Some((started, piezo));
                                }
                                OscilloscopeRunSetting::StopSweep if sweep.take().is_some() => {
                                    let finished = OscilloscopeMessage::Sweep(SweepEvent::Finished);
                                    let _ = message_tx.blocking_send(finished);
                                }
                                _ => {}
                            },
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => return Ok(()),
                        }
                    }

                    head.sample.sampling_rate =
                        SamplingRate(GRID_DIV_SIZE / head.time_base.scale.0);
                    if let Some(seed) = stopped_at {
                        noise = seed;
                    }
                    if dmm_enabled {
                        let reading = 3.3 + (noise % 7) as f64 * 1e-3;
                        let _ = message_tx.blocking_send(OscilloscopeMessage::Dmm(reading));
                    }
                    let mut random = || {
                        noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                        (noise >> 8) as f64 / (1 << 24) as f64
                    };
                    // during a sweep, the simulated piezo takes the place of the demo signals
                    let swept = sweep.as_mut().map(|(running, piezo)| {
                        let Ok(step) = run_now(running.step(piezo));
                        step
                    });
                    let signal_data = match swept {
                        Some(step) => {
                            let (event, signal) = match step {
                                Some((point, signal)) => (SweepEvent::Point(point), Some(signal)),
                                None => (SweepEvent::Finished, None),
                            };
                            if message_tx
                                .blocking_send(OscilloscopeMessage::Sweep(event))
                                .is_err()
                            {
                                return Ok(());
                            }
                            match signal {
                                Some(signal) => signal,
                                None => {
                                    sweep = None;
                                    continue;
                                }
                            }
                        }
                        None => SignalData {
                            ch0_data: demo_samples(&head, 0, &mut random),
                            ch1_data: demo_samples(&head, 1, &mut random),
                            header: head,
                        },
                    };

                    let data = OscilloscopeData {
                        measurements: measurements_enabled.then(|| {
                            [
                                demo_measurements(&DEMO_SIGNALS[0]),
                                demo_measurements(&DEMO_SIGNALS[1]),
                            ]
                        }),
                        signal_data,
                        acquisition_duration: Duration::ZERO,
                    };
                    if message_tx
                        .blocking_send(OscilloscopeMessage::Data(data))
                        .is_err()
                    {
                        return Ok(());
                    }
                    egui_ctx.request_repaint();
                    thread::sleep(Duration::from_millis(33));
                }
            })
            .unwrap();

        Self {
            data_thread: Some(data_thread),
            message_rx,
            command_tx,
        }
    }

    pub fn is_active(&self) -> bool {
        !self
            .data_thread
            .as_ref()
            .map(|t| t.is_finished())
            .unwrap_or(true)
    }

    pub fn join(&mut self) -> Option<Result<(), RunError>> {
        self.data_thread.take().map(|t| t.join().unwrap())
    }

    pub fn command_channel(&self) -> &mpsc::UnboundedSender<OscilloscopeRunCommand> {
        &self.command_tx
    }

    pub fn message_channel(&mut self) -> &mut mpsc::Receiver<OscilloscopeMessage> {
        &mut self.message_rx
    }
}

struct DemoSignal {
    frequency: f64,
    /// in volts, the signal swings symmetrically around 0 V by this much
    amplitude: f64,
    /// -1..=1 for a time given in periods
    shape: fn(f64) -> f64,
    /// 10% to 90%, in periods
    rise_time: f64,
}

const DEMO_SIGNALS: [DemoSignal; 2] = [
    DemoSignal {
        frequency: 1e3,
        amplitude: 1.0,
        shape: |periods| (TAU * periods).sin(),
        rise_time: 0.295,
    },
    DemoSignal {
        frequency: 3e3,
        amplitude: 0.5,
        shape: |periods| (TAU * periods).sin().signum(),
        rise_time: 0.0,
    },
];

/// The on-screen samples of a demo channel, `None` if it is not displayed.
/// `random` returns values in `0.0..1.0`.
fn demo_samples(
    head: &DataHeader,
    ch: usize,
    random: &mut impl FnMut() -> f64,
) -> Option<ArrayVec<u8, 1024>> {
    let info = head.channels[ch];
    let signal = &DEMO_SIGNALS[ch];
    let dt = head.time_base.scale.0 / GRID_DIV_SIZE;

    (info.display == ChannelDisplay::On).then(|| {
        (0..SAMPLES)
            .map(|i| {
                let mut t = (i as f64 - 149.0 + head.time_base.h_offset as f64) * dt;
                if signal.frequency * dt > 0.5 {
                    // Too slow to follow the signal. A device samples out of step with it and
                    // shows a noisy band; sampling exactly in step would draw a flat line.
                    t += random() * dt;
                }
                let volts = signal.amplitude * (signal.shape)(signal.frequency * t);
                let units = volts / info.scale_per_unit() + info.offset as f64 + random() - 0.5;
                units.round().clamp(-128.0, 127.0) as i8 as u8
            })
            .collect()
    })
}

/// What the device would measure on a demo signal.
fn demo_measurements(signal: &DemoSignal) -> Measurements {
    let value = |v| Some(ScaledNumber(v));
    Measurements {
        peak_to_peak: PeakToPeak(value(2.0 * signal.amplitude)),
        amplitude: Amplitude(value(2.0 * signal.amplitude)),
        average: Average(value(0.0)),
        frequency: measurement::Frequency(value(signal.frequency)),
        period: Period(value(1.0 / signal.frequency)),
        rise_time: RiseTime(value(signal.rise_time / signal.frequency)),
        peak_width: PeakWidth(value(0.5 / signal.frequency)),
    }
}

/// How long the UI keeps showing a setting it sent, however the oscilloscope reports it. Long enough
/// for the command to get there and take effect; after that the oscilloscope has the last word
/// (it may have refused the value).
const HOLD_SENT_SETTINGS: Duration = Duration::from_millis(1500);

/// Puts the settings the UI sent recently back on top of what the oscilloscope just reported, and
/// forgets the ones that are older than [`HOLD_SENT_SETTINGS`].
pub fn hold_sent_settings(
    head: &mut DataHeader,
    sent: &mut Vec<(Instant, OscilloscopeCommand)>,
    now: Instant,
) {
    sent.retain(|(at, _)| now.duration_since(*at) < HOLD_SENT_SETTINGS);
    for (_, cmd) in sent.iter() {
        cmd.apply_to(head);
    }
}

/// What a capture of the memory could hold: a serial message on CH1 and the answer on CH2, at
/// ten samples per bit.
pub fn demo_capture(seconds_per_sample: f64) -> Capture {
    let line = |text: &[u8], after: usize| {
        let mut volts = vec![3.3; after];
        for &byte in text {
            // start bit, eight bits from the lowest, stop bit
            let bits = [false]
                .into_iter()
                .chain((0..8).map(|k| byte >> k & 1 == 1))
                .chain([true]);
            for bit in bits {
                volts.extend([if bit { 3.3 } else { 0.0 }; 10]);
            }
        }
        volts.resize(8000, 3.3);
        volts
    };
    Capture {
        seconds_per_sample,
        start: -4000.0 * seconds_per_sample,
        channels: [line(b"Hello from owolol!\r\n", 3000), line(b"OK\r\n", 6000)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sent_setting_is_shown_until_the_oscilloscope_had_time_to_catch_up() {
        let reported = || {
            let mut head = DataHeader::default();
            head.time_base.scale = Time(1e-3);
            head
        };
        let start = Instant::now();
        // two quick knob steps
        let mut sent = vec![
            (start, OscilloscopeCommand::SetTimeScale(Time(500e-6))),
            (start, OscilloscopeCommand::SetTimeScale(Time(200e-6))),
        ];

        // the oscilloscope still reports the old value: the UI keeps showing the last one sent
        let mut head = reported();
        hold_sent_settings(&mut head, &mut sent, start + Duration::from_millis(300));
        assert_eq!(head.time_base.scale, Time(200e-6));

        // later, what the oscilloscope reports is shown again (here it refused the change)
        let mut head = reported();
        hold_sent_settings(&mut head, &mut sent, start + Duration::from_secs(2));
        assert_eq!(head.time_base.scale, Time(1e-3));
        assert!(sent.is_empty());
    }

    #[test]
    fn demo_signal_stays_visible_at_slow_time_bases() {
        let mut head = DataHeader::default();
        head.channels[0].scale = Voltage(0.05); // 0.5 V/div with the 10X probe

        // 50 ms/div is exactly 2 periods of the 1 kHz sine per sample
        for time_base in [500e-6, 20e-3, 50e-3, 1.0] {
            head.time_base.scale = Time(time_base);
            let mut seed = 0.0;
            let samples = demo_samples(&head, 0, &mut || {
                seed = (seed + 0.618) % 1.0;
                seed
            })
            .unwrap();
            let units = samples.iter().map(|&v| v as i8);
            let swing = units.clone().max().unwrap() - units.min().unwrap();
            // 2 V peak to peak is 100 units
            assert!(swing > 80, "{time_base} s/div: swing of {swing} units");
        }
    }
}
