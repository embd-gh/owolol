// SPDX-License-Identifier: GPL-3.0-or-later
//
// The protocol in this file (USB requests, the layout of the settings block and of a frame, the
// gain words of the ranges) was taken from the ScopeFun software, which is under the GPL version 3:
// https://gitlab.com/scopefun/scopefun-software (source/api/scopefunapi.c, core/purec/pureusb.c).

//! A ScopeFun (<https://www.scopefun.com>), the open source USB oscilloscope with two analog
//! channels and a waveform generator, as a device of this program.
//!
//! The rest of the program is written around what an Owon HDS sends: its settings
//! ([`DataHeader`]) and 300 screen columns per channel with 25 units to a grid division. This
//! module makes a ScopeFun look like that: it keeps such settings, turns them into the block of
//! 64 words the ScopeFun takes, and brings the 10 bit samples of a frame down to those columns.
//! So the waveform view, the generator panel, the sweeps and their scripts work as they are.
//!
//! Not done:
//! - Tried on one ScopeFun, on a USB 2 port. On a USB 3 hub it left the bus when its FPGA
//!   started, which was not looked into further.
//! - The calibration in the EEPROM is not read. The gains are the nominal ones: within 1.5% on
//!   that ScopeFun up to 1 kHz. From 200 mV per division up it read 16% too much at 100 kHz
//!   (and the same on every one of those ranges), which is not corrected. Where 0 V is, is
//!   measured with the inputs switched to ground.
//! - The vertical position only moves the picture; the range of the converter stays around 0 V.
//! - An FX3 without firmware (a board whose EEPROM is empty) is recognised but not loaded.
//! - The digital channels, the second generator output and the 500 MS/s of one channel alone.

use crate::{
    capture::Capture,
    consts::{GRID_DIV_SIZE, SAMPLES},
    data::{
        awg::{AwgConfig, AwgMode},
        head::{Channel, ChannelCoupling, DataHeader, RunStatus, TriggerEdge, TriggerSweep},
        units::{Frequency, ProbeAttenuation, SamplingRate, Time, Voltage},
    },
    device::device_id,
    export::WEIRD_OFFSET,
    sweep::{run_now, GeneratorSetting, Sweep, SweepDevice, SweepEvent},
    OscilloscopeCommand, OscilloscopeData, OscilloscopeMessage, OscilloscopeRunCommand,
    OscilloscopeRunSetting, SignalData,
};
use arrayvec::ArrayVec;
use nusb::{
    transfer::{
        Buffer, Bulk, ControlIn, ControlOut, ControlType, In, Out, Recipient, TransferError,
    },
    DeviceInfo, Endpoint, Interface, MaybeFuture,
};
use snafu::{ensure, OptionExt, ResultExt, Snafu};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{self, error::TryRecvError};

/// With the firmware of the ScopeFun on the FX3 (from the EEPROM of the board).
const ID: (u16, u16) = (0x1d50, 0x6104);
/// The FX3 as Cypress ships it: no firmware.
const BOOTLOADER_ID: (u16, u16) = (0x04b4, 0x00f3);
const NAME: &str = "ScopeFun";
const NAME_WITHOUT_FIRMWARE: &str = "ScopeFun without firmware";

const EP_SETTINGS: u8 = 0x02;
const EP_FRAMES: u8 = 0x86;
const REQUEST_FIRMWARE_ID: u8 = 0xb0;
const REQUEST_FPGA_STATUS: u8 = 0xb1;
const REQUEST_FPGA_LOAD: u8 = 0xb2;
const REQUEST_RESET: u8 = 0xee;

/// A frame starts with this many bytes, and its samples fill a multiple of it.
const PACKET: usize = 1024;
const MAGIC: [u8; 4] = [0xdd; 4];
/// where a frame repeats the settings it was taken with
const BLOCK_AT: usize = 256;
const WORDS: usize = 64;
/// How many frames with other settings are skipped after a change, before one is taken as it is:
/// frames from before the change are still on their way (the ScopeFun software reads four).
const STALE_FRAMES: u8 = 4;
/// How many frames from before a change of settings there can be: four that were kept, one
/// that was ready and one that was being taken.
const OLD_FRAMES: u8 = 6;
/// Samples of [`ScopeFun::capture`], as many as the memory of an Owon HDS holds.
const CAPTURE_SAMPLES: u32 = 8000;

/// The words of the settings block that are used here, see `SHardware` in scopefunapi.h.
mod word {
    pub const GAIN: usize = 2; // CH1, then CH2
    pub const ANALOG_SWITCH: usize = 6;
    pub const TRIGGER_MODE: usize = 7;
    pub const TRIGGER_SOURCE: usize = 8;
    pub const TRIGGER_SLOPE: usize = 9;
    pub const TRIGGER_LEVEL: usize = 10;
    pub const TRIGGER_HYSTERESIS: usize = 11;
    pub const X_RANGE: usize = 13;
    pub const SAMPLES: usize = 16; // high word, then low
    pub const GENERATOR: usize = 18; // type, voltage, offset, delta high, delta low, duty
    pub const GENERATOR_2: usize = 24;
    pub const DIGITAL_DIRECTION: usize = 48;
    pub const PRE_TRIGGER: usize = 54; // high word, then low
}

/// Volts per division, the gain word and whether the attenuator is in. A range is 10 divisions
/// for the 1024 steps of the converter. The gains are the reference values of the ScopeFun
/// software; a calibrated board has its own, a few percent away.
const RANGES: [(f64, u16, bool); 8] = [
    (0.01, 2575, true),
    (0.02, 2225, true),
    (0.05, 1765, true),
    (0.1, 1410, true),
    (0.2, 2580, false),
    (0.5, 2120, false),
    (1.0, 1771, false),
    (2.0, 1416, false),
];
const COUNTS_PER_DIVISION: f64 = 1024.0 / 10.0;
const UNITS_PER_COUNT: f64 = GRID_DIV_SIZE / COUNTS_PER_DIVISION;
/// the lowest and highest value of the converter
const COUNT_RANGE: (i16, i16) = (-512, 511);

