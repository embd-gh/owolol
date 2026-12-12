use crate::{
    capture::{positions, Assembly, Capture, SAMPLES_PER_COLUMN},
    consts::{GRID_DIV_SIZE, SAMPLES},
    data::{
        awg::{AwgChannelDisplay, AwgConfig, AwgMode},
        head::{Channel, ChannelDisplay, DataHeader, MemoryDepth, RunStatus},
        units::{Frequency, Time, Voltage},
    },
    sweep::{GeneratorSetting, Sweep, SweepDevice, SweepEvent},
    InitialDeviceRunConfig, Measurements, OscilloscopeCommand, OscilloscopeData,
    OscilloscopeMessage, OscilloscopeRunCommand, OscilloscopeRunSetting, SignalData,
};
use arrayvec::ArrayVec;
use nusb::{
    transfer::{Buffer, Bulk, EndpointDirection, In, Out, TransferError},
    DeviceInfo, Endpoint, Interface, MaybeFuture,
};
use snafu::{ensure, Location, OptionExt, ResultExt, Snafu};
use std::{
    io::Write,
    str::{from_utf8, Utf8Error},
    time::Duration,
};
use tokio::{
    sync::mpsc::{self, error::TryRecvError},
    time::{error::Elapsed, timeout, Instant},
};

pub const VID: u16 = 0x5345;
pub const PID: u16 = 0x1234;

const EP_IN: u8 = 0x81;
const EP_OUT: u8 = 0x01;

pub const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_PAUSE: Duration = Duration::from_millis(10);
const MEASUREMENTS_PER_CHANNEL: usize = 6;
/// The newer firmware (see [`is_new_firmware`]) locks up when it is polled back to back. In tests on
/// a HDS272S with V11.1.2 it stopped accepting commands after 100 to 550 frames at full speed, with
/// or without setting changes. With this pause after each frame of one channel (the waveform and
/// settings queries sent together) it survived 4900 frames; a second channel read right behind
/// them locked it up again, so there is a pause before that query and before a measurement too.
const NEW_FIRMWARE_PAUSE: Duration = Duration::from_millis(100);
const REPEATED_COMMAND_WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Snafu)]
pub enum FromUsbDeviceError {
    #[snafu(display("device not found (unplugged, or moved to another USB port?)"))]
    NotFound,
    #[snafu(display("the oscilloscope is in use by another program"))]
    InUse,
    #[snafu(context(false))]
    Usb { source: UsbError },
}

impl From<nusb::Error> for FromUsbDeviceError {
    #[track_caller]
    fn from(source: nusb::Error) -> Self {
        FromUsbDeviceError::Usb {
            source: UsbError::from(source),
        }
    }
}

#[derive(Debug, Snafu)]
#[snafu(context(false), display("USB error: {source}"))]
pub struct UsbError {
    #[snafu(implicit)]
    location: Location,
    source: nusb::Error,
}

fn matching_devices() -> Result<impl Iterator<Item = DeviceInfo>, UsbError> {
    Ok(nusb::list_devices()
        .wait()?
        .filter(|d| d.vendor_id() == VID && d.product_id() == PID))
}

/// Name of the kernel driver that holds the interface of the oscilloscope, on Linux.
/// `usbfs` means another program like this one.
#[cfg(target_os = "linux")]
fn bound_driver(info: &DeviceInfo) -> Option<String> {
    let device = info.sysfs_path();
    let interface = format!("{}:1.0", device.file_name()?.to_str()?);
    let driver = std::fs::read_link(device.join(interface).join("driver")).ok()?;
    Some(driver.file_name()?.to_str()?.to_owned())
}

#[cfg(not(target_os = "linux"))]
fn bound_driver(_: &DeviceInfo) -> Option<String> {
    None
}

/// Bus + port path (like sysfs, e.g. `1-2.3`): stays the same across replugs into the same port.
pub(crate) fn device_id(info: &DeviceInfo) -> String {
    let ports: Vec<String> = info.port_chain().iter().map(u8::to_string).collect();
    format!("{}-{}", info.bus_id(), ports.join("."))
}

/// IDs of all connected oscilloscopes, usable with [`Device::from_device_id`].
pub fn list_device_ids() -> Result<Vec<String>, UsbError> {
    Ok(matching_devices()?.map(|d| device_id(&d)).collect())
}

pub struct Device {
    interface: Interface,
}

impl Device {
    pub async fn from_first_vid_pid_match() -> Result<Self, FromUsbDeviceError> {
        Self::open(matching_devices()?.next().context(NotFoundSnafu)?)
    }

    pub async fn from_device_id(device_id: &str) -> Result<Self, FromUsbDeviceError> {
        Self::blocking_from_device_id(device_id)
    }

    pub fn blocking_from_device_id(id: &str) -> Result<Self, FromUsbDeviceError> {
        Self::open(
            matching_devices()?
                .find(|d| device_id(d) == id)
                .context(NotFoundSnafu)?,
        )
    }

    fn open(info: DeviceInfo) -> Result<Self, FromUsbDeviceError> {
        let driver = bound_driver(&info);
        // detaching would take the device away from that program
        ensure!(driver.as_deref() != Some("usbfs"), InUseSnafu);

        let device = info.open().wait()?;
        // Linux binds its `usb_serial_simple` driver to the device (/dev/ttyUSBx). Detach it for
        // good: if it came back after every session, as with `detach_and_claim_interface`,
        // ModemManager would probe the new serial port each time, and its AT commands confuse the
        // oscilloscope until it drops off the bus.
        if driver.is_some() {
            let _ = device.detach_kernel_driver(0);
        }
        let interface = device.claim_interface(0).wait()?;

        Ok(Self { interface })
    }

