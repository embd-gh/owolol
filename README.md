# owolol

A desktop program and a command line tool for the Owon HDS200 series of handheld oscilloscopes
with built-in waveform generator. It is a fork of [owowon](https://github.com/seritools/owowon) by
seritools; the programs and the library inside are still called `owowon`.

![The program showing two channels, with the knobs for scales, positions and trigger at the right](docs/screenshot.png)

## Features

- Live waveform of both channels, with settings that can be changed while acquiring. How fast it
  updates depends on the firmware: up to ~100 readings per second with the older one according to
  the original author, about 8 (one channel) or 4 (two channels) with V11.1.2, see
  [below](#this-fork-and-the-newer-firmware).
- More measurements (see [limitations](#limitations) below)
- Almost everything needed for everyday usage is controllable through the UI:
  - Auto function
  - Channel enablement
  - Timebase, Horizontal offset
  - Acquisition mode, Sample depth
  - Per channel: Vertical offset, scale, probe attenuation, coupling
  - Trigger: Source, level (see [limitations](#limitations) below), mode, triggering edge, coupling
  - Measurements
  - Function generator (see [limitations](#limitations) below)
- CSV export of the on-screen waveform ("save CSV" in the top bar, written to the working directory)
- FFT view ("FFT" in the top bar): Hann window, dBV RMS, optionally averaged over the last "avg"
  frames to lower the noise floor. Computed from the 300 on-screen samples,
  so it only has 149 frequency bins up to half the on-screen sample rate (12.5 / time base).

- Knobs that respond at once, with a preview of the waveform until the oscilloscope has caught up
  (see [Knobs](#knobs))
- Frequency sweeps with the built-in generator, for testing piezo elements (see
  [Piezo sweep](#piezo-sweep))
- A command line tool for scripts (see [Command line](#command-line))

Note: DMM readout/control support is technically possible, but currently not implemented.

![The FFT view below the waveform, showing the harmonics of a square wave](docs/fft.png)

## Installation

Linux: allow access to the oscilloscope without root, then replug it:

```sh
sudo cp 70-owon-hds.rules /etc/udev/rules.d/ && sudo udevadm control --reload
cargo run --release -p owowon-gui
```

Windows: the device needs the WinUSB driver, e.g. via [Zadig](https://zadig.akeo.ie/)
([screenshot](docs/zadig.png)) or the one in the `winusb driver` folder.

## Knobs

The side panel has knobs for the scales, positions and the trigger level. Turn one by scrolling the
mouse wheel over it or by dragging it up/down. For the position knobs, `Ctrl` gives finer and
`Shift` coarser steps. The boxes below the knobs still allow picking or typing an exact value.

No oscilloscope at hand? `cargo run -p owowon-gui -- --demo` (or the "Demo" button on the device
selection screen) shows simulated signals.

## Piezo sweep

For testing piezo (PZT) elements and how they are mounted: the built-in generator drives the piezo
with a sine at one frequency after another, both channels measure, and the program works out
amplitude and phase of the two signals at each frequency. For every frequency it picks a time base
that shows a few periods and ranges both channels so that the signals are large but not cut off.

![An impedance sweep of a piezo: the dip is its resonance, the peak its anti-resonance, with the phase below](docs/sweep.png)

Two set-ups (in the GUI under "Piezo sweep" in the side panel; "Drive on" is the channel on the
generator's signal, by default CH1):

- **Transfer**, to send through a structure and receive: generator → driven piezo and CH1; CH2 on
  the receiving piezo. The result is the gain (CH2 relative to CH1, in dB) and the phase. The
  program reports the peak, and its Q factor if the sweep covers 3 dB below the peak on both
  sides.
- **Impedance**, for one piezo: generator → resistor → piezo → ground; CH1 on the generator, CH2
  across the piezo. With the value of the resistor the result is the impedance of the piezo. It
  is lowest at the resonance and highest at the anti-resonance; the program reports both and the
  effective coupling factor k = sqrt(1 - (fr/fa)²). Choose a resistor in the range of the
  impedance you expect (1 kΩ is a reasonable start); far off, one of the two voltages gets too
  small to measure well.
  If the sweep starts below the resonance and ends above the anti-resonance, it also gives the
  equivalent circuit of the piezo to design a driver or receiver for: its capacitance C0, in
  parallel with a series branch R1, L1, C1 for the mechanical resonance, and the quality factor.

"Keep" holds a curve in gray to compare the next sweep with: a piezo before and after gluing it
on, or a good mounting next to a suspect one. Bonding shifts and damps the resonances, a loose or
cracked piezo shows a different pattern, and clamping lowers the coupling factor. "Save CSV"
writes the points to the working directory. Points where a signal stayed cut off or too small
are shown in red and left out of the figures.

The same from the command line: `owowon-tinker-cli sweep 30k 50k 201 resistor=1k > piezo.csv`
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

## Command line

`owowon-tinker-cli` talks to the oscilloscope without the GUI:

```sh
cargo run -p owowon-tinker-cli -- '*IDN?'                  # send SCPI commands, print replies
cargo run -p owowon-tinker-cli -- ':HORIzontal:SCALe 1ms' ':CH1:SCALe?'
cargo run -p owowon-tinker-cli -- csv > capture.csv        # on-screen waveform as CSV
cargo run -p owowon-tinker-cli                             # interactive, replies as hex dumps
```

## Keyboard Shortcuts

- Toggle measurements: `M`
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
- There is no software way to re-arm the trigger in `Single` mode, you have to press the play/pause
  button on the device.
- Setting negative trigger levels will cause it to apply incorrectly, but reading it out will return
  an overflowed value (4295V, probably some sign issue with u32 - 4,294,967,295), so you'll have to
  manually type the value in, and the trigger level visualization will not work. When setting the
  trigger level through the device itself, it reads out correctly.
- Most measurements only reliably work inside the area that matches the screen, not the full
  measured area.
  - I wouldn't necessarily trust the measurements that aren't displayed on the device itself.
- Function generator
  - The `:FUNCtion?` call to get the currently active function never returns AttALT, StairDn,
  StairUD, StairUp, Besselj, Bessely, Sinc and instead returns `AmpALT` for these. Setting these
  works, however.
  - `:FUNCtion:FREQuency?` returns values mis-scaled by a factor of 1 million (= effectively in
    micro-Hertz), worked around in software
  - `:FUNCtion:AMPLitude?`/`:FUNCtion:OFFSet?` return values mis-scaled by a factor of 1000 (=
    effectively in Millivolts), worked around in software
  - I haven't bothered adding support for the parameters of all function generator modes so far.
- The DMM (multimeter) is also controllable through USB (undocumented), but not implemented yet.