/// Hz. The frequency word is a phase step of 15.17 bits per sample of the generator.
const GENERATOR_RATE: f64 = 200e6;
/// One step is 1 mV of the amplitude from zero to peak (measured: 2.01 V from peak to peak for
/// 1000 steps).
const GENERATOR_VOLTS_PER_STEP: f64 = 0.001;
const GENERATOR_ON: u16 = 1 << 8;

#[derive(Debug, Snafu)]
pub enum Error {
    #[snafu(display("ScopeFun not found (unplugged, or moved to another USB port?)"))]
    NotFound,
    #[snafu(display(
        "this ScopeFun has no firmware on its USB controller (it shows as a Cypress FX3 \
         bootloader). Write the firmware to its EEPROM once with the ScopeFun software."
    ))]
    WithoutFirmware,
    #[snafu(display("USB error: {source}"), context(false))]
    Usb { source: nusb::Error },
    #[snafu(display("USB transfer failed while {during}: {source}"))]
    Transfer {
        during: &'static str,
        source: TransferError,
    },
    #[snafu(display(
        "the FPGA of the ScopeFun has to be loaded, and its bitstream could not be read from \
         {}: {source}. It is bin/data/firmware/fpga2.bin of the ScopeFun software; put it in the \
         working directory or set SCOPEFUN_FPGA to where it is.",
        path.display()
    ))]
    Bitstream {
        path: PathBuf,
        source: std::io::Error,
    },
    #[snafu(display("the FPGA of the ScopeFun did not take its bitstream"))]
    FpgaNotLoaded,
    #[snafu(display("what the ScopeFun sends does not look like frames"))]
    NoFrames,
}

fn devices() -> Result<impl Iterator<Item = (DeviceInfo, &'static str)>, nusb::Error> {
    Ok(nusb::list_devices().wait()?.filter_map(|d| {
        let name = match (d.vendor_id(), d.product_id()) {
            ID => NAME,
            BOOTLOADER_ID => NAME_WITHOUT_FIRMWARE,
            _ => return None,
        };
        Some((d, name))
    }))
}

fn listed_as(info: &DeviceInfo, name: &str) -> String {
    format!("{name} {}", device_id(info))
}

/// Whether `id` is one of [`list_device_ids`], and not one of an Owon.
pub fn is_device_id(id: &str) -> bool {
    id.starts_with(NAME)
}

/// The connected ScopeFuns, each as a text to show and to give to [`ScopeFun::open`].
pub fn list_device_ids() -> Result<Vec<String>, Error> {
    Ok(devices()?
        .map(|(info, name)| listed_as(&info, name))
        .collect())
}

/// How a frame is taken for a time base, so that it fills the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    /// the sample rate, as the ScopeFun numbers them: see [`sample_period`]
    x_range: u16,
    /// seconds
    sample_period: f64,
    samples: u32,
    /// samples before the trigger
    pre_trigger: u32,
    /// where in the samples the first screen column is
    first: f64,
    /// samples per screen column
    step: f64,
}

/// Seconds between samples: 4, 8, 20, 40 ns and so on up to 20 ms for 1 to 21. (0 is 2 ns, on
/// one channel only.) Measured with the generator, on all from 4 ns to 400 µs.
fn sample_period(x_range: u16) -> f64 {
    let index = (x_range - 1) as i32;
    [4e-9, 8e-9, 20e-9][(index % 3) as usize] * 10f64.powi(index / 3)
}

impl Plan {
    /// For the screen: `time_base` is seconds per division, `h_offset` how far the trigger
    /// point is left of the middle, in columns.
    fn screen(time_base: f64, h_offset: i64) -> Self {
        // A column of the time bases from 100 ns to 500 ms is exactly one sample. Faster ones
        // are drawn between the samples, slower ones are averages.
        let column = time_base / GRID_DIV_SIZE;
        let x_range = (1..=21)
            .rev()
            .find(|&x| sample_period(x) <= column * 1.001)
            .unwrap_or(1);
        let sample_period = sample_period(x_range);
        let step = column / sample_period;
        // shortcut: a trigger point beyond the screen is put at its edge, add a delay (the
        // hold-off words) if someone looks at what comes long after the trigger
        let before =
            ((WEIRD_OFFSET - h_offset as f64) * step).clamp(0.0, (SAMPLES - 1) as f64 * step);
        // both have to be multiples of four
        let pre_trigger = (before / 4.0).ceil() as u32 * 4;
        let first = pre_trigger as f64 - before;
        let needed = (first + SAMPLES as f64 * step).ceil() as u32 + 1;
        Self {
            x_range,
            sample_period,
            samples: needed.div_ceil(4).max(64) * 4,
            pre_trigger,
            first,
            step,
        }
    }

    /// For [`ScopeFun::capture`]: at the sample rate of the screen, the trigger in the middle.
    fn memory(time_base: f64) -> Self {
        Self {
            samples: CAPTURE_SAMPLES,
            pre_trigger: CAPTURE_SAMPLES / 2,
            first: 0.0,
            step: 1.0,
            ..Self::screen(time_base, 0)
        }
    }
}

fn range_index(volts_per_division: f64) -> usize {
    (0..RANGES.len())
        .min_by(|&a, &b| {
            let distance = |i: usize| (RANGES[i].0 / volts_per_division).ln().abs();
            distance(a).total_cmp(&distance(b))
        })
        .unwrap_or(0)
}

/// What was set, in the terms of the rest of the program.
#[derive(Debug, Clone, Copy)]
struct State {
    head: DataHeader,
    generator: AwgConfig,
    /// What the converter gives at 0 V, per channel and range, once measured: some 30 to 40
    /// counts below 0.
    zero: [[Option<f64>; RANGES.len()]; 2],
}

impl Default for State {
    fn default() -> Self {
        let mut head = DataHeader::default();
        head.time_base.scale = Time(1e-3);
        for channel in &mut head.channels {
            channel.scale = Voltage(1.0);
            channel.probe = ProbeAttenuation(1);
        }
        head.run_status = RunStatus::Triggering;
        Self {
            head,
            generator: AwgConfig {
                frequency: Frequency(1000.0),
                ..Default::default()
            },
            zero: Default::default(),
        }
    }
}