    pub fn raw_io(&self) -> Result<Io, UsbError> {
        Ok(Io {
            r: self.interface.endpoint(EP_IN)?,
            w: self.interface.endpoint(EP_OUT)?,
            unread: Vec::new(),
            last_write: Instant::now(),
            new_firmware: false,
        })
    }
}

pub struct Io {
    r: Endpoint<Bulk, In>,
    w: Endpoint<Bulk, Out>,
    /// received bytes that did not fit into the caller's buffer yet
    unread: Vec<u8>,
    last_write: Instant,
    /// see [`is_new_firmware`]
    new_firmware: bool,
}

/// Whether this is firmware like V11.1.2 on a HDS272S rather than like 1.5.1 on a HDS2102S, which
/// this program was written for. Which version in between changed things is a guess. The newer one
/// - reports the vertical scales with the probe attenuation applied (at 10X, "1.00 V" is 1 V per
///   division on the screen),
/// - locks up when polled without a pause, see [`NEW_FIRMWARE_PAUSE`].
///
/// `idn` is the reply to `*IDN?`.
fn is_new_firmware(idn: &str) -> bool {
    idn.trim()
        .rsplit(',')
        .next()
        .and_then(|version| version.trim_start_matches(['V', 'v']).split('.').next())
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 2)
}

/// With the environment variable `OWOWON_TRACE` set, every command and reply is logged to stderr
/// with the time since the start, to find out what a device chokes on.
fn trace(what: &str, data: &[u8]) {
    static START: std::sync::LazyLock<Option<std::time::Instant>> =
        std::sync::LazyLock::new(|| {
            std::env::var_os("OWOWON_TRACE").map(|_| std::time::Instant::now())
        });
    if let Some(start) = *START {
        let text: String = String::from_utf8_lossy(&data[..data.len().min(60)])
            .chars()
            .map(|c| if c.is_control() { '.' } else { c })
            .collect();
        eprintln!(
            "{:9.3} {what} {:4} bytes: {text}",
            start.elapsed().as_secs_f64(),
            data.len()
        );
    }
}

/// A previous call that timed out (its future got dropped) leaves its transfer queued.
async fn cancel_pending<D: EndpointDirection>(ep: &mut Endpoint<Bulk, D>) {
    if ep.pending() > 0 {
        ep.cancel_all();
        while ep.pending() > 0 {
            ep.next_complete().await;
        }
    }
}

fn take_unread<'a>(unread: &mut Vec<u8>, buf: &'a mut [u8]) -> &'a mut [u8] {
    let n = buf.len().min(unread.len());
    buf[..n].copy_from_slice(&unread[..n]);
    unread.drain(..n);
    &mut buf[..n]
}

impl Io {
    /// Start of a session: drops stale replies, gets the connection in step if needed, and finds
    /// out which firmware this is.
    pub async fn init(&mut self) -> Result<(), IoError> {
        let buf = &mut [0u8; 256];
        let mut attempt = 1;
        let idn = loop {
            self.drain().await;
            self.send(b"*IDN?").await?;
            match self.recv_within(Duration::from_secs(1), buf).await {
                Ok(idn) => break String::from_utf8_lossy(idn).into_owned(),
                Err(e) if attempt == 3 => return Err(e),
                Err(_) => attempt += 1,
            }

            // No answer. Detaching Linux's serial driver resets the data toggles on the host
            // only, and if that driver exchanged data before (ModemManager probing the port),
            // the device now silently drops every transfer. Clearing the halt feature resets the
            // toggles on both sides. Only as a last resort though: the firmware (HDS272S,
            // V11.1.2) answers it by sending old or garbage data, and was seen to lock up on it.
            self.r.clear_halt().wait().map_err(UsbError::from)?;
            self.w.clear_halt().wait().map_err(UsbError::from)?;
        };
        self.new_firmware = is_new_firmware(&idn);
        Ok(())
    }

    /// The pause the newer firmware needs between exchanges, see [`NEW_FIRMWARE_PAUSE`].
    async fn breather(&self) {
        if self.new_firmware {
            tokio::time::sleep(NEW_FIRMWARE_PAUSE).await;
        }
    }

    /// Throws away replies to queries of an earlier session that was cut off, which would
    /// otherwise be taken for the replies to the next queries.
    pub async fn drain(&mut self) {
        let buf = &mut [0u8; 8 * 1024];
        while self
            .recv_within(Duration::from_millis(100), buf)
            .await
            .is_ok()
        {}
    }

