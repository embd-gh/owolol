use egui::Context;
use owowon::{
    consts::GRID_DIV_SIZE,
    data::{
        head::{ChannelDisplay, DataHeader, RunStatus},
        measurement::{
            self, Amplitude, Average, Measurements, PeakToPeak, PeakWidth, Period, RiseTime,
        },
        units::{SamplingRate, Time, Voltage},
    },
    device::{run_device_loop, Device, RunError},
    scaled_number::ScaledNumber,
    InitialDeviceRunConfig, OscilloscopeCommand, OscilloscopeData, OscilloscopeMessage,
    OscilloscopeRunCommand, OscilloscopeRunSetting, SignalData,
};
use std::{f64::consts::TAU, thread, time::Duration};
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
                let thread = run.data_thread.take().unwrap();
                // dropping the run, including the channels, causing the other thread to exit
                // eventually
                *self = DeviceRunState::Stopped;
                thread.join().unwrap().unwrap();
            }
            DeviceRunState::Error(_) => {}
        }
    }
}

#[derive(Debug)]
pub struct DeviceRun {
    data_thread: Option<thread::JoinHandle<Result<(), RunError>>>,
    message_rx: mpsc::Receiver<OscilloscopeMessage>,
    command_tx: mpsc::Sender<OscilloscopeRunCommand>,
}

impl DeviceRun {
    pub fn new(device: Device, egui_ctx: &Context, initial_config: InitialDeviceRunConfig) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();

        let (message_tx, message_rx) = mpsc::channel(32);
        let (command_tx, command_rx) = mpsc::channel(32);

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

        let _ = command_tx.blocking_send(OscilloscopeRunCommand::RunSetting(
            owowon::OscilloscopeRunSetting::ReadAwgConfig,
        ));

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
        let (command_tx, mut command_rx) = mpsc::channel(32);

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

                loop {
                    loop {
                        match command_rx.try_recv() {
                            Ok(OscilloscopeRunCommand::Command(cmd)) => demo_apply(&mut head, cmd),
                            Ok(OscilloscopeRunCommand::RunSetting(
                                OscilloscopeRunSetting::SetMeasurementsEnabled(enabled),
                            )) => measurements_enabled = enabled,
                            Ok(_) => {}
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => return Ok(()),
                        }
                    }

                    let dt = head.time_base.scale.0 / GRID_DIV_SIZE;
                    head.sample.sampling_rate = SamplingRate(1.0 / dt);
                    let mut signal = |ch: usize, volts_at: fn(f64) -> f64| {
                        let info = head.channels[ch];
                        (info.display == ChannelDisplay::On).then(|| {
                            (0..owowon::consts::SAMPLES)
                                .map(|i| {
                                    noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                                    let t =
                                        (i as f64 - 149.0 + head.time_base.h_offset as f64) * dt;
                                    let units = volts_at(t) / info.scale_per_unit()
                                        + info.offset as f64
                                        + (noise >> 16) as f64 / 65536.0
                                        - 0.5;
                                    units.round().clamp(-128.0, 127.0) as i8 as u8
                                })
                                .collect()
                        })
                    };
                    let signal_data = SignalData {
                        // keep in sync with the measurements below
                        ch0_data: signal(0, |t| (TAU * 1e3 * t).sin()),
                        ch1_data: signal(1, |t| (TAU * 3e3 * t).sin().signum() * 0.5),
                        header: head,
                    };

                    let data = OscilloscopeData {
                        measurements: measurements_enabled.then(|| {
                            [
                                // a sine takes 0.295 periods from 10% to 90%
                                demo_measurements(1.0, 1e3, 295e-6),
                                demo_measurements(0.5, 3e3, 0.0),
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

    pub fn command_channel(&self) -> &mpsc::Sender<OscilloscopeRunCommand> {
        &self.command_tx
    }

    pub fn message_channel(&mut self) -> &mut mpsc::Receiver<OscilloscopeMessage> {
        &mut self.message_rx
    }
}

/// What the device would measure on a symmetric demo signal.
fn demo_measurements(amplitude: f64, frequency: f64, rise_time: f64) -> Measurements {
    let value = |v| Some(ScaledNumber(v));
    Measurements {
        peak_to_peak: PeakToPeak(value(2.0 * amplitude)),
        amplitude: Amplitude(value(2.0 * amplitude)),
        average: Average(value(0.0)),
        frequency: measurement::Frequency(value(frequency)),
        period: Period(value(1.0 / frequency)),
        rise_time: RiseTime(value(rise_time)),
        peak_width: PeakWidth(value(0.5 / frequency)),
    }
}

fn demo_apply(head: &mut DataHeader, cmd: OscilloscopeCommand) {
    use OscilloscopeCommand::*;

    let trigger = &mut head.trigger.items;
    match cmd {
        SetHorizontalOffset(divs) => {
            head.time_base.h_offset = (divs * GRID_DIV_SIZE).round() as i64
        }
        SetChannelDisplay(ch, display) => head.channels[ch as usize].display = display,
        SetChannelVOffset(ch, divs) => {
            head.channels[ch as usize].offset = (divs * GRID_DIV_SIZE).round() as i64
        }
        SetChannelVScale(ch, attenuated) => {
            let info = &mut head.channels[ch as usize];
            info.scale = Voltage(attenuated.0 / info.probe.0 as f64);
        }
        SetChannelCoupling(ch, coupling) => head.channels[ch as usize].coupling = coupling,
        SetChannelAttenuation(ch, probe) => head.channels[ch as usize].probe = probe,
        SetTimeScale(time) => head.time_base.scale = time,
        SetTriggerSource(ch) => trigger.channel = ch,
        SetTriggerEdge(edge) => trigger.edge = edge,
        SetTriggerLevel(level) => trigger.level = level,
        SetTriggerSweep(sweep) => trigger.sweep = sweep,
        SetTriggerCoupling(coupling) => trigger.coupling = coupling,
        SetAcquisitionMode(mode) => head.sample.sample_type = mode,
        SetAcquisitionDepth(depth) => head.sample.depmem = depth,
        Auto => {}
    }
}