impl State {
    fn command(&mut self, cmd: OscilloscopeCommand) {
        cmd.apply_to(&mut self.head);
        // like an Owon that does not have a scale, report the one that is used instead
        for channel in &mut self.head.channels {
            let probe = channel.probe.0.max(1);
            channel.probe = ProbeAttenuation(probe);
            channel.scale = Voltage(RANGES[range_index(channel.scale.0)].0);
        }
    }

    /// The settings block for the ScopeFun.
    fn block(&self, plan: &Plan) -> [u16; WORDS] {
        let mut words = [0; WORDS];
        let halves = |value: u32| [(value >> 16) as u16, value as u16];

        let mut switch = 0;
        for (ch, info) in self.head.channels.iter().enumerate() {
            let (_, gain, attenuated) = RANGES[range_index(info.scale.0)];
            words[word::GAIN + ch] = gain;
            // attenuator, ground and DC bit of CH2; those of CH1 are one higher
            let bits = (attenuated as u16)
                | match info.coupling {
                    ChannelCoupling::Gnd => 1 << 2,
                    ChannelCoupling::Dc => 1 << 4,
                    ChannelCoupling::Ac => 0,
                };
            switch |= bits << (1 - ch);
        }
        words[word::ANALOG_SWITCH] = switch;

        let trigger = &self.head.trigger.items;
        words[word::TRIGGER_MODE] = match trigger.sweep {
            TriggerSweep::Auto => 0,
            TriggerSweep::Normal => 1,
            TriggerSweep::Single => 2,
        };
        words[word::TRIGGER_SOURCE] = trigger.channel as u16;
        words[word::TRIGGER_SLOPE] = (trigger.edge == TriggerEdge::Falling) as u16;
        let level =
            trigger.level.0 / self.volts_per_count(trigger.channel) + self.zero(trigger.channel);
        words[word::TRIGGER_LEVEL] = level.round().clamp(-500.0, 500.0) as i16 as u16;
        // in counts: enough to keep the noise of the converter from triggering
        words[word::TRIGGER_HYSTERESIS] = 4;

        words[word::X_RANGE] = plan.x_range;
        words[word::SAMPLES..word::SAMPLES + 2].copy_from_slice(&halves(plan.samples));
        words[word::PRE_TRIGGER..word::PRE_TRIGGER + 2].copy_from_slice(&halves(plan.pre_trigger));

        let generator = &self.generator;
        let shape = match generator.mode {
            AwgMode::Square => 6,
            AwgMode::Ramp => 4,
            AwgMode::Pulse => 7,
            // shortcut: the other shapes of an Owon would have to be uploaded as samples
            _ => 1,
        };
        // an Owon takes the amplitude from peak to peak
        let steps = |volts: f64| (volts / GENERATOR_VOLTS_PER_STEP).round();
        let phase_step = 32768.0 * generator.frequency.0.clamp(0.0, 50e6) / GENERATOR_RATE;
        let [delta_high, delta_low] = halves((phase_step * (1 << 17) as f64) as u32);
        words[word::GENERATOR..word::GENERATOR + 6].copy_from_slice(&[
            shape | if generator.enabled { GENERATOR_ON } else { 0 },
            steps(generator.amplitude.0 / 2.0).clamp(0.0, 2047.0) as u16,
            steps(generator.offset.0).clamp(-2048.0, 2047.0) as i16 as u16,
            delta_high,
            delta_low,
            1024, // a square wave half up, half down
        ]);
        words[word::GENERATOR_2] = 1; // a sine, off
        words[word::DIGITAL_DIRECTION] = 0b11; // all digital pins are inputs
        words
    }

    /// In counts.
    fn zero(&self, channel: Channel) -> f64 {
        let range = range_index(self.head.channel(channel).scale.0);
        self.zero[channel as usize][range].unwrap_or(0.0)
    }

    /// At the probe tip.
    fn volts_per_count(&self, channel: Channel) -> f64 {
        let info = self.head.channel(channel);
        info.scale.0 * info.probe.0 as f64 / COUNTS_PER_DIVISION
    }

    fn head(&self, plan: &Plan) -> DataHeader {
        let mut head = self.head;
        head.sample.sampling_rate = SamplingRate(1.0 / plan.sample_period);
        head
    }

    /// A frame as the screen columns of an Owon.
    fn signal(&self, frame: &Frame, plan: &Plan) -> SignalData {
        let counts = frame.counts();
        let columns = |channel: Channel| {
            let info = self.head.channel(channel);
            self.head.channel_enabled(channel).then(|| {
                (0..SAMPLES)
                    .map(|i| {
                        let at = plan.first + i as f64 * plan.step;
                        let (count, cut_off) = column(&counts[channel as usize], at, plan.step);
                        let units = if cut_off {
                            // beyond the range of the converter, wherever the picture was moved
                            count.signum() * 128.0
                        } else {
                            (count - self.zero(channel)) * UNITS_PER_COUNT + info.offset as f64
                        };
                        units.round().clamp(-128.0, 127.0) as i8 as u8
                    })
                    .collect::<ArrayVec<u8, 1024>>()
            })
        };
        SignalData {
            ch0_data: columns(Channel::Ch1),
            ch1_data: columns(Channel::Ch2),
            header: self.head(plan),
        }
    }
}

/// The value of the screen column that starts at sample `at` and is `step` samples wide, and
/// whether a sample in it is at the end of the range of the converter.
fn column(counts: &[i16], at: f64, step: f64) -> (f64, bool) {
    let cut_off = |count: i16| count <= COUNT_RANGE.0 || count >= COUNT_RANGE.1;
    let get = |index: usize| counts.get(index).copied().unwrap_or(0);
    if step > 1.0 {
        let start = (at.round() as usize).min(counts.len());
        let end = ((at + step).round() as usize).clamp(start, counts.len());
        let part = &counts[start..end];
        let sum: f64 = part.iter().map(|&count| count as f64).sum();
        (
            sum / part.len().max(1) as f64,
            part.iter().any(|&count| cut_off(count)),
        )
    } else {
        // between two samples
        let (before, fraction) = (at.floor() as usize, at.fract());
        let (a, b) = (get(before), get(before + 1));
        (
            a as f64 + (b - a) as f64 * fraction,
            cut_off(a) || cut_off(b),
        )
    }
}