    async fn recv_within<'a>(
        &mut self,
        limit: Duration,
        buf: &'a mut [u8],
    ) -> Result<&'a mut [u8], IoError> {
        let result = timeout(limit, self.raw_recv(buf)).await;
        if result.is_err() {
            trace(&format!("<- nothing within {limit:?}"), &[]);
            // Stop the read that timed out now. Left waiting, it would catch the next reply, and
            // that reply would be thrown away when the read is cancelled before the next one.
            cancel_pending(&mut self.r).await;
        }
        result?
    }

    pub async fn send(&mut self, command: &[u8]) -> Result<(), IoError> {
        timeout(IO_TIMEOUT, self.raw_send(command)).await?
    }

    pub async fn raw_send(&mut self, command: &[u8]) -> Result<(), IoError> {
        if let Some(wait) = MIN_PAUSE.checked_sub(self.last_write.elapsed()) {
            tokio::time::sleep(wait).await;
        }

        self.raw_send_nowait(command).await
    }

    pub async fn send_with_writer(
        &mut self,
        f: impl FnOnce(&mut Vec<u8>) -> Result<(), std::io::Error>,
    ) -> Result<(), IoError> {
        timeout(IO_TIMEOUT, self.raw_send_with_writer(f)).await?
    }

    pub async fn recv<'a>(&mut self, buf: &'a mut [u8]) -> Result<&'a mut [u8], IoError> {
        self.recv_within(IO_TIMEOUT, buf).await
    }

    pub async fn send_with_output<'b>(
        &mut self,
        command: &[u8],
        buf: &'b mut [u8],
    ) -> Result<&'b mut [u8], IoError> {
        self.send(command).await?;
        self.recv(buf).await
    }

    pub async fn raw_recv<'a>(&mut self, buf: &'a mut [u8]) -> Result<&'a mut [u8], IoError> {
        if self.unread.is_empty() {
            cancel_pending(&mut self.r).await;

            // IN transfers must be a multiple of the max packet size; they end at a short packet
            let mps = self.r.max_packet_size();
            self.r
                .submit(Buffer::new(buf.len().max(1).div_ceil(mps) * mps));
            let completion = self.r.next_complete().await;
            if let Err(e) = completion.status {
                trace(&format!("<- FAILED ({e})"), &[]);
            }
            completion.status?;
            trace("<-", &completion.buffer[..completion.actual_len]);
            self.unread
                .extend_from_slice(&completion.buffer[..completion.actual_len]);
        }

        Ok(take_unread(&mut self.unread, buf))
    }

    pub async fn raw_send_nowait(&mut self, command: &[u8]) -> Result<(), IoError> {
        cancel_pending(&mut self.w).await;

        self.last_write = Instant::now();
        self.w.submit(command.to_vec().into());
        // An oscilloscope that locked up never takes the command. Without a limit this would wait
        // forever, and the program would look connected to a frozen device.
        let Ok(completion) = timeout(IO_TIMEOUT, self.w.next_complete()).await else {
            trace(&format!("-> not accepted within {IO_TIMEOUT:?}"), command);
            cancel_pending(&mut self.w).await;
            return Err(IoError::NotAccepted);
        };
        let status = completion.status;
        match status {
            Ok(()) => trace("->", command),
            Err(e) => trace(&format!("-> FAILED ({e})"), command),
        }
        if status == Err(TransferError::Stall) {
            // the Windows version used `UsbWriteOptions::AutoClearStall`
            let _ = self.w.clear_halt().wait();
        }

        Ok(status?)
    }

    pub async fn raw_send_with_writer(
        &mut self,
        f: impl FnOnce(&mut Vec<u8>) -> Result<(), std::io::Error>,
    ) -> Result<(), IoError> {
        let mut command = Vec::new();
        f(&mut command)?;

        self.raw_send(&command).await
    }
}

#[derive(Debug, Snafu)]
pub enum IoError {
    #[snafu(transparent)]
    Usb { source: UsbError },
    #[snafu(context(false))]
    Transfer { source: TransferError },
    #[snafu(context(false))]
    Io { source: std::io::Error },
    #[snafu(context(false))]
    Timeout { source: Elapsed },
    #[snafu(display("the oscilloscope does not accept commands any more"))]
    NotAccepted,
}

#[cfg(test)]
mod tests {
    #[test]
    fn newer_firmware_is_recognised_by_its_version() {
        assert!(super::is_new_firmware("OWON,HDS272S,26380156,V11.1.2\n"));
        assert!(!super::is_new_firmware("OWON,HDS2102S,2139001,V1.5.1"));
        assert!(!super::is_new_firmware("something else"));
    }

    #[test]
    fn only_the_last_command_for_each_setting_is_kept() {
        use crate::{
            data::{
                head::Channel,
                units::{Time, Voltage},
            },
            OscilloscopeCommand::*,
            OscilloscopeRunCommand, OscilloscopeRunSetting,
        };

        let kept = super::last_of_each_setting(vec![
            SetTimeScale(Time(5e-6)).into(),
            SetChannelVScale(Channel::Ch1, Voltage(1.0)).into(),
            OscilloscopeRunSetting::ReadAwgConfig.into(),
            SetTimeScale(Time(2e-6)).into(),
            SetChannelVScale(Channel::Ch2, Voltage(2.0)).into(),
            OscilloscopeRunSetting::ReadAwgConfig.into(),
            SetTimeScale(Time(1e-6)).into(),
        ]);
        let kept: Vec<String> = kept.iter().map(|cmd| format!("{cmd:?}")).collect();
        let expected: Vec<OscilloscopeRunCommand> = vec![
            SetChannelVScale(Channel::Ch1, Voltage(1.0)).into(),
            OscilloscopeRunSetting::ReadAwgConfig.into(),
            SetChannelVScale(Channel::Ch2, Voltage(2.0)).into(),
            OscilloscopeRunSetting::ReadAwgConfig.into(),
            SetTimeScale(Time(1e-6)).into(),
        ];
        let expected: Vec<String> = expected.iter().map(|cmd| format!("{cmd:?}")).collect();
        assert_eq!(kept, expected);
    }

    #[test]
    fn generator_values_of_old_and_new_firmware() {
        assert_eq!(super::awg_value("4.000000e+03\n", 1e6), Ok(4000.0));
        assert_eq!(super::awg_value("4000000000", 1e6), Ok(4000.0));
        assert!(super::awg_value("SINe", 1e6).is_err());
    }

    #[test]
    fn take_unread_keeps_the_rest_for_the_next_read() {
        let mut unread = vec![1, 2, 3];
        let mut buf = [0u8; 2];
        assert_eq!(super::take_unread(&mut unread, &mut buf), [1, 2]);
        assert_eq!(super::take_unread(&mut unread, &mut buf), [3]);
        assert!(super::take_unread(&mut unread, &mut buf).is_empty());
    }
}

