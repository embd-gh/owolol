use arrayvec::ArrayVec;
use data::{
    awg::AwgConfig,
    head::{
        Channel, ChannelCoupling, ChannelDisplay, DataHeader, MemoryDepth, SampleType,
        TriggerCoupling, TriggerEdge, TriggerSweep,
    },
    measurement::Measurements,
    units::{ProbeAttenuation, Time, Voltage},
};
use std::time::Duration;

pub mod capture;
pub mod consts;
pub mod data;
pub mod decode;
pub mod device;
pub mod export;
pub mod scaled_number;
pub mod scopefun;
pub mod sweep;

#[derive(Debug, Clone, Copy)]
pub enum OscilloscopeRunCommand {
    Command(OscilloscopeCommand),
    RunSetting(OscilloscopeRunSetting),
}

impl From<OscilloscopeCommand> for OscilloscopeRunCommand {
    fn from(cmd: OscilloscopeCommand) -> Self {
        Self::Command(cmd)
    }
}
impl From<OscilloscopeRunSetting> for OscilloscopeRunCommand {
    fn from(cmd: OscilloscopeRunSetting) -> Self {
        Self::RunSetting(cmd)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum OscilloscopeCommand {
    SetHorizontalOffset(f64),
    SetChannelDisplay(Channel, ChannelDisplay),
    SetChannelVOffset(Channel, f64),
    SetChannelVScale(Channel, Voltage),
    SetChannelCoupling(Channel, ChannelCoupling),
    SetChannelAttenuation(Channel, ProbeAttenuation),
    SetTimeScale(Time),
    SetTriggerSource(Channel),
    SetTriggerEdge(TriggerEdge),
    SetTriggerLevel(Voltage),
    SetTriggerSweep(TriggerSweep),
    SetTriggerCoupling(TriggerCoupling),
    SetAcquisitionMode(SampleType),
    SetAcquisitionDepth(MemoryDepth),
    Auto,
}

impl OscilloscopeCommand {
    /// What the command does to the settings. Used by simulated devices, and by the UI to show a
    /// change right away instead of when the oscilloscope reports it.
    pub fn apply_to(self, head: &mut DataHeader) {
        use OscilloscopeCommand::*;

        let trigger = &mut head.trigger.items;
        match self {
            SetHorizontalOffset(divs) => {
                head.time_base.h_offset = (divs * consts::GRID_DIV_SIZE).round() as i64
            }
            SetChannelDisplay(ch, display) => head.channels[ch as usize].display = display,
            SetChannelVOffset(ch, divs) => {
                head.channels[ch as usize].offset = (divs * consts::GRID_DIV_SIZE).round() as i64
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
}

#[derive(Debug, Clone, Copy)]
pub enum OscilloscopeRunSetting {
    SetMeasurementsEnabled(bool),
    ReadAwgConfig,
    SetAwgConfig(AwgConfig),
    /// Replaces a sweep that is running.
    StartSweep(sweep::SweepConfig),
    StopSweep,
    /// Run or stop the acquisition, like the Run/Stop key.
    SetRunning(bool),
    /// Read the multimeter value along with every waveform.
    SetDmmEnabled(bool),
    /// Read the whole memory of the oscilloscope, see [`capture`].
    Capture,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum OscilloscopeMessage {
    Data(OscilloscopeData),
    Awg(AwgConfig),
    Sweep(sweep::SweepEvent),
    /// the multimeter reading, in the unit of the mode the multimeter is in
    Dmm(f64),
    /// the memory of the oscilloscope, or why it could not be read
    Capture(Result<capture::Capture, String>),
}

#[derive(Debug, Default)]
pub struct OscilloscopeData {
    pub measurements: Option<[Measurements; 2]>,
    pub signal_data: SignalData,
    pub acquisition_duration: Duration,
}

#[derive(Debug, Default)]
pub struct SignalData {
    pub header: DataHeader,
    pub ch0_data: Option<ArrayVec<u8, 1024>>,
    pub ch1_data: Option<ArrayVec<u8, 1024>>,
}

#[derive(Debug, Default)]
pub struct InitialDeviceRunConfig {
    pub measurements_enabled: bool,
}