/// What the ScopeFun sends for one acquisition.
struct Frame {
    /// the settings it was taken with
    block: [u16; WORDS],
    /// four bytes per sample
    data: Vec<u8>,
}

impl Frame {
    fn samples(block: &[u16; WORDS]) -> usize {
        (block[word::SAMPLES] as usize) << 16 | block[word::SAMPLES + 1] as usize
    }

    /// The samples of CH1 and CH2. Ten bits each, in two's complement, and twelve digital pins.
    fn counts(&self) -> [Vec<i16>; 2] {
        let signed = |ten_bits: u16| ((ten_bits << 6) as i16) >> 6;
        self.data
            .as_chunks::<4>()
            .0
            .iter()
            .take(Self::samples(&self.block))
            .map(|&[a, b, c, _]| {
                (
                    signed((a as u16) << 2 | (b >> 6) as u16),
                    signed(((b & 0x3f) as u16) << 4 | (c >> 4) as u16),
                )
            })
            .unzip()
            .into()
    }
}

/// An open ScopeFun with its FPGA loaded.
pub struct ScopeFun {
    interface: Interface,
    settings: Endpoint<Bulk, Out>,
    frames: Endpoint<Bulk, In>,
    state: State,
    /// the settings of the frame that was read last
    settled: Option<[u16; WORDS]>,
    /// how many frames with other settings may still be skipped
    stale: u8,
    /// the frame that was shown last, and what it was taken for
    last: Option<(Frame, Plan)>,
}

impl ScopeFun {
    /// `id` is one of [`list_device_ids`].
    pub fn open(id: &str) -> Result<Self, Error> {
        let (info, name) = devices()?
            .find(|(info, name)| listed_as(info, name) == id)
            .context(NotFoundSnafu)?;
        ensure!(name == NAME, WithoutFirmwareSnafu);
        Self::open_info(info)
    }

    pub fn open_first() -> Result<Self, Error> {
        let (info, name) = devices()?.next().context(NotFoundSnafu)?;
        ensure!(name == NAME, WithoutFirmwareSnafu);
        Self::open_info(info)
    }