pub async fn run_device_loop(
    device: Device,
    message_tx: mpsc::Sender<OscilloscopeMessage>,
    mut commands_rx: mpsc::UnboundedReceiver<OscilloscopeRunCommand>,
    initial_config: InitialDeviceRunConfig,
    mut notify_updated: impl FnMut(),
) -> Result<(), RunError> {
    let mut io = device.raw_io().context(IoOpenSnafu)?;
    io.init().await.context(InitSnafu)?;

    let mut measurements = [Measurements::default(), Measurements::default()];
    let mut next_measurement = 0;
    let mut last_command: Option<(String, Instant)> = None;
    let mut sweep: Option<Sweep> = None;
    let mut ch0_enabled = true;
    let mut ch1_enabled = true;
    let mut measurements_enabled = initial_config.measurements_enabled;
    let mut dmm_enabled = false;

    'main: loop {
        let mut pending = Vec::new();
        loop {
            match commands_rx.try_recv() {
                Err(TryRecvError::Disconnected) => break 'main,
                Err(TryRecvError::Empty) => break,
                Ok(cmd) => pending.push(cmd),
            }
        }

        let mut sent_one = false;
        for cmd in last_of_each_setting(pending) {
            match cmd {
                OscilloscopeRunCommand::Command(c) => {
                    // The UI works out each knob step from the settings it saw last, so a few
                    // quick steps arrive as the same command several times. Every setting change
                    // is a chance for the firmware to lock up (seen on a HDS272S with V11.1.2
                    // while changing the time base quickly), so don't repeat one for nothing.
                    let text = format!("{c:?}");
                    let repeated = last_command.as_ref().is_some_and(|(last, at)| {
                        *last == text && at.elapsed() < REPEATED_COMMAND_WINDOW
                    });
                    last_command = Some((text, Instant::now()));
                    if !repeated {
                        // several at once, like a saved set-up: not back to back
                        if std::mem::replace(&mut sent_one, true) {
                            io.breather().await;
                        }
                        send_command(c, &mut io).await?;
                    }
                }
                OscilloscopeRunCommand::RunSetting(setting) => match setting {
                    OscilloscopeRunSetting::SetMeasurementsEnabled(measurements) => {
                        measurements_enabled = measurements;
                    }
                    OscilloscopeRunSetting::ReadAwgConfig => {
                        let config = read_awg_config(&mut io).await?;
                        if message_tx
                            .send(OscilloscopeMessage::Awg(config))
                            .await
                            .is_err()
                        {
                            break 'main;
                        }
                    }
                    OscilloscopeRunSetting::SetAwgConfig(config) => {
                        set_awg_config(&mut io, config).await?;
                        let config = read_awg_config(&mut io).await?;
                        if message_tx
                            .send(OscilloscopeMessage::Awg(config))
                            .await
                            .is_err()
                        {
                            break 'main;
                        }
                    }
                    OscilloscopeRunSetting::SetRunning(run) => {
                        // not in Owon's document; a HDS272S (V11.1.2) understands it
                        let command: &[u8] = if run {
                            b":RUNning RUN"
                        } else {
                            b":RUNning STOP"
                        };
                        io.send(command).await?;
                    }
                    OscilloscopeRunSetting::SetDmmEnabled(enabled) => dmm_enabled = enabled,
                    OscilloscopeRunSetting::Capture => {
                        let result = match sweep {
                            Some(_) => Err("A sweep is running".to_owned()),
                            None => capture(&mut io).await?,
                        };
                        notify_updated();
                        let message = OscilloscopeMessage::Capture(result);
                        if message_tx.send(message).await.is_err() {
                            break 'main;
                        }
                    }
                    OscilloscopeRunSetting::StartSweep(config) => {
                        if let Some(running) = sweep.take() {
                            running.finish(&mut io).await?;
                        }
                        sweep = Some(Sweep::start(&mut io, config).await?);
                    }
                    OscilloscopeRunSetting::StopSweep => {
                        if let Some(running) = sweep.take() {
                            running.finish(&mut io).await?;
                            let finished = OscilloscopeMessage::Sweep(SweepEvent::Finished);
                            if message_tx.send(finished).await.is_err() {
                                break 'main;
                            }
                        }
                    }
                },
            }
        }

        let i = Instant::now();

        // during a sweep, each frame is the measurement of one frequency
        let signal_data = if let Some(running) = &mut sweep {
            let event = match running.step(&mut io).await? {
                Some((point, signal)) => Ok((SweepEvent::Point(point), signal)),
                None => Err(SweepEvent::Finished),
            };
            if event.is_err() {
                if let Some(running) = sweep.take() {
                    running.finish(&mut io).await?;
                }
            }
            let (event, signal) = match event {
                Ok((event, signal)) => (event, Some(signal)),
                Err(event) => (event, None),
            };
            notify_updated();
            if message_tx
                .send(OscilloscopeMessage::Sweep(event))
                .await
                .is_err()
            {
                break 'main;
            }
            match signal {
                Some(signal) => signal,
                None => continue 'main,
            }
        } else {
            get_signal(&mut io, ch0_enabled, ch1_enabled).await?
        };
        ch0_enabled = signal_data.header.channels[0].display == ChannelDisplay::On;
        ch1_enabled = signal_data.header.channels[1].display == ChannelDisplay::On;

        let measurements = if measurements_enabled && sweep.is_none() {
            // Every value is a query of its own, 12 for two channels. Reading them all for each
            // frame would slow the waveform down several times (and the newer firmware cannot
            // take such a burst, see `NEW_FIRMWARE_PAUSE`), so each frame reads one value,
            // taking turns.
            let enabled = [ch0_enabled, ch1_enabled];
            for _ in 0..2 {
                let ch = next_measurement / MEASUREMENTS_PER_CHANNEL;
                if enabled[ch] {
                    break;
                }
                measurements[ch] = Measurements::default();
                next_measurement = (ch + 1) % 2 * MEASUREMENTS_PER_CHANNEL;
            }
            let ch = next_measurement / MEASUREMENTS_PER_CHANNEL;
            if enabled[ch] {
                let channel = [Channel::Ch1, Channel::Ch2][ch];
                io.breather().await;
                get_measurement(
                    &mut io,
                    channel,
                    next_measurement % MEASUREMENTS_PER_CHANNEL,
                    &mut measurements[ch],
                )
                .await
                .context(AcquireMeasurementSnafu { channel })?;
                next_measurement = (next_measurement + 1) % (2 * MEASUREMENTS_PER_CHANNEL);
            }
            Some(measurements.clone())
        } else {
            None
        };

        if dmm_enabled && sweep.is_none() {
            io.breather().await;
            let buf = &mut [0u8; 64];
            // not in Owon's document either
            let reply = io.send_with_output(b":DMM:MEAS?", buf).await?;
            // anything but a number (the multimeter may be off) is no reading
            if let Some(value) = std::str::from_utf8(reply)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                if message_tx
                    .send(OscilloscopeMessage::Dmm(value))
                    .await
                    .is_err()
                {
                    break 'main;
                }
            }
        }

        let elapsed = i.elapsed();

        let data = OscilloscopeData {
            measurements,
            signal_data,
            acquisition_duration: elapsed,
        };

        notify_updated();
        if message_tx
            .send(OscilloscopeMessage::Data(data))
            .await
            .is_err()
        {
            break 'main;
        }

        io.breather().await;
    }

    Ok(())
}

