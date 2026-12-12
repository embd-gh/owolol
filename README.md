# owolol

A desktop program and a command line tool for the Owon HDS200 series of handheld oscilloscopes
with built-in waveform generator. It is a fork of [owowon](https://github.com/seritools/owowon) by
seritools. The programs are `owolol` (the window) and `owolol-cli` (the command line); the
library underneath keeps the name `owowon`.

![The program showing two channels, with the knobs for scales, positions and trigger at the right](docs/screenshot.png)

## Features

- Live waveform of both channels, with settings that can be changed while acquiring. How fast it
  updates depends on the firmware: up to ~100 readings per second with the older one according to
  the original author, about 8 (one channel) or 4 (two channels) with V11.1.2, see
  [below](#this-fork-and-the-newer-firmware).
- Measurements worked out from every waveform ("Measure"): peak to peak, maximum, minimum, mean,
  RMS, frequency, period, duty cycle, rise time, and the phase between the channels. Hover over
  one for its lowest, mean and highest value so far; click it to plot it over time ("Trend").
- Almost everything needed for everyday usage is controllable through the UI:
  - Auto function
  - Channel enablement
  - Timebase, Horizontal offset
  - Acquisition mode, Sample depth
  - Per channel: Vertical offset, scale, probe attenuation, coupling
  - Trigger: Source, level (see [limitations](#limitations) below), mode, triggering edge, coupling
  - Function generator (see [limitations](#limitations) below)
  - Run/stop
- CSV export of the on-screen waveform ("save CSV" in the top bar, written to the working directory)
- A picture of the window ("save PNG")
- FFT view ("FFT" in the top bar): dBV RMS, optionally averaged over the last "avg" frames to
  lower the noise floor, with a choice of window, the highest peaks labelled and the harmonic
  distortion of the strongest component. Computed from the 300 on-screen samples, so it only has
  149 frequency bins up to half the on-screen sample rate (12.5 / time base).
- XY view ("XY"): CH2 against CH1
- The whole memory of the oscilloscope (about 8000 samples per channel) instead of one screen,
  and serial protocols decoded from it: UART, I2C, SPI, CAN, 1-Wire, PS/2, infrared (NEC),
  WS2812 LEDs, DHT11/22 (see [Serial protocols](#serial-protocols))
- Display tools (see [Tools](#tools)): cursors, averaging, persistence, a math trace, reference
  waveforms, a mask test, saved set-ups
- The multimeter reading ("DMM"), see [limitations](#limitations)

- Knobs that respond at once, with a preview of the waveform until the oscilloscope has caught up
  (see [Knobs](#knobs))
- Frequency sweeps and pulse tests with the built-in generator, for testing piezo elements (see
  [Piezo sweep](#piezo-sweep) and [Piezo pulse test](#piezo-pulse-test))
- A command line tool for scripts (see [Command line](#command-line))

The oscilloscope sends 300 screen columns at a time and has no download of its memory. The
program gets at the memory all the same, by stopping the oscilloscope and reading the stored
capture screen by screen (see [Serial protocols](#serial-protocols)).

![The FFT view below the waveform, showing the harmonics of a square wave](docs/fft.png)

## Installation

Linux: allow access to the oscilloscope without root, then replug it:

```sh
sudo cp 70-owon-hds.rules /etc/udev/rules.d/ && sudo udevadm control --reload
cargo run --release -p owolol
```

Windows: the device needs the WinUSB driver, e.g. via [Zadig](https://zadig.akeo.ie/)
([screenshot](docs/zadig.png)) or the one in the `winusb driver` folder.

## Knobs

The side panel has knobs for the scales, positions and the trigger level. Turn one by scrolling the
mouse wheel over it or by dragging it up/down. For the position knobs, `Ctrl` gives finer and
`Shift` coarser steps. The boxes below the knobs still allow picking or typing an exact value.

No oscilloscope at hand? `cargo run -p owolol -- --demo` (or the "Demo" button on the device
selection screen) shows simulated signals.

"Help" at the left of the top bar explains the controls in the program itself, including what
the mouse wheel does with `Ctrl`, `Alt` and `Shift`.

## Tools

The side panel has two pages. "Scope" has the Auto button and the knobs; "Tools" has what follows, the generator and
the piezo tests.

- **Cursors**: two for time, two for voltage, or both. Drag in the waveform to move the nearest
  one. The corner of the plot shows their positions, the differences and 1/Δt.
- **Average**: the waveform as the average of the last so many frames, to see a repeating signal
  through the noise. It needs a stable trigger. The measurements use the averaged waveform.
- **Persist**: the last so many frames stay visible, dimmed, to see jitter and rare shapes.
- **Math**: CH1 + CH2, CH1 − CH2, CH1 × CH2, the integral or the derivative of CH1, as a third
  trace with its own scale (shown in the corner of the plot).
- **Reference**: "Store" keeps the waveforms as they are, dashed, to compare what comes after with
  them. They follow changes of scale and position.
- **Mask**: counts the frames that stay within a distance of the reference (passed) and the ones
  that do not (failed), optionally stopping the acquisition at the first failure. The scales have
  to stay as they were when the reference was stored.
- **Set-ups**: scales, positions and trigger settings under a name, kept between sessions.

## Serial protocols

"Decode" in the top bar. "Capture" stops the oscilloscope, zooms in on what it has stored until
a screen column is two samples, reads that screen by screen and puts the pieces together: about
8000 samples per channel (16 divisions of the time base you captured at), instead of 300
columns. It takes some six seconds; then the settings are put back and the oscilloscope runs
again. Where two screens overlap they have to agree, otherwise the capture is refused.

![A serial message read from the memory of the oscilloscope, with the bytes over the waveform](docs/decode.png)

Set the time base so that one bit is at least a fiftieth of a division (5 samples), and trigger
on the start of the message. One capture then holds roughly 100 bytes of UART or 40 of I2C.

| Protocol | Channels | Notes |
|---|---|---|
| UART | one | RS-232, TTL, RS-485, and what runs on them: Modbus, MIDI, DMX, NMEA. Bit rate measured or typed; parity; inverted |
| I2C | SDA and SCL | start, address with direction, bytes with NAK, stop |
| SPI | clock and one data line | no chip select: a pause in the clock separates transfers; either edge, either bit order |
| CAN | one | classic frames, standard and extended, CRC checked; on CAN-H or on the receive pin of a transceiver. No CAN FD |
| 1-Wire | one | standard speed: reset, presence, bytes |
| PS/2 | data and clock | parity checked |
| Infrared | one | NEC code on the output of a receiver, with repeats |
| WS2812 | one | colours per LED |
| DHT11/22 | one | humidity and temperature, checksum checked |

What was decoded is shown as text (to select and copy) and as boxes over the waveforms; red
boxes failed a check. In the plot, drag to move and `Ctrl` + wheel to zoom. "Save CSV" writes
the samples and the decoded items to the working directory.

The same samples from the command line: `owolol-cli capture > capture.csv`.

Things to know:

- It is one capture, read afterwards: not a live view, and no long recordings.
- Two channels: full SPI (with chip select and both data lines), JTAG and I2S do not fit.
- Read on a HDS272S with V11.1.2, at 8K and 4K memory depth. A square wave of 4.8 kHz from the
  generator came out with every one of its 768 edges within a sample of where it belongs. The
  decoders are tested on generated signals; UART also on that square wave (which is a row of
  `U`s at 9600 baud). The others have not seen a real bus yet.
- Without a device, "Demo" has a serial message on CH1 and the answer on CH2.

## ScopeFun

A [ScopeFun](https://www.scopefun.com), the open source USB oscilloscope, shows in the list of
devices next to an Owon and is used the same way: waveform, FFT, the generator panel, sweeps and
their scripts. The program keeps the settings of an Owon and turns them into what the ScopeFun
takes, and brings its samples (10 bit, up to 250 MS/s) down to the 300 screen columns the
program works with.

- Its FPGA is loaded every time the device is opened, which takes a few seconds and restarts
  the device first. The program does that; it needs the bitstream
  `fpga2.bin` of the [ScopeFun software](https://gitlab.com/scopefun/scopefun-software)
  (`bin/data/firmware/`) in the working directory, or its path in `SCOPEFUN_FPGA`.
- `owolol-cli scopefun` is a first check: it puts 1 kHz on the generator and says what the two
  channels see.
- Vertical scales from 10 mV to 2 V per division (times the probe). The position only moves the
  picture: the range stays around 0 V.
- Tried on one ScopeFun, on a USB 2 port, where it works. On a USB 3 hub it left the bus when
  its FPGA started.
- Amplitudes are within 1.5% up to 1 kHz on that one. From 200 mV per division up it reads 16%
  too much around 100 kHz, which is not corrected.
- `cargo test scopefun -- --ignored` runs the device loop on a connected ScopeFun (generator on
  CH1).
- Not there yet: the calibration stored in the device (gains are nominal),
  the digital channels, the second generator output, 500 MS/s on one channel, and loading the
  firmware of the USB controller of a board whose EEPROM is empty.
- `src/scopefun.rs` was written from the ScopeFun software, which is under the GPL version 3,
  and carries that licence.

## Piezo sweep

For testing piezo (PZT) elements and how they are mounted: the built-in generator drives the piezo
with a sine at one frequency after another, both channels measure, and the program works out
amplitude and phase of the two signals at each frequency. For every frequency it picks a time base
that shows a few periods and ranges both channels so that the signals are large but not cut off.

![An impedance sweep of a piezo: the dip is its resonance, the peak its anti-resonance, with the phase below](docs/sweep.png)

Two set-ups (in the GUI on the "Tools" page of the side panel, under "Frequency sweep"; "Drive
on" is the channel on the generator's signal, by default CH1):

- **Transfer**, to send through a structure and receive: generator → driven piezo and CH1; CH2 on
  the receiving piezo. The result is the gain (CH2 relative to CH1, in dB) and the phase.
- **Impedance**, for one piezo: generator → resistor → piezo → ground; CH1 on the generator, CH2
  across the piezo. With the value of the resistor the result is the impedance of the piezo. It
  is lowest at the resonance and highest at the anti-resonance; the program reports both and the
  effective coupling factor k = sqrt(1 - (fr/fa)²). Choose a resistor in the range of the
  impedance you expect (1 kΩ is a reasonable start); far off, one of the two voltages gets too
  small to measure well.
  If the sweep starts below the resonance and ends above the anti-resonance, it also gives the
  equivalent circuit of the piezo to design a driver or receiver for: its capacitance C0, in
  parallel with a series branch R1, L1, C1 for the mechanical resonance, and the quality factor.
  The curve of that circuit is drawn over the measurement (dashed, orange) to show how well it
  fits. For the driver resistance entered under "Source Ω", it also gives the inductor that tunes
  C0 out and an L-network that matches the source to R1.

**Resonances.** What couples over electrically is a smooth baseline (dashed, gray) that the
sharp mechanical resonances sit on, each adding with a phase of its own, so the height of the
curve alone says little. The program subtracts the baseline and lists the resonances that are
left, the largest eight, with frequency, Q (from the width at half power) and size: in a transfer
sweep as a part of the drive signal, in an impedance sweep as the resistance the resonance adds.
"Q ?" means that the steps of the sweep are too coarse for that resonance. "zoom" sweeps finely
around one and puts the result into the curve; "Zoom in on all of them" does that for the whole
list.

**Tracking.** "Repeat, tracking the largest resonance" sweeps again and again, each time centered
on the largest resonance, and plots its frequency over time: while glue cures, with temperature
or under load. "Save CSV" then also writes that history.

"Keep as" holds a curve under a name to compare later sweeps with, as many as you like: a piezo
before and after gluing it on, or a good mounting next to a suspect one. Bonding shifts and damps the resonances, a loose or
cracked piezo shows a different pattern, and clamping lowers the coupling factor. "Save CSV"
writes the points to the working directory. Points where a signal stayed cut off or too small
are shown in red and left out of the figures.

**Scripts.** "Run script" runs the sweeps listed in a text file one after the other (by default
`local.sweeps` in the working directory; `*.sweeps` is ignored by git). A line
`NAME: START STOP POINTS [OPTION...]` is a sweep, with the options of the command line
(`resistor=` makes it an impedance sweep); it is saved as `owolol-sweep-NAME-<time>.csv` and kept
in the plot under its name. A line `> text` stops and shows the text until you click "Continue".
`#` starts a note.

```
> Connect the first piezo
first-wide: 10k 100k 200 log amplitude=2
first-fine: 39k 41k 201 amplitude=2 resistor=1k   # around its resonance
```

The same from the command line: `owolol-cli sweep 30k 50k 201 resistor=1k > piezo.csv`
(see `--help` for the options).

Things to know:

- It takes one to two seconds per point, because of the pauses the firmware needs.
- The phase relies on the oscilloscope triggering on the drive signal, so that channel needs a
  clean sine of at least a division or so.
- The sweep changes the settings of the oscilloscope (both channels on, centered and AC coupled,
  trigger on the drive channel at 0 V, time base and scales) and switches the generator output on; when it
  is done, the output is put back to on or off as it was.
- Without a device, "Demo" has a simulated piezo (resonance at 40 kHz) behind a 1 kΩ resistor to
  try this on.

## Piezo pulse test

On the "Tools" page under "Pulse test". "Set up" puts a slow square wave on the generator and the
trigger on its rising edge: every edge is a step that makes the piezo ring. From the other
channel the program reads:

- **Ring-down**: how long the oscillation takes to fall to 1/e, and from that the Q of the
  resonance (Q = π · f · time), without a sweep. A slow time base shows the decay; the frequency
  is read from the waveform when the time base is fast enough to show the periods, and remembered,
  or it can be typed in.
- **Time of flight**: when the pulse arrives at a second piezo (marked with a green line), and
  the speed of sound for the distance you enter. "Skip" ignores the first moments, where
  electrical crosstalk arrives at once.

This has been tested on simulated waveforms only, not yet on a real piezo.

## Command line

`owolol-cli` talks to the oscilloscope without the GUI:

```sh
cargo run -p owolol-cli -- '*IDN?'                  # send SCPI commands, print replies
cargo run -p owolol-cli -- ':HORIzontal:SCALe 1ms' ':CH1:SCALe?'
cargo run -p owolol-cli -- csv > screen.csv         # on-screen waveform as CSV
cargo run -p owolol-cli -- capture > capture.csv    # the whole memory, about 8000 samples
cargo run -p owolol-cli                             # interactive, replies as hex dumps
```

## Keyboard Shortcuts

- Toggle measurements: `M`
- Cursors: drag in the waveform
- Horizontal zoom in/out (time base): `PageUp`/`PageDown` or mouse wheel up/down over the waveform
  - with `Ctrl`: vertical zoom in/out (voltage scale). This affects Ch1 (or Ch2 if Ch1 is
    disabled). Press `Alt` to force `Ch2` (if enabled).
  - with `Alt`: move trigger level up/down
    - with `Shift`: bigger steps
  - mouse wheel with `Shift` added: the position instead of the scale, so `Shift` moves the
    horizontal position, `Ctrl+Shift` the Ch1 position and `Ctrl+Alt+Shift` the Ch2 position
- Horizontal offset: `ArrowLeft`/`ArrowRight`
  - with `Shift`: bigger steps
  - with `Ctrl`: smaller steps
- Channel vertical offset. `ArrowUp`/`ArrowDown`.  This affects Ch1 (or Ch2 if Ch1 is
    disabled). Press `Alt` to force `Ch2` (if enabled)
  - with `Shift`: bigger steps
  - with `Ctrl`: smaller steps

## This fork and the newer firmware

The original WinRT/WinUSB communication is replaced with [`nusb`](https://crates.io/crates/nusb)
(pure Rust, cross-platform), so the program runs on Linux. It has been used on Ubuntu with a
HDS272S with firmware V11.1.2. That firmware answers measurement and generator queries in a
different format than the firmware the original was written for, and reports its vertical scales
differently; both are understood. Windows has not been tried since this change.

Install the udev rule (see [Installation](#installation)). Without it, ModemManager takes the oscilloscope for a modem
whenever it is plugged in and sends it AT commands for a few seconds, which can make it hang and
switch off.

What to expect with that firmware (V11.1.2):

- It locks up (and switches itself off a little later) when it is polled without pauses, so the
  program waits 100 ms between exchanges. That gives about 8 waveform updates per second with one
  channel and about 4 with two, instead of the rates mentioned under Features. One channel at this
  pace was tested for thousands of updates; two channels less so.
- Knob changes are shown at once, with a dimmed preview of the waveform, and sent to the
  oscilloscope when it is ready for them.
- To see what is exchanged with the device, start the program with the environment variable
  `OWOWON_TRACE` set; every command and reply is then logged to stderr.

## Supported devices

The original program was tested by its author with a HDS2102S, firmware 1.5.1. This fork has only
been run with a HDS272S, firmware V11.1.2. Other oscilloscopes of the HDS200 range will probably
work, with more or fewer quirks than listed here.

## Limitations

- Switching to DMM/Function generator mode on the device itself will **permanently slow down** the
  acquisition of data by a factor of ~2-4. Only switching back to the oscilloscope view and then
  restarting the device restores the full performance.
  - You can also hit the play/pause button to hold the current DMM value, which temporarily returns
    it to full speed. However, it seems that the hold is automatically released when switching modes
    back to function generator/oscilloscope view. Since there doesn't seem to be a way to disable
    the DMM entirely through the USB interface, the only way to get back to full speed is to restart
    the device entirely.
- Opening any menu or enabling drawing measurements on the device itself will **temporarily** slow
  down acquisition. Closing the menu or disabling the measurements, respectively, will restore the
  full acquisition speed.
- Only the trigger modes `Auto` and `Single` work properly. `Normal` fails to transmit (and render
  on the oscilloscope screen) the signal data after entering trigger status and leaving it again. It
  seems that the transition between `Trig` and `Ready` causes the device to misbehave.
- There is no known software way to re-arm the trigger in `Single` mode, you have to press the
  play/pause button on the device. (Whether the run/stop command does it is not tested.)
- Setting negative trigger levels will cause it to apply incorrectly, but reading it out will return
  an overflowed value (4295V, probably some sign issue with u32 - 4,294,967,295), so you'll have to
  manually type the value in, and the trigger level visualization will not work. When setting the
  trigger level through the device itself, it reads out correctly.
- The measurements are worked out from the 300 screen columns, not from the oscilloscope's
  memory: timing is as fine as the screen is, and needs at least two rising edges on the screen
  and a signal of a fifth of a division.
- Function generator
  - The `:FUNCtion?` call to get the currently active function never returns AttALT, StairDn,
  StairUD, StairUp, Besselj, Bessely, Sinc and instead returns `AmpALT` for these. Setting these
  works, however.
  - `:FUNCtion:FREQuency?` returns values mis-scaled by a factor of 1 million (= effectively in
    micro-Hertz), worked around in software
  - `:FUNCtion:AMPLitude?`/`:FUNCtion:OFFSet?` return values mis-scaled by a factor of 1000 (=
    effectively in Millivolts), worked around in software
  - I haven't bothered adding support for the parameters of all function generator modes so far.
- The multimeter reading ("DMM") uses a query that is not in Owon's document. On a HDS272S it
  answers with a number; it has not been compared with a real voltage yet. The value comes
  without its unit, and switching the multimeter's mode is not implemented.
- Run/stop is not in Owon's document either; it works on a HDS272S with V11.1.2.