    fn open_info(info: DeviceInfo) -> Result<Self, Error> {
        // Whether the FPGA is loaded cannot be asked: the firmware answers the status request
        // by switching from loading to measuring, and falls over if it already had. So every
        // time: restart the USB controller, which takes it off the bus for a moment, and load.
        let id = device_id(&info);
        let reset = ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: REQUEST_RESET,
            value: 0,
            index: 0,
            data: &[],
        };
        // (no answer is an answer too: it restarts while the request is under way)
        let _ = info
            .open()
            .wait()?
            .control_out(reset, Duration::from_secs(1))
            .wait();
        std::thread::sleep(Duration::from_secs(1));
        let back = Instant::now();
        let interface = loop {
            let found = devices()?.find(|(info, name)| *name == NAME && device_id(info) == id);
            let opened = found.map(|(info, _)| info.open().wait());
            match opened {
                Some(Ok(device)) => break device.claim_interface(0).wait()?,
                Some(Err(e)) if back.elapsed() > Duration::from_secs(10) => return Err(e.into()),
                None if back.elapsed() > Duration::from_secs(10) => return NotFoundSnafu.fail(),
                _ => std::thread::sleep(Duration::from_millis(200)),
            }
        };
        let mut scope = Self {
            settings: interface.endpoint(EP_SETTINGS)?,
            frames: interface.endpoint(EP_FRAMES)?,
            interface,
            state: State::default(),
            settled: None,
            stale: 0,
            last: None,
        };
        scope.load_fpga()?;
        // the first settings after loading give no frame
        scope.send(&scope.state.block(&Plan::screen(1e-3, 0)))?;
        Ok(scope)
    }

    fn control_in(&self, request: u8, length: u16, during: &'static str) -> Result<Vec<u8>, Error> {
        let request = ControlIn {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request,
            value: 0,
            index: 0,
            length,
        };
        self.interface
            .control_in(request, Duration::from_secs(10))
            .wait()
            .context(TransferSnafu { during })
    }

    fn load_fpga(&mut self) -> Result<(), Error> {
        let path = std::env::var_os("SCOPEFUN_FPGA").map_or("fpga2.bin".into(), PathBuf::from);
        let bitstream = std::fs::read(&path).context(BitstreamSnafu { path })?;

        let mut size = [0; 16];
        size[..4].copy_from_slice(&(bitstream.len() as u32).to_le_bytes());
        let announce = ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: REQUEST_FPGA_LOAD,
            value: 0,
            index: 0,
            data: &size,
        };
        self.interface
            .control_out(announce, Duration::from_secs(10))
            .wait()
            .context(TransferSnafu {
                during: "announcing the bitstream",
            })?;
        // in pieces that are whole packets, so that only the last one ends the transfer
        for piece in bitstream.chunks(64 * PACKET) {
            self.settings
                .transfer_blocking(piece.to_vec().into(), Duration::from_secs(10))
                .status
                .context(TransferSnafu {
                    during: "sending the bitstream",
                })?;
        }
        // once, and only here: with this the firmware goes from loading to measuring
        let status = self.control_in(REQUEST_FPGA_STATUS, 2, "asking whether the FPGA took it")?;
        ensure!(status.first().is_some_and(|&b| b != 0), FpgaNotLoadedSnafu);
        std::thread::sleep(Duration::from_millis(500));
        // The FPGA and the converter draw their current from here on. If the device is gone
        // now, the USB port or hub does not deliver it.
        self.control_in(
            REQUEST_FIRMWARE_ID,
            16,
            "checking on it after the FPGA started",
        )?;
        Ok(())
    }

    fn send(&mut self, block: &[u16; WORDS]) -> Result<(), Error> {
        let bytes: Vec<u8> = block.iter().flat_map(|word| word.to_be_bytes()).collect();
        self.settings
            .transfer_blocking(bytes.into(), Duration::from_secs(2))
            .status
            .context(TransferSnafu {
                during: "sending the settings",
            })?;
        self.stale = STALE_FRAMES;
        Ok(())
    }

    /// `None` if nothing came in time.
    fn read(&mut self, bytes: usize, timeout: Duration) -> Result<Option<Vec<u8>>, Error> {
        let done = self.frames.transfer_blocking(Buffer::new(bytes), timeout);
        match done.status {
            Ok(()) => Ok(Some(done.buffer[..done.actual_len].to_vec())),
            Err(TransferError::Cancelled) => Ok(None),
            Err(source) => Err(Error::Transfer {
                during: "reading a frame",
                source,
            }),
        }
    }

    /// The next frame, or `None` if none came in time (nothing triggered).
    fn read_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, Error> {
        // A read that gave up in the middle of a frame leaves the rest of it in the way. It
        // comes in whole packets, so the start of the next frame is the start of a packet.
        for _ in 0..8192 {
            let Some(header) = self.read(PACKET, timeout)? else {
                return Ok(None);
            };
            if header.len() != PACKET || header[..4] != MAGIC {
                continue;
            }
            let mut block = [0; WORDS];
            for (word, bytes) in block.iter_mut().zip(header[BLOCK_AT..].as_chunks::<2>().0) {
                *word = u16::from_be_bytes(*bytes);
            }
            let bytes = (Frame::samples(&block) * 4).div_ceil(PACKET) * PACKET;
            let mut data = Vec::with_capacity(bytes);
            while data.len() < bytes {
                let piece = (bytes - data.len()).min(1024 * PACKET);
                match self.read(piece, timeout)? {
                    Some(part) if !part.is_empty() => data.extend(part),
                    _ => return Ok(None),
                }
            }
            return Ok(Some(Frame { block, data }));
        }
        NoFramesSnafu.fail()
    }

    /// Sends settings and reads the frame taken with them: every time it gets settings, the
    /// ScopeFun sends one frame. `None` if none came in time.
    fn frame_of(&mut self, block: [u16; WORDS], plan: &Plan) -> Result<Option<Frame>, Error> {
        self.send(&block)?;
        // a frame takes as long as its samples, after the trigger came
        let frame_time = plan.samples as f64 * plan.sample_period;
        let timeout = Duration::from_secs_f64(1.0 + 3.0 * frame_time);
        loop {
            let Some(frame) = self.read_frame(timeout)? else {
                return Ok(None);
            };
            if frame.block == block {
                self.stale = 0;
            } else if self.stale > 0 {
                self.stale -= 1;
                continue;
            }
            return Ok(Some(frame));
        }
    }

    /// Like `frame_of`, but not a frame from before a change of settings. Seen on a ScopeFun:
    /// it goes on taking frames by itself and keeps up to four that were not read yet, and the
    /// one it was taking when the settings came is of before and after. All of them say they
    /// have the new settings. The ones that were kept come at once.
    fn settled_frame(&mut self, block: [u16; WORDS], plan: &Plan) -> Result<Option<Frame>, Error> {
        if self.settled != Some(block) {
            self.settled = None;
            let frame_time = plan.samples as f64 * plan.sample_period;
            for _ in 0..OLD_FRAMES {
                let asked = Instant::now();
                if self.frame_of(block, plan)?.is_none() {
                    return Ok(None);
                }
                // one that was waited for is the last old one, if waiting can be told from
                // what USB takes
                if frame_time >= 5e-3 && asked.elapsed().as_secs_f64() >= 0.8 * frame_time {
                    break;
                }
            }
            self.settled = Some(block);
        }
        self.frame_of(block, plan)
    }

    /// A frame with the settings of now.
    fn frame(&mut self, plan: &Plan) -> Result<Option<Frame>, Error> {
        self.measure_zero()?;
        self.settled_frame(self.state.block(plan), plan)
    }

    /// Measures what the converter gives at 0 V on the ranges that are set, if that was not
    /// done yet, with the inputs switched to ground.
    // shortcut: this takes the place of the offsets of the calibration in the EEPROM, which is
    // a dump of a C++ object of the ScopeFun software; read that if the gains are wanted too
    fn measure_zero(&mut self) -> Result<(), Error> {
        let ranges = self
            .state
            .head
            .channels
            .map(|info| range_index(info.scale.0));
        if (0..2).all(|ch| self.state.zero[ch][ranges[ch]].is_some()) {
            return Ok(());
        }
        let mut grounded = self.state;
        for info in &mut grounded.head.channels {
            info.coupling = ChannelCoupling::Gnd;
        }
        grounded.head.trigger.items.sweep = TriggerSweep::Auto;
        let plan = Plan::screen(1e-3, 0);
        let block = grounded.block(&plan);
        if let Some(frame) = self.settled_frame(block, &plan)? {
            for (ch, counts) in frame.counts().iter().enumerate() {
                let sum: f64 = counts.iter().map(|&count| count as f64).sum();
                self.state.zero[ch][ranges[ch]] = Some(sum / counts.len().max(1) as f64);
            }
        }
        Ok(())
    }

    /// The picture for the screen. While stopped, or when nothing triggered, it is the frame
    /// from before with the settings of now.
    pub fn acquire(&mut self) -> Result<SignalData, Error> {
        let head = &self.state.head;
        let plan = Plan::screen(head.time_base.scale.0, head.time_base.h_offset);
        if head.run_status != RunStatus::Stopped {
            if let Some(frame) = self.frame(&plan)? {
                self.last = Some((frame, plan));
            }
        }
        Ok(match &self.last {
            Some((frame, taken_for)) => SignalData {
                // (the picture is not stretched to a time base that was changed since)
                header: self.state.head(&plan),
                ..self.state.signal(frame, taken_for)
            },
            None => SignalData {
                header: self.state.head(&plan),
                ..Default::default()
            },
        })
    }

    /// Some thousand samples around the trigger, at the sample rate of the screen. `Err` says
    /// why there are none.
    pub fn capture(&mut self) -> Result<Result<Capture, String>, Error> {
        let plan = Plan::memory(self.state.head.time_base.scale.0);
        let Some(frame) = self.frame(&plan)? else {
            return Ok(Err("Nothing triggered".to_owned()));
        };
        let counts = frame.counts();
        let volts = |channel: Channel| {
            let per_count = self.state.volts_per_count(channel);
            let zero = self.state.zero(channel);
            let shown = self.state.head.channel_enabled(channel);
            counts[channel as usize]
                .iter()
                .filter(|_| shown)
                .map(|&count| (count as f64 - zero) * per_count)
                .collect()
        };
        Ok(Ok(Capture {
            seconds_per_sample: plan.sample_period,
            start: -(plan.pre_trigger as f64) * plan.sample_period,
            channels: [volts(Channel::Ch1), volts(Channel::Ch2)],
        }))
    }

    pub fn set_running(&mut self, run: bool) {
        self.state.head.run_status = if run {
            RunStatus::Triggering
        } else {
            RunStatus::Stopped
        };
    }
}