impl SweepDevice for Io {
    type Error = RunError;

    async fn command(&mut self, cmd: OscilloscopeCommand) -> Result<(), RunError> {
        self.breather().await;
        send_command(cmd, self).await
    }

    async fn generator(&mut self, setting: GeneratorSetting) -> Result<(), RunError> {
        self.breather().await;
        let sent: Result<(), IoError> = async {
            match setting {
                GeneratorSetting::Sine { amplitude } => {
                    self.send(b":FUNC SINE").await?;
                    self.send_with_writer(|w| write!(w, ":FUNC:AMPL {amplitude}"))
                        .await?;
                    self.send(b":FUNC:OFFS 0").await
                }
                GeneratorSetting::Frequency(frequency) => {
                    self.send_with_writer(|w| write!(w, ":FUNC:FREQ {frequency}"))
                        .await
                }
                GeneratorSetting::Output(on) => {
                    self.send_with_writer(|w| write!(w, ":CHAN {}", AwgChannelDisplay::from(on)))
                        .await
                }
            }
        }
        .await;
        Ok(sent.map_err(SetAwgConfigError::from)?)
    }

    async fn generator_output(&mut self) -> Result<bool, RunError> {
        self.breather().await;
        let buf = &mut [0u8; 64];
        let reply = self
            .send_with_output(b":CHAN?", buf)
            .await
            .map_err(SetAwgConfigError::from)?;
        Ok(String::from_utf8_lossy(reply)
            .trim()
            .eq_ignore_ascii_case("ON"))
    }

    async fn acquire(&mut self) -> Result<SignalData, RunError> {
        self.breather().await;
        Ok(get_signal(self, true, true).await?)
    }