impl SweepDevice for ScopeFun {
    type Error = Error;

    async fn command(&mut self, cmd: OscilloscopeCommand) -> Result<(), Error> {
        self.state.command(cmd);
        Ok(())
    }

    async fn generator(&mut self, setting: GeneratorSetting) -> Result<(), Error> {
        let generator = &mut self.state.generator;
        match setting {
            GeneratorSetting::Sine { amplitude } => {
                generator.mode = AwgMode::Sine;
                generator.amplitude = Voltage(amplitude);
                generator.offset = Voltage(0.0);
            }
            GeneratorSetting::Frequency(frequency) => generator.frequency = Frequency(frequency),
            GeneratorSetting::Output(on) => generator.enabled = on,
        }
        Ok(())
    }

    async fn generator_output(&mut self) -> Result<bool, Error> {
        Ok(self.state.generator.enabled)
    }

    async fn acquire(&mut self) -> Result<SignalData, Error> {
        ScopeFun::acquire(self)
    }

    /// Not really waiting: it blocks the thread, which is all the thread of a ScopeFun does.
    async fn wait(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Serves the user interface until its channels close: what [`crate::device::run_device_loop`]
/// is for an Owon. Blocks the thread.
pub fn run_loop(
    mut scope: ScopeFun,
    message_tx: mpsc::Sender<OscilloscopeMessage>,
    mut commands_rx: mpsc::UnboundedReceiver<OscilloscopeRunCommand>,
    mut notify_updated: impl FnMut(),
) -> Result<(), Error> {
    let mut sweep: Option<Sweep> = None;
    // `false`: the user interface is gone
    let send = |message| message_tx.blocking_send(message).is_ok();

    loop {
        loop {
            let setting = match commands_rx.try_recv() {
                Err(TryRecvError::Disconnected) => return Ok(()),
                Err(TryRecvError::Empty) => break,
                Ok(OscilloscopeRunCommand::Command(cmd)) => {
                    scope.state.command(cmd);
                    continue;
                }
                Ok(OscilloscopeRunCommand::RunSetting(setting)) => setting,
            };
            match setting {
                OscilloscopeRunSetting::SetAwgConfig(config) => {
                    scope.state.generator = config;
                    send(OscilloscopeMessage::Awg(config));
                }
                OscilloscopeRunSetting::ReadAwgConfig => {
                    send(OscilloscopeMessage::Awg(scope.state.generator));
                }
                OscilloscopeRunSetting::SetRunning(run) => scope.set_running(run),
                OscilloscopeRunSetting::Capture => {
                    let result = match sweep {
                        Some(_) => Err("A sweep is running".to_owned()),
                        None => scope.capture()?,
                    };
                    notify_updated();
                    send(OscilloscopeMessage::Capture(result));
                }
                OscilloscopeRunSetting::StartSweep(config) => {
                    if let Some(running) = sweep.take() {
                        run_now(running.finish(&mut scope))?;
                    }
                    sweep = Some(run_now(Sweep::start(&mut scope, config))?);
                }
                OscilloscopeRunSetting::StopSweep => {
                    if let Some(running) = sweep.take() {
                        run_now(running.finish(&mut scope))?;
                        send(OscilloscopeMessage::Sweep(SweepEvent::Finished));
                    }
                }
                // the user interface measures by itself, and a ScopeFun is no multimeter
                OscilloscopeRunSetting::SetMeasurementsEnabled(_)
                | OscilloscopeRunSetting::SetDmmEnabled(_) => {}
            }
        }

        let started = Instant::now();
        // during a sweep, each frame is the measurement of one frequency
        let signal_data = match &mut sweep {
            Some(running) => {
                let step = run_now(running.step(&mut scope))?;
                let (event, signal) = match step {
                    Some((point, signal)) => (SweepEvent::Point(point), Some(signal)),
                    None => (SweepEvent::Finished, None),
                };
                if signal.is_none() {
                    if let Some(running) = sweep.take() {
                        run_now(running.finish(&mut scope))?;
                    }
                }
                notify_updated();
                if !send(OscilloscopeMessage::Sweep(event)) {
                    return Ok(());
                }
                match signal {
                    Some(signal) => signal,
                    None => continue,
                }
            }
            None => scope.acquire()?,
        };
        let stopped = signal_data.header.run_status == RunStatus::Stopped;
        let data = OscilloscopeData {
            measurements: None,
            signal_data,
            acquisition_duration: started.elapsed(),
        };
        notify_updated();
        if !send(OscilloscopeMessage::Data(data)) {
            return Ok(());
        }
        // some thirty pictures a second are plenty, and a stopped one costs no USB traffic
        let frame_time = Duration::from_millis(if stopped { 100 } else { 30 });
        std::thread::sleep(frame_time.saturating_sub(started.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        data::head::ChannelDisplay,
        export::{seconds_per_sample, volts},
        sweep::fit_sine,
    };
    use std::f64::consts::TAU;

    #[test]
    fn sample_periods_are_4_8_20_and_so_on() {
        let close = |x_range, expected: f64| {
            let period = sample_period(x_range);
            assert!(
                (period / expected - 1.0).abs() < 1e-9,
                "{x_range}: {period}"
            );
        };
        close(1, 4e-9);
        close(3, 20e-9);
        close(13, 40e-6);
        close(21, 20e-3);
    }

    #[test]
    fn a_frame_is_planned_to_fill_the_screen() {
        // 1 ms per division: a column is 40 µs, which is a sample rate of the ScopeFun
        let plan = Plan::screen(1e-3, 0);
        assert_eq!(plan.x_range, 13);
        assert!((plan.step - 1.0).abs() < 1e-9);
        // the trigger at column 149: 152 samples before it, of which the first 3 are not shown
        assert_eq!((plan.pre_trigger, plan.samples), (152, 304));
        assert!((plan.first - 3.0).abs() < 1e-9);

        // the trigger moved two divisions to the right
        let moved = Plan::screen(1e-3, -50);
        assert_eq!(moved.pre_trigger, 200);
        assert!((moved.first - 1.0).abs() < 1e-9);
        // and far beyond the screen: at its edge
        assert_eq!(Plan::screen(1e-3, 10_000).pre_trigger, 0);

        // faster than the ScopeFun samples: columns between the samples
        let fast = Plan::screen(20e-9, 0);
        assert_eq!(fast.x_range, 1);
        assert!((fast.step - 0.2).abs() < 1e-9);
        assert!(fast.samples >= 64 && fast.samples.is_multiple_of(4));

        // slower: a column is the average of several
        let slow = Plan::screen(5.0, 0);
        assert_eq!(slow.x_range, 21);
        assert!((slow.step - 10.0).abs() < 1e-9);
        assert!(slow.samples >= 3000 && slow.pre_trigger.is_multiple_of(4));

        let memory = Plan::memory(1e-3);
        assert_eq!((memory.samples, memory.pre_trigger), (8000, 4000));
        assert_eq!(memory.x_range, 13);
    }

    #[test]
    fn settings_become_the_block_of_the_scopefun() {
        use OscilloscopeCommand::*;
        let mut state = State::default();
        for cmd in [
            SetChannelAttenuation(Channel::Ch2, ProbeAttenuation(10)),
            // on the screen, with the probe: 5 mV per division at the input, which it has not
            SetChannelVScale(Channel::Ch2, Voltage(0.05)),
            SetChannelCoupling(Channel::Ch2, ChannelCoupling::Ac),
            SetChannelVScale(Channel::Ch1, Voltage(10.0)),
            SetTriggerSource(Channel::Ch2),
            SetTriggerEdge(TriggerEdge::Falling),
            SetTriggerSweep(TriggerSweep::Normal),
            SetTriggerLevel(Voltage(0.1)),
        ] {
            state.command(cmd);
        }
        // the scales it does not have are reported as the nearest ones
        assert_eq!(state.head.channels[0].scale, Voltage(2.0));
        assert_eq!(state.head.channels[1].scale, Voltage(0.01));
        state.generator = AwgConfig {
            enabled: true,
            mode: AwgMode::Sine,
            frequency: Frequency(100e3),
            amplitude: Voltage(2.0),
            offset: Voltage(-0.5),
        };

        let plan = Plan::screen(1e-3, 0);
        let block = state.block(&plan);
        assert_eq!(block[word::GAIN..word::GAIN + 2], [1416, 2575]);
        // CH1: DC, no attenuator (bit 5). CH2: AC, attenuator (bit 0).
        assert_eq!(block[word::ANALOG_SWITCH], 0b10_0001);
        assert_eq!(block[word::TRIGGER_MODE..=word::TRIGGER_SLOPE], [1, 1, 1]);
        // 0.1 V on a screen of 0.1 V per division: a tenth of the 1024 counts
        assert_eq!(block[word::TRIGGER_LEVEL], 102);
        assert_eq!(block[word::X_RANGE], 13);
        assert_eq!(block[word::SAMPLES..word::SAMPLES + 2], [0, 304]);
        assert_eq!(block[word::PRE_TRIGGER..word::PRE_TRIGGER + 2], [0, 152]);
        // a sine, on; 2 V from peak to peak is 1000 steps; -0.5 V of offset
        assert_eq!(block[word::GENERATOR], 0x101);
        assert_eq!(block[word::GENERATOR + 1], 1000);
        assert_eq!(block[word::GENERATOR + 2] as i16, -500);
        // 100 kHz at 200 MS/s: 32768 * 100e3 / 200e6 = 16.384 steps, with 17 bits after the point
        let delta = (block[word::GENERATOR + 3] as u32) << 16 | block[word::GENERATOR + 4] as u32;
        assert!((delta as f64 / 131072.0 - 16.384).abs() < 1e-4);

        // the level is counted from where the converter has 0 V
        state.zero[1][0] = Some(-40.0);
        assert_eq!(state.block(&plan)[word::TRIGGER_LEVEL], 62);

        // a trigger level beyond the range stays inside it
        state.command(SetTriggerLevel(Voltage(-100.0)));
        assert_eq!(state.block(&plan)[word::TRIGGER_LEVEL] as i16, -500);
        state.generator.enabled = false;
        assert_eq!(state.block(&plan)[word::GENERATOR], 1);
    }

    /// A frame as the ScopeFun packs it.
    fn frame(block: [u16; WORDS], counts: impl Fn(usize) -> (i16, i16)) -> Frame {
        let data = (0..Frame::samples(&block))
            .flat_map(|i| {
                let (a, b) = counts(i);
                let (a, b) = (a as u16 & 0x3ff, b as u16 & 0x3ff);
                [
                    (a >> 2) as u8,
                    ((a & 3) << 6 | b >> 4) as u8,
                    ((b & 0xf) << 4) as u8 | 0xa, // with some digital pins high
                    0x55,
                ]
            })
            .collect();
        Frame { block, data }
    }

    #[test]
    fn samples_are_unpacked_with_their_sign() {
        let mut block = [0; WORDS];
        block[word::SAMPLES + 1] = 4;
        let values = [(0, 0), (511, -512), (-1, 1), (300, -300)];
        let [ch1, ch2] = frame(block, |i| values[i]).counts();
        assert_eq!(ch1, [0, 511, -1, 300]);
        assert_eq!(ch2, [0, -512, 1, -300]);
    }

    #[test]
    fn a_frame_becomes_the_screen_columns_the_rest_of_the_program_reads() {
        let mut state = State::default();
        state.command(OscilloscopeCommand::SetChannelVScale(
            Channel::Ch1,
            Voltage(0.5),
        ));
        state.command(OscilloscopeCommand::SetChannelVOffset(Channel::Ch2, -2.0));
        // 1 kHz at 1 ms per division: 1 V on CH1, and too much for the range on CH2
        let plan = Plan::screen(1e-3, 0);
        let sine = |i: usize, amplitude: f64| {
            let t = (i as f64 - plan.pre_trigger as f64) * plan.sample_period;
            amplitude * (TAU * 1e3 * t).sin()
        };
        let frame = frame(state.block(&plan), |i| {
            (
                (sine(i, 1.0) / state.volts_per_count(Channel::Ch1)).round() as i16,
                (sine(i, 20.0) / state.volts_per_count(Channel::Ch2))
                    .round()
                    .clamp(-512.0, 511.0) as i16,
            )
        });

        let signal = state.signal(&frame, &plan);
        assert!((signal.header.sample.sampling_rate.0 - 25e3).abs() < 1e-6);
        let ch1 = signal.ch0_data.unwrap();
        assert_eq!(ch1.len(), SAMPLES);
        let fit = fit_sine(
            &volts(&ch1, signal.header.channel(Channel::Ch1)),
            seconds_per_sample(&signal.header),
            1e3,
        );
        assert!((fit.amplitude - 1.0).abs() < 0.01, "{fit:?}");
        // the trigger point, where the sine starts, is where an Owon has it
        let trigger_phase = fit.phase + TAU * 1e3 * WEIRD_OFFSET * 40e-6;
        assert!(
            trigger_phase
                .rem_euclid(TAU)
                .min(TAU - trigger_phase.rem_euclid(TAU))
                < 0.02
        );

        // cut off by the converter: at the edge of the screen, although the picture was moved
        let ch2 = signal.ch1_data.unwrap();
        assert!(ch2.contains(&127) && ch2.contains(&(-128i8 as u8)));
        // where it is not cut off, it is two divisions down
        assert_eq!(ch2[149] as i8, -50);

        // a channel that is off has no columns
        state.command(OscilloscopeCommand::SetChannelDisplay(
            Channel::Ch2,
            ChannelDisplay::Off,
        ));
        assert!(state.signal(&frame, &plan).ch1_data.is_none());
    }

    /// With a ScopeFun connected, its generator on CH1: `cargo test scopefun -- --ignored`
    #[test]
    #[ignore = "needs a ScopeFun"]
    fn the_loop_serves_pictures_a_capture_and_a_sweep() {
        let scope = ScopeFun::open_first().unwrap();
        let (message_tx, mut messages) = mpsc::channel(32);
        let (commands, commands_rx) = mpsc::unbounded_channel();
        let served = std::thread::spawn(move || run_loop(scope, message_tx, commands_rx, || {}));

        let generator = AwgConfig {
            enabled: true,
            mode: AwgMode::Sine,
            frequency: Frequency(1e3),
            amplitude: Voltage(2.0),
            offset: Voltage(0.0),
        };
        let (sweep, _) = crate::sweep::parse_settings(&["1k", "10k", "3"]).unwrap();
        for setting in [
            OscilloscopeRunSetting::SetAwgConfig(generator),
            OscilloscopeRunSetting::Capture,
            OscilloscopeRunSetting::StartSweep(sweep),
        ] {
            commands.send(setting.into()).unwrap();
        }

        let (mut pictures, mut points, mut captured, mut finished) = (0, 0, false, false);
        while !finished {
            match messages.blocking_recv().unwrap() {
                OscilloscopeMessage::Data(data) => {
                    assert_eq!(data.signal_data.ch0_data.unwrap().len(), SAMPLES);
                    pictures += 1;
                }
                OscilloscopeMessage::Capture(capture) => {
                    let ch1 = &capture.unwrap().channels[0];
                    assert_eq!(ch1.len(), CAPTURE_SAMPLES as usize);
                    let highest = ch1.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    assert!((highest - 1.0).abs() < 0.1, "{highest}");
                    captured = true;
                }
                OscilloscopeMessage::Sweep(SweepEvent::Point(point)) => {
                    // a sweep sets 1 V from peak to peak
                    assert!((point.reference.amplitude - 0.5).abs() < 0.1, "{point:?}");
                    points += 1;
                }
                OscilloscopeMessage::Sweep(SweepEvent::Finished) => finished = true,
                _ => {}
            }
        }
        assert!(
            captured && points == 3 && pictures >= 3,
            "{points} {pictures}"
        );
        drop((commands, messages));
        served.join().unwrap().unwrap();
    }

    #[test]
    fn columns_between_samples_and_over_several() {
        let counts = [0, 100, 200, 511, 0, 0];
        // half way between the first two
        assert_eq!(column(&counts, 0.5, 0.2), (50.0, false));
        // the average of three
        assert_eq!(column(&counts, 0.0, 3.0), (100.0, false));
        // one of them at the end of the range
        assert!(column(&counts, 2.0, 2.0).1);
        assert!(column(&counts, 2.5, 0.5).1);
        // beyond the frame: nothing, and no panic
        assert_eq!(column(&counts, 10.0, 3.0), (0.0, false));
        assert_eq!(column(&counts, 10.0, 0.5), (0.0, false));
    }
}