    async fn wait(&mut self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

/// Of the commands that queued up, keeps the last one for each setting (in the original order):
/// the earlier ones would be overwritten right away.
fn last_of_each_setting(commands: Vec<OscilloscopeRunCommand>) -> Vec<OscilloscopeRunCommand> {
    use OscilloscopeCommand::*;

    let setting = |cmd: &OscilloscopeRunCommand| match cmd {
        OscilloscopeRunCommand::Command(c) => Some((
            std::mem::discriminant(c),
            match c {
                SetChannelDisplay(ch, _)
                | SetChannelVOffset(ch, _)
                | SetChannelVScale(ch, _)
                | SetChannelCoupling(ch, _)
                | SetChannelAttenuation(ch, _) => Some(*ch),
                _ => None,
            },
        )),
        OscilloscopeRunCommand::RunSetting(_) => None,
    };

    let keys: Vec<_> = commands.iter().map(setting).collect();
    commands
        .into_iter()
        .enumerate()
        .filter(|(i, _)| keys[*i].is_none() || !keys[i + 1..].contains(&keys[*i]))
        .map(|(_, cmd)| cmd)
        .collect()
}

async fn send_command(cmd: OscilloscopeCommand, io: &mut Io) -> Result<(), RunError> {
    let buf = &mut [0u8; 8 * 1024];
    match cmd {
        OscilloscopeCommand::SetHorizontalOffset(offset) => {
            // HACK: 0.0001 because the rounding/float parsing on the device is a bit wonky
            let offset = offset + offset.signum() * 0.0001;
            io.send_with_writer(|w| write!(w, ":HORIzontal:OFFSet {offset:.4}"))
                .await
                .context(SetHorizontalOffsetSnafu)?;
        }
        OscilloscopeCommand::SetChannelDisplay(channel, enabled) => {
            io.send_with_writer(|w| write!(w, ":{channel}:DISPlay {enabled}"))
                .await
                .context(SetChannelDisplaySnafu)?;
        }
        OscilloscopeCommand::SetChannelVOffset(channel, offset) => {
            // HACK: 0.0001 because the rounding/float parsing on the device is a bit wonky
            let offset = offset + offset.signum() * 0.0001;
            io.send_with_writer(|w| write!(w, ":{channel}:OFFSet {offset:.4}"))
                .await
                .context(SetChannelVOffsetSnafu)?;
        }
        OscilloscopeCommand::SetChannelVScale(channel, scale) => {
            io.send_with_writer(|w| write!(w, ":{channel}:SCALe {scale:.2}"))
                .await
                .context(SetChannelVScaleSnafu { at: "send set" })?;
            // make sure the device is ready again
            io.send_with_writer(|w| write!(w, ":{channel}:SCALe?"))
                .await
                .context(SetChannelVScaleSnafu {
                    at: "send retrieve",
                })?;
            let _ = io.recv(buf).await.context(SetChannelVScaleSnafu {
                at: "recv retrieve",
            })?;
        }
        OscilloscopeCommand::SetChannelCoupling(channel, coupling) => {
            io.send_with_writer(|w| write!(w, ":{channel}:COUPling {coupling}"))
                .await
                .context(SetChannelCouplingSnafu)?;
        }
        OscilloscopeCommand::SetChannelAttenuation(channel, att) => {
            io.send_with_writer(|w| write!(w, ":{channel}:PROBe {att}"))
                .await
                .context(SetChannelAttenuationSnafu)?;
        }
        OscilloscopeCommand::SetTimeScale(time) => {
            io.send_with_writer(|w| write!(w, ":HORIzontal:SCALe {time:#}"))
                .await
                .context(SetTimeScaleSnafu { at: "send set" })?;
            // make sure the device is ready again
            let _ = io
                .send_with_output(b":HORIzontal:SCALe?", buf)
                .await
                .context(SetTimeScaleSnafu {
                    at: "send/recv retrieve",
                })?;
        }
        OscilloscopeCommand::SetTriggerSource(channel) => {
            io.send_with_writer(|w| write!(w, ":TRIGger:SINGle:SOURce {channel}"))
                .await
                .context(SetTriggerSourceSnafu)?;
        }
        OscilloscopeCommand::SetTriggerEdge(edge) => {
            io.send_with_writer(|w| write!(w, ":TRIGger:SINGle:EDGe {edge}"))
                .await
                .context(SetTriggerEdgeSnafu)?;
        }
        OscilloscopeCommand::SetTriggerLevel(voltage) => {
            // HACK: 0.0001 because the rounding/float parsing on the device is a bit wonky
            let voltage = Voltage(voltage.0 + voltage.0.signum() * 0.0001);
            io.send_with_writer(|w| write!(w, ":TRIGger:SINGle:EDGe:LEVel {voltage}"))
                .await
                .context(SetTriggerLevelSnafu)?;
        }
        OscilloscopeCommand::SetTriggerSweep(sweep) => {
            io.send_with_writer(|w| write!(w, ":TRIGger:SINGle:SWEep {sweep}"))
                .await
                .context(SetTriggerSweepSnafu)?;
        }
        OscilloscopeCommand::SetTriggerCoupling(coupling) => {
            io.send_with_writer(|w| write!(w, ":TRIGger:SINGle:COUPling {coupling}"))
                .await
                .context(SetTriggerCouplingSnafu)?;
        }
        OscilloscopeCommand::SetAcquisitionMode(ty) => {
            io.send_with_writer(|w| write!(w, ":ACQuire:MODe {ty}"))
                .await
                .context(SetAcquisitionModeSnafu)?;
        }
        OscilloscopeCommand::SetAcquisitionDepth(d) => {
            io.send_with_writer(|w| write!(w, ":ACQuire:DEPMem {d}"))
                .await
                .context(SetAcquisitionDepthSnafu)?;
        }
        OscilloscopeCommand::Auto => {
            // :AUToset (older FW)
            // :AUToseton (newer FW)
            io.send(b":AUT .").await.context(AutoSnafu)?;
        }
    }

    Ok(())
}

async fn read_awg_config(io: &mut Io) -> Result<AwgConfig, ReadAwgConfigError> {
    let buf = &mut [0u8; 1024];

    Ok(AwgConfig {
        enabled: {
            let enabled = io.send_with_output(b":CHAN?", buf).await?;
            from_utf8(enabled)?
                .trim()
                .parse::<AwgChannelDisplay>()
                .context(ParseAwgChannelDisplaySnafu)?
                .into()
        },
        mode: {
            let mode = io.send_with_output(b":FUNC?", buf).await?;
            // a function this program does not know is no reason to give up the connection
            from_utf8(mode)?.trim().parse().unwrap_or_else(|_| {
                trace("unknown generator function:", mode);
                AwgMode::default()
            })
        },
        frequency: {
            let freq = io.send_with_output(b":FUNC:FREQ?", buf).await?;
            // BUG: frequency readout is micro-Hz for some reason
            Frequency(awg_value(from_utf8(freq)?, 1e6).context(ParseFrequencySnafu)?)
        },
        amplitude: {
            let volt = io.send_with_output(b":FUNC:AMPL?", buf).await?;
            // BUG: amplitude readout is millivolt for some reason
            Voltage(awg_value(from_utf8(volt)?, 1e3).context(ParseAmplitudeSnafu)?)
        },
        offset: {
            let volt = io.send_with_output(b":FUNC:OFFS?", buf).await?;
            // BUG: offset readout is millivolt for some reason
            Voltage(awg_value(from_utf8(volt)?, 1e3).context(ParseOffsetSnafu)?)
        },
    })
}

/// A generator value in base units. Older firmware reads it out too big by `old_firmware_factor`;
/// newer firmware (seen on a HDS272S with V11.1.2) is right, and writes it like `4.000000e+03`.
fn awg_value(reply: &str, old_firmware_factor: f64) -> Result<f64, std::num::ParseFloatError> {
    let reply = reply.trim();
    let value = reply.parse::<f64>()?;
    Ok(if reply.contains(['e', 'E']) {
        value
    } else {
        value / old_firmware_factor
    })
}

async fn set_awg_config(io: &mut Io, config: AwgConfig) -> Result<(), SetAwgConfigError> {
    io.send_with_writer(|w| write!(w, ":FUNC {}", config.mode))
        .await?;
    io.send_with_writer(|w| write!(w, ":FUNC:FREQ {}", config.frequency.0))
        .await?;
    io.send_with_writer(|w| write!(w, ":FUNC:AMPL {}", config.amplitude.0))
        .await?;
    io.send_with_writer(|w| write!(w, ":FUNC:OFFS {}", config.offset.0))
        .await?;
    io.send_with_writer(|w| write!(w, ":CHAN {}", AwgChannelDisplay::from(config.enabled)))
        .await?;

    Ok(())
}

/// Reads the memory of the oscilloscope: stops it, reads the stored capture screen by screen at
/// two samples per column, and puts the settings back. Takes several seconds. The inner error
/// is one the user can do something about.
pub async fn capture(io: &mut Io) -> Result<Result<Capture, String>, RunError> {
    let before = get_signal(io, false, false).await?.header;
    io.breather().await;
    io.send(b":RUNning STOP").await?;
    let result = read_stopped(io).await;

    // back to how it was, whatever happened
    io.breather().await;
    send_command(
        OscilloscopeCommand::SetTimeScale(before.time_base.scale),
        io,
    )
    .await?;
    io.breather().await;
    let position = before.time_base.h_offset_grid_divs();
    send_command(OscilloscopeCommand::SetHorizontalOffset(position), io).await?;
    if before.run_status != RunStatus::Stopped {
        io.breather().await;
        io.send(b":RUNning RUN").await?;
    }
    io.breather().await;
    result
}

async fn read_stopped(io: &mut Io) -> Result<Result<Capture, String>, RunError> {
    // Stopping takes the firmware a moment, and now and then it does not happen at all (seen
    // right after a change of memory depth). Read while running, every screen would be of
    // another moment.
    let mut head = DataHeader::default();
    for _ in 0..10 {
        io.breather().await;
        head = get_signal(io, false, false).await?.header;
        if head.run_status == RunStatus::Stopped {
            break;
        }
    }
    if head.run_status != RunStatus::Stopped {
        return Ok(Err("The oscilloscope did not stop".to_owned()));
    }

    // measured on a HDS272S: this zoom shows two samples per column, and the position then
    // reaches eight of the original divisions to each side, which is the whole memory
    let zoom = match head.sample.depmem {
        MemoryDepth::FourK => 5.0,
        _ => 10.0,
    };
    let time_base = head.time_base.scale.0 / zoom;
    io.breather().await;
    send_command(OscilloscopeCommand::SetTimeScale(Time(time_base)), io).await?;
    io.breather().await;
    let zoomed = get_signal(io, false, false).await?.header;
    let per_column = zoomed.sample.sampling_rate.0 * zoomed.time_base.scale.0 / GRID_DIV_SIZE;
    if (zoomed.time_base.scale.0 / time_base - 1.0).abs() > 0.01
        || (per_column - SAMPLES_PER_COLUMN as f64).abs() > 0.1
    {
        // shortcut: only the time bases where a tenth (4K: a fifth) exists and the sample rate
        // follows the time base; read at another zoom when a faster one is needed
        return Ok(Err(format!(
            "The memory cannot be read at {} per division; try a slower time base",
            head.time_base.scale
        )));
    }

    let limit = 8.0 * zoom;
    let columns = (2.0 * limit * GRID_DIV_SIZE) as usize;
    // the column in the middle of a screen is the 150th of its 300
    let mut assembly = Assembly::new(1 - columns as i64 / 2, columns);
    let enabled = [0, 1].map(|ch| head.channels[ch].display == ChannelDisplay::On);
    for position in positions(limit) {
        io.breather().await;
        send_command(OscilloscopeCommand::SetHorizontalOffset(position), io).await?;
        // the picture follows a little after the position
        io.breather().await;
        io.breather().await;
        let screen = get_signal(io, enabled[0], enabled[1]).await?;
        let h_offset = screen.header.time_base.h_offset;
        if (h_offset as f64 - position * GRID_DIV_SIZE).abs() > 2.0 {
            return Ok(Err(
                "The oscilloscope did not follow the position".to_owned()
            ));
        }
        for (ch, data) in [&screen.ch0_data, &screen.ch1_data].into_iter().enumerate() {
            match data {
                Some(data) if data.len() == 2 * SAMPLES => assembly.add(ch, h_offset, data),
                // shortcut: the older firmware sends one value per column, not handled
                Some(_) => return Ok(Err("This firmware sends too little data".to_owned())),
                None => {}
            }
        }
    }
    // where two screens show the same columns they have to agree
    if assembly.differing * 10 > assembly.overlapping {
        return Ok(Err("The picture changed while it was read".to_owned()));
    }
    Ok(Ok(assembly.finish(&zoomed)))
}

/// Reads the on-screen samples of the given channels, and the current settings.
pub async fn get_signal(
    io: &mut Io,
    ch0_enabled: bool,
    ch1_enabled: bool,
) -> Result<SignalData, AcquireSignalDataError> {
    let buf = &mut [0u8; 1024 + 4];
    let buf2 = &mut [0u8; 1024 + 4];
    let buf3 = &mut [0u8; 1024 + 4];

    let should_read_data = ch0_enabled || ch1_enabled;

    if should_read_data {
        if ch0_enabled {
            io.raw_send_nowait(b":DATa:WAVe:SCReen:CH1?")
                .await
                .context(SendSignalCmdSnafu {
                    channel: Some(Channel::Ch1),
                })?;
        } else {
            io.raw_send_nowait(b":DATa:WAVe:SCReen:CH2?")
                .await
                .context(SendSignalCmdSnafu {
                    channel: Some(Channel::Ch2),
                })?;
        }
    }
    io.raw_send_nowait(b":DATa:WAVe:SCReen:HEAD?")
        .await
        .context(SendSignalCmdSnafu { channel: None })?;

    let read1 = io
        .recv(buf)
        .await
        .context(RecvSignalSnafu { read_number: 1 })?;
    let (mut header, ch_data): (DataHeader, _) = if should_read_data {
        let read2 = io
            .recv(buf2)
            .await
            .context(RecvSignalSnafu { read_number: 2 })?;

        match serde_json::from_slice(&read2[4..]) {
            Ok(head) => (head, Some(read1)),
            Err(e) => (
                serde_json::from_slice(&read1[4..])
                    .context(DeserializeSignalHeaderSnafu { source2: Some(e) })?,
                Some(read2),
            ),
        }
    } else {
        (
            serde_json::from_slice(&read1[4..])
                .context(DeserializeSignalHeaderSnafu { source2: None })?,
            None,
        )
    };

    if io.new_firmware {
        // the rest of the program expects the scales without the probe attenuation
        for channel in &mut header.channels {
            channel.scale.0 /= channel.probe.0 as f64;
        }
    }

    let ch_vec = ch_data.map(|d| {
        let mut ch_vec = ArrayVec::new();
        ch_vec.extend(d[4..].iter().copied());
        ch_vec
    });

    let ch_vec_2 = if should_read_data && ch1_enabled {
        io.breather().await;
        io.raw_send_nowait(b":DATa:WAVe:SCReen:CH2?")
            .await
            .context(SendSignalCmdSnafu {
                channel: Some(Channel::Ch2),
            })?;
        let read3 = io
            .recv(buf3)
            .await
            .context(RecvSignalSnafu { read_number: 3 })?;

        let mut ch_vec = ArrayVec::new();
        ch_vec.extend(read3[4..].iter().copied());
        Some(ch_vec)
    } else {
        None
    };

    let (ch_vec, ch_vec_2) = match (ch0_enabled, ch1_enabled) {
        (true, true) => (ch_vec, ch_vec_2),
        (true, false) => (ch_vec, None),
        (false, true) => (None, ch_vec),
        (false, false) => (None, None),
    };

    Ok(SignalData {
        header,
        ch0_data: ch_vec,
        ch1_data: ch_vec_2,
    })
}

/// Reads measurement number `index` of [`Measurements::channel_to_measurement_commands`].
async fn get_measurement(
    io: &mut Io,
    ch: Channel,
    index: usize,
    measurements: &mut Measurements,
) -> Result<(), AcquireMeasurementError> {
    let buf = &mut [0u8; 64];
    io.raw_send_nowait(Measurements::channel_to_measurement_commands(ch)[index])
        .await?;
    let read = io.recv(buf).await?;
    let text = std::str::from_utf8(read)?;
    match text.trim().parse() {
        Ok(value) => measurements.with_plain(index, value),
        Err(_) => measurements.with_parsed(text),
    }

    Ok(())
}

#[derive(Debug, Snafu)]
pub enum RunError {
    IoOpen {
        source: UsbError,
    },
    Init {
        source: IoError,
    },
    #[snafu(context(false))]
    SendCommand {
        source: CommandIoError,
    },
    #[snafu(display("AcquireMeasurement({channel})"))]
    AcquireMeasurement {
        source: AcquireMeasurementError,
        channel: Channel,
    },
    #[snafu(context(false))]
    AcquireSignalData {
        source: AcquireSignalDataError,
    },
    #[snafu(context(false))]
    ReadAwgConfig {
        source: ReadAwgConfigError,
    },
    #[snafu(context(false))]
    SetAwgConfig {
        source: SetAwgConfigError,
    },
    /// run/stop or the multimeter reading
    #[snafu(context(false))]
    Other {
        source: IoError,
    },
    #[snafu(context(false))]
    ScopeFun {
        source: crate::scopefun::Error,
    },
}

#[derive(Debug, Snafu)]
pub enum CommandIoError {
    SetHorizontalOffset {
        source: IoError,
    },
    SetChannelDisplay {
        source: IoError,
    },
    SetChannelVOffset {
        source: IoError,
    },
    #[snafu(display("SetChannelVScale(at: {at})"))]
    SetChannelVScale {
        source: IoError,
        at: &'static str,
    },
    SetChannelCoupling {
        source: IoError,
    },
    SetChannelAttenuation {
        source: IoError,
    },
    #[snafu(display("SetTimeScale(at: {at})"))]
    SetTimeScale {
        source: IoError,
        at: &'static str,
    },
    SetTriggerSource {
        source: IoError,
    },
    SetTriggerEdge {
        source: IoError,
    },
    SetTriggerLevel {
        source: IoError,
    },
    SetTriggerSweep {
        source: IoError,
    },
    SetTriggerCoupling {
        source: IoError,
    },
    SetAcquisitionMode {
        source: IoError,
    },
    SetAcquisitionDepth {
        source: IoError,
    },
    Auto {
        source: IoError,
    },
}

#[derive(Debug, Snafu)]
pub enum AcquireMeasurementError {
    #[snafu(context(false))]
    Io { source: IoError },
    #[snafu(context(false))]
    Utf8 { source: Utf8Error },
}

#[derive(Debug, Snafu)]
pub enum AcquireSignalDataError {
    #[snafu(display("SendSignalCmd({})", channel.map(|c| c.to_string()).unwrap_or_else(|| "header".to_string())))]
    SendSignalCmd {
        source: IoError,
        /// none if signal header
        channel: Option<Channel>,
    },
    #[snafu(display("RecvSignal({read_number})"))]
    RecvSignal { source: IoError, read_number: u8 },
    #[snafu(display("DeserializeSignalHeader(source2: {source2:?})"))]
    DeserializeSignalHeader {
        source: serde_json::Error,
        source2: Option<serde_json::Error>,
    },
}

#[derive(Debug, Snafu)]
pub enum ReadAwgConfigError {
    #[snafu(context(false))]
    Io {
        source: IoError,
    },
    #[snafu(context(false))]
    Utf8 {
        source: Utf8Error,
    },
    ParseFrequency {
        source: std::num::ParseFloatError,
    },
    ParseAmplitude {
        source: std::num::ParseFloatError,
    },
    ParseOffset {
        source: std::num::ParseFloatError,
    },
    ParseAwgChannelDisplay {
        source: strum::ParseError,
    },
    ParseAwgMode {
        source: strum::ParseError,
    },
}

#[derive(Debug, Snafu)]
pub enum SetAwgConfigError {
    #[snafu(context(false))]
    Io { source: IoError },
}
