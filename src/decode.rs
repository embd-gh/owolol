//! Decoders for serial protocols. They work on logic levels (see [`logic`]), one or two lines,
//! and return what they found with the sample numbers it spans.

/// One decoded thing: a byte, a frame, a start condition.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// first sample
    pub start: usize,
    /// one past the last sample
    pub end: usize,
    pub text: String,
    /// for the items that are one byte of data
    pub byte: Option<u8>,
    /// framing, parity or checksum is wrong
    pub error: bool,
}

impl Item {
    fn new(start: usize, end: usize, text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            text: text.into(),
            byte: None,
            error: false,
        }
    }

    fn byte(start: usize, end: usize, byte: u8) -> Self {
        Self {
            byte: Some(byte),
            ..Self::new(start, end, format!("{byte:02X}"))
        }
    }

    fn failed(mut self, error: bool) -> Self {
        self.error = error;
        self
    }
}

/// Voltages as logic levels: high above the middle between the lowest and the highest, with
/// hysteresis so that noise on an edge does not give extra edges.
pub fn logic(volts: &[f64]) -> Vec<bool> {
    let low = volts.iter().copied().fold(f64::INFINITY, f64::min);
    let high = volts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let (middle, band) = ((low + high) / 2.0, (high - low) * 0.15);
    let mut level = volts.first().is_some_and(|&v| v > middle);
    volts
        .iter()
        .map(|&v| {
            if v > middle + band {
                level = true;
            } else if v < middle - band {
                level = false;
            }
            level
        })
        .collect()
}

/// The stretches of equal level: (first sample, length, level).
fn runs(levels: &[bool]) -> Vec<(usize, usize, bool)> {
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    for (i, &level) in levels.iter().enumerate() {
        match runs.last_mut() {
            Some(run) if run.2 == level => run.1 += 1,
            _ => runs.push((i, 1, level)),
        }
    }
    runs
}

/// The length of one bit in samples, from the shortest stretch between two edges. `None`
/// without edges, or when a bit is shorter than two samples.
pub fn bit_length(levels: &[bool]) -> Option<f64> {
    let runs = runs(levels);
    // the first and the last stretch are cut off by the capture
    let inner: Vec<f64> = runs
        .get(1..runs.len().saturating_sub(1))?
        .iter()
        .map(|run| run.1 as f64)
        .collect();
    let shortest = inner.iter().copied().fold(f64::INFINITY, f64::min);
    if !(2.0..f64::INFINITY).contains(&shortest) {
        return None;
    }
    // the average over the stretches of a few bits is finer than the shortest alone
    let (mut samples, mut bits) = (0.0, 0.0);
    for &run in inner.iter().filter(|&&run| run < 12.0 * shortest) {
        samples += run;
        bits += (run / shortest).round();
    }
    Some(samples / bits)
}

/// Bit rates in common use; a measured one that is within 4% of one of these is taken for it.
const COMMON_RATES: [f64; 20] = [
    300.0, 1200.0, 2400.0, 4800.0, 9600.0, 19200.0, 31250.0, 38400.0, 57600.0, 115200.0, 125e3,
    230400.0, 250e3, 460800.0, 500e3, 921600.0, 1e6, 1.5e6, 2e6, 3e6,
];

/// The bit rate of a line, measured from its shortest pulse.
pub fn bit_rate(levels: &[bool], seconds_per_sample: f64) -> Option<f64> {
    let measured = 1.0 / (bit_length(levels)? * seconds_per_sample);
    Some(
        COMMON_RATES
            .into_iter()
            .find(|rate| (measured / rate - 1.0).abs() < 0.04)
            .unwrap_or(measured),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Parity {
    #[default]
    None,
    Even,
    Odd,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Uart {
    pub data_bits: u8,
    pub parity: Parity,
    /// idle low, as on the RS-232 side of a level shifter
    pub inverted: bool,
}

impl Default for Uart {
    fn default() -> Self {
        Self {
            data_bits: 8,
            parity: Parity::None,
            inverted: false,
        }
    }
}

/// Asynchronous serial (UART, RS-232, RS-485, and what runs on them: Modbus, MIDI, DMX, NMEA).
/// `bit` is the length of a bit in samples.
pub fn uart(levels: &[bool], bit: f64, settings: &Uart) -> Vec<Item> {
    let idle = !settings.inverted;
    let at = |start: usize, bits: f64| levels.get(start + (bits * bit) as usize).copied();
    let parity_bits = usize::from(settings.parity != Parity::None);
    let frame = 1 + settings.data_bits as usize + parity_bits + 1;
    let mut items = Vec::new();
    let mut i = 1;
    while i < levels.len() {
        if levels[i - 1] != idle || levels[i] == idle {
            i += 1;
            continue;
        }
        // a start bit begins here; every bit is read in its middle
        let mut value = 0u8;
        let mut ones = 0;
        let mut complete = true;
        for k in 0..settings.data_bits as usize + parity_bits {
            match at(i, k as f64 + 1.5) {
                Some(level) => {
                    let one = level == idle;
                    ones += usize::from(one);
                    if one && k < settings.data_bits as usize {
                        value |= 1 << k;
                    }
                }
                None => complete = false,
            }
        }
        let (Some(stop), true) = (at(i, frame as f64 - 0.5), complete) else {
            break;
        };
        let parity_ok = match settings.parity {
            Parity::None => true,
            Parity::Even => ones % 2 == 0,
            Parity::Odd => ones % 2 == 1,
        };
        let end = i + (frame as f64 * bit) as usize;
        items.push(Item::byte(i, end.min(levels.len()), value).failed(stop != idle || !parity_ok));
        // from the middle of the stop bit, so that a start bit right after it is seen
        i += ((frame as f64 - 0.5) * bit) as usize + 1;
    }
    items
}

/// I2C (also SMBus, PMBus): start, address with direction, bytes with their acknowledge, stop.
pub fn i2c(scl: &[bool], sda: &[bool]) -> Vec<Item> {
    let mut items = Vec::new();
    // inside a transfer: the bits so far of the byte being read and where it began
    let mut byte: Option<(u16, u8, usize)> = None;
    let mut first = false;
    for i in 1..scl.len().min(sda.len()) {
        if scl[i - 1] && scl[i] && sda[i - 1] != sda[i] {
            if sda[i] {
                items.push(Item::new(i, i + 1, "P"));
                byte = None;
            } else {
                let text = if byte.is_some() { "Sr" } else { "S" };
                items.push(Item::new(i, i + 1, text));
                byte = Some((0, 0, i));
                first = true;
            }
        } else if let (true, Some((bits, count, start))) = (!scl[i - 1] && scl[i], &mut byte) {
            if *count == 0 {
                *start = i;
            }
            *bits = *bits << 1 | u16::from(sda[i]);
            *count += 1;
            if *count == 9 {
                let value = (*bits >> 1) as u8;
                let nak = if *bits & 1 == 1 { " NAK" } else { "" };
                let mut item = Item::byte(*start, i + 1, value);
                if first {
                    let direction = if value & 1 == 1 { "R" } else { "W" };
                    item.text = format!("{:02X} {direction}{nak}", value >> 1);
                    item.byte = None;
                } else {
                    item.text += nak;
                }
                items.push(item);
                first = false;
                byte = Some((0, 0, i));
            }
        }
    }
    items
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clocked {
    /// data is valid on the rising edge of the clock (SPI modes 0 and 3)
    pub rising: bool,
    pub msb_first: bool,
}

impl Default for Clocked {
    fn default() -> Self {
        Self {
            rising: true,
            msb_first: true,
        }
    }
}

/// The samples at which the clock makes the given edge, in groups: a pause of more than three
/// clock periods starts a new group.
fn clock_groups(clock: &[bool], rising: bool) -> Vec<Vec<usize>> {
    let edges: Vec<usize> = (1..clock.len())
        .filter(|&i| clock[i - 1] != clock[i] && clock[i] == rising)
        .collect();
    let mut gaps: Vec<usize> = edges.windows(2).map(|pair| pair[1] - pair[0]).collect();
    gaps.sort_unstable();
    let period = gaps.get(gaps.len() / 2).copied().unwrap_or(0);
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (n, &edge) in edges.iter().enumerate() {
        if n == 0 || edge - edges[n - 1] > 3 * period {
            groups.push(Vec::new());
        }
        if let Some(group) = groups.last_mut() {
            group.push(edge);
        }
    }
    groups
}

/// SPI with the clock and one data line. Without chip select, a pause in the clock is taken as
/// the boundary between transfers; bits left over before a pause are dropped.
pub fn spi(clock: &[bool], data: &[bool], settings: &Clocked) -> Vec<Item> {
    let mut items = Vec::new();
    for group in clock_groups(clock, settings.rising) {
        for bits in group.chunks_exact(8) {
            let mut value = 0u8;
            for (k, &edge) in bits.iter().enumerate() {
                let shift = if settings.msb_first { 7 - k } else { k };
                value |= u8::from(data.get(edge).copied().unwrap_or(false)) << shift;
            }
            items.push(Item::byte(bits[0], bits[7] + 1, value));
        }
    }
    items
}

/// PS/2 keyboard or mouse: clock and data, 11 bits per byte, read on the falling clock edge.
pub fn ps2(clock: &[bool], data: &[bool]) -> Vec<Item> {
    let mut items = Vec::new();
    for group in clock_groups(clock, false) {
        for bits in group.chunks_exact(11) {
            let bit = |k: usize| data.get(bits[k]).copied().unwrap_or(false);
            let value = (0..8).fold(0u8, |value, k| value | u8::from(bit(k + 1)) << k);
            let odd = (value.count_ones() + u32::from(bit(9))) % 2 == 1;
            items.push(Item::byte(bits[0], bits[10] + 1, value).failed(bit(0) || !odd || !bit(10)));
        }
    }
    items
}

/// The CRC of a CAN frame over its bits from the start of frame to the end of the data.
fn can_crc(bits: &[bool]) -> u16 {
    bits.iter().fold(0u16, |crc, &bit| {
        let feedback = bit != (crc & 0x4000 != 0);
        (crc << 1 & 0x7FFF) ^ if feedback { 0x4599 } else { 0 }
    })
}

/// Classic CAN on one line. `dominant_high`: the line is high for a dominant bit, as CAN-H
/// against ground is; the receive pin of a transceiver is low. `bit` is a bit in samples.
// shortcut: CAN FD frames are not understood, add them when one has to be read
pub fn can(levels: &[bool], bit: f64, dominant_high: bool) -> Vec<Item> {
    // as the bits are named: true is recessive
    let line: Vec<bool> = levels.iter().map(|&level| level != dominant_high).collect();
    let mut items = Vec::new();
    let idle = (10.0 * bit) as usize;
    let mut quiet = idle; // the capture may begin on an idle bus
    let mut i = 1;
    while i < line.len() {
        if line[i - 1] {
            quiet += 1;
        } else {
            quiet = 0;
        }
        if !(quiet >= idle && line[i - 1] && !line[i]) {
            i += 1;
            continue;
        }
        // start of frame at i
        let mut at = i as f64 + bit / 2.0;
        let mut same = 0; // equal bits in a row, for the stuff bits
        let mut last = true;
        let mut stuff_error = false;
        let mut next = |line: &[bool], stuffed: bool| -> Option<bool> {
            loop {
                let value = *line.get(at as usize)?;
                // an edge before the next bit says where the bits really are
                let ahead = at as usize..((at + bit) as usize).min(line.len() - 1);
                at = match ahead.clone().find(|&k| line[k] != line[k + 1]) {
                    Some(edge) => edge as f64 + 1.0 + bit / 2.0,
                    None => at + bit,
                };
                if !stuffed {
                    return Some(value);
                }
                if same == 5 {
                    // a stuff bit: the opposite of the five before it, and not data
                    stuff_error |= value == last;
                    (same, last) = (1, value);
                    continue;
                }
                same = if value == last { same + 1 } else { 1 };
                last = value;
                return Some(value);
            }
        };
        let mut bits = Vec::new();
        let mut take = |line: &[bool], count: usize, bits: &mut Vec<bool>| -> Option<u32> {
            let mut value = 0;
            for _ in 0..count {
                let bit = next(line, true)?;
                bits.push(bit);
                value = value << 1 | u32::from(bit);
            }
            Some(value)
        };
        let frame = (|| {
            take(&line, 1, &mut bits)?; // start of frame
            let mut id = take(&line, 11, &mut bits)?;
            let mut remote = take(&line, 1, &mut bits)? == 1;
            let extended = take(&line, 1, &mut bits)? == 1;
            if extended {
                id = id << 18 | take(&line, 18, &mut bits)?;
                remote = take(&line, 1, &mut bits)? == 1;
                take(&line, 1, &mut bits)?;
            }
            take(&line, 1, &mut bits)?;
            let length = take(&line, 4, &mut bits)?.min(8) as usize;
            let mut data = Vec::new();
            for _ in 0..if remote { 0 } else { length } {
                data.push(take(&line, 8, &mut bits)? as u8);
            }
            let crc_ok = can_crc(&bits) as u32 == take(&line, 15, &mut bits)?;
            Some((id, extended, remote, length, data, crc_ok))
        })();
        let Some((id, extended, remote, length, data, crc_ok)) = frame else {
            break;
        };
        // the delimiter and the acknowledge slot are not stuffed
        next(&line, false);
        let acknowledged = next(&line, false) == Some(false);
        let mut text = if extended {
            format!("ID {id:08X}")
        } else {
            format!("ID {id:03X}")
        };
        if remote {
            text += &format!(" remote [{length}]");
        }
        for byte in &data {
            text += &format!(" {byte:02X}");
        }
        if !crc_ok {
            text += " CRC wrong";
        }
        if !acknowledged {
            text += " (no ACK)";
        }
        let end = (at as usize).min(line.len());
        items.push(Item::new(i, end, text).failed(!crc_ok || stuff_error));
        quiet = 0;
        i = end.max(i + 1);
    }
    items
}

/// 1-Wire at standard speed (DS18B20 and the like): resets with the presence pulse, and bytes.
// shortcut: overdrive speed is not understood, its pulses are eight times shorter
pub fn one_wire(levels: &[bool], seconds_per_sample: f64) -> Vec<Item> {
    let mut items = Vec::new();
    let mut byte: (u8, u8, usize) = (0, 0, 0);
    let mut after_reset: Option<usize> = None;
    for (start, length, level) in runs(levels) {
        if level || start == 0 {
            continue;
        }
        let low = length as f64 * seconds_per_sample;
        if low > 400e-6 {
            items.push(Item::new(start, start + length, "Reset"));
            after_reset = Some(start + length);
            byte = (0, 0, 0);
        } else if let Some(reset_end) = after_reset
            .take()
            .filter(|&end| low > 50e-6 && ((start - end) as f64 * seconds_per_sample) < 100e-6)
        {
            // the device pulls the line low after a reset to say it is there
            let _ = reset_end;
            if let Some(reset) = items.last_mut() {
                reset.text += " + presence";
                reset.end = start + length;
            }
        } else {
            if byte.1 == 0 {
                byte.2 = start;
            }
            byte.0 |= u8::from(low < 30e-6) << byte.1;
            byte.1 += 1;
            if byte.1 == 8 {
                items.push(Item::byte(byte.2, start + length, byte.0));
                byte = (0, 0, 0);
            }
        }
    }
    items
}

/// The NEC code of infrared remote controls, on the output of a receiver (which is low while it
/// sees light) or the drive signal of the LED without the carrier.
pub fn nec(levels: &[bool], seconds_per_sample: f64) -> Vec<Item> {
    let Some(&idle) = levels.first() else {
        return Vec::new();
    };
    let runs = runs(levels);
    let time = |n: usize| {
        runs.get(n)
            .map_or(0.0, |run| run.1 as f64 * seconds_per_sample)
    };
    let mut items = Vec::new();
    let mut n = 1;
    while n < runs.len() {
        // a burst of 9 ms begins every code
        if runs[n].2 == idle || !(7e-3..11e-3).contains(&time(n)) {
            n += 1;
            continue;
        }
        let start = runs[n].0;
        if (1.7e-3..2.8e-3).contains(&time(n + 1)) {
            let end = runs.get(n + 2).map_or(levels.len(), |run| run.0 + run.1);
            items.push(Item::new(start, end, "Repeat"));
            n += 3;
            continue;
        }
        if !(3.5e-3..5.5e-3).contains(&time(n + 1)) || n + 2 + 64 >= runs.len() {
            n += 1;
            continue;
        }
        // 32 bits, each a short burst and a pause: a long pause is a one
        let mut bytes = [0u8; 4];
        for k in 0..32 {
            bytes[k / 8] |= u8::from(time(n + 3 + 2 * k) > 1.1e-3) << (k % 8);
        }
        let last = runs[n + 2 + 64];
        let [address, address_check, command, command_check] = bytes;
        let text = if address ^ address_check == 0xFF {
            format!("Addr {address:02X} Cmd {command:02X}")
        } else {
            // the extended form has 16 address bits and no check on them
            format!("Addr {address_check:02X}{address:02X} Cmd {command:02X}")
        };
        items.push(Item::new(start, last.0 + last.1, text).failed(command ^ command_check != 0xFF));
        n += 2 + 65;
    }
    items
}

/// WS2812 ("NeoPixel") LED strips: one colour per LED, as #RRGGBB.
pub fn ws2812(levels: &[bool], seconds_per_sample: f64) -> Vec<Item> {
    let mut items = Vec::new();
    let mut led: (u32, u8, usize) = (0, 0, 0);
    let mut previous_end = 0;
    for (start, length, level) in runs(levels) {
        if !level {
            continue;
        }
        // a pause resets the strip: the next bit is the first of the first LED
        if (start - previous_end) as f64 * seconds_per_sample > 50e-6 {
            led = (0, 0, 0);
        }
        previous_end = start + length;
        if led.1 == 0 {
            led.2 = start;
        }
        led.0 = led.0 << 1 | u32::from(length as f64 * seconds_per_sample > 0.5e-6);
        led.1 += 1;
        if led.1 == 24 {
            let [_, green, red, blue] = led.0.to_be_bytes();
            let text = format!("#{red:02X}{green:02X}{blue:02X}");
            items.push(Item::new(led.2, start + length, text));
            led = (0, 0, 0);
        }
    }
    items
}

/// The reply of a DHT11 or DHT22 humidity and temperature sensor.
pub fn dht(levels: &[bool], seconds_per_sample: f64) -> Vec<Item> {
    let runs = runs(levels);
    let time = |n: usize| runs[n].1 as f64 * seconds_per_sample;
    let mut items = Vec::new();
    let mut bits: Vec<bool> = Vec::new();
    let mut start = 0;
    for n in 1..runs.len().saturating_sub(1) {
        // a bit is 50 µs low and then high for 27 µs (zero) or 70 µs (one); the sensor
        // announces itself with 80 µs low and 80 µs high, which is neither
        if !runs[n].2 {
            continue;
        }
        let is_bit = (30e-6..75e-6).contains(&time(n - 1)) && (10e-6..100e-6).contains(&time(n));
        if !is_bit {
            bits.clear();
            continue;
        }
        if bits.is_empty() {
            start = runs[n - 1].0;
        }
        bits.push(time(n) > 48e-6);
        if bits.len() == 40 {
            let mut b = [0u8; 5];
            for (k, &bit) in bits.iter().enumerate() {
                b[k / 8] |= u8::from(bit) << (7 - k % 8);
            }
            let sum = b[..4].iter().fold(0u8, |sum, &x| sum.wrapping_add(x));
            // a DHT22 sends tenths in 16 bits, so its first byte is at most 3
            let text = if b[0] <= 3 {
                let humidity = u16::from_be_bytes([b[0], b[1]]) as f64 / 10.0;
                let size = u16::from_be_bytes([b[2] & 0x7F, b[3]]) as f64 / 10.0;
                let temperature = if b[2] & 0x80 != 0 { -size } else { size };
                format!("{humidity:.1} %RH {temperature:.1} °C")
            } else {
                format!("{}.{} %RH {}.{} °C", b[0], b[1], b[2], b[3])
            };
            items.push(Item::new(start, runs[n].0 + runs[n].1, text).failed(sum != b[4]));
            bits.clear();
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a line from (level, length in samples) pieces, with lengths that need not be
    /// whole: the edges fall where they would at that sample rate.
    #[derive(Default)]
    struct Line {
        levels: Vec<bool>,
        time: f64,
    }

    impl Line {
        fn add(&mut self, level: bool, length: f64) -> &mut Self {
            self.time += length;
            while (self.levels.len() as f64) < self.time {
                self.levels.push(level);
            }
            self
        }

        fn bits(&mut self, bits: impl IntoIterator<Item = bool>, length: f64) -> &mut Self {
            for bit in bits {
                self.add(bit, length);
            }
            self
        }
    }

    fn lsb_first(byte: u8) -> impl Iterator<Item = bool> {
        (0..8).map(move |k| byte >> k & 1 == 1)
    }

    fn msb_first(value: u32, count: usize) -> impl Iterator<Item = bool> {
        (0..count).rev().map(move |k| value >> k & 1 == 1)
    }

    fn texts(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.text.as_str()).collect()
    }

    fn bytes(items: &[Item]) -> Vec<u8> {
        items.iter().filter_map(|item| item.byte).collect()
    }

    #[test]
    fn logic_levels_ignore_noise_on_the_edges() {
        let volts = [0.0, 0.1, 1.6, 1.7, 3.3, 3.2, 1.7, 1.6, 0.1, 0.0];
        let levels = logic(&volts);
        assert_eq!(
            levels,
            [false, false, false, false, true, true, true, true, false, false]
        );
        assert_eq!(logic(&[]), Vec::<bool>::new());
    }

    fn uart_line(text: &[u8], bit: f64, parity: Parity) -> Vec<bool> {
        let mut line = Line::default();
        line.add(true, 30.0);
        for &byte in text {
            line.add(false, bit).bits(lsb_first(byte), bit);
            match parity {
                Parity::None => {}
                Parity::Even => drop(line.add(byte.count_ones() % 2 == 1, bit)),
                Parity::Odd => drop(line.add(byte.count_ones() % 2 == 0, bit)),
            }
            line.add(true, bit);
        }
        line.add(true, 30.0);
        line.levels
    }

    #[test]
    fn uart_reads_text_and_finds_the_bit_rate() {
        // 115200 baud at 1 MSa/s: 8.68 samples per bit
        let bit = 1e6 / 115200.0;
        let line = uart_line(b"Hello, owolol!", bit, Parity::None);
        assert_eq!(bit_rate(&line, 1e-6), Some(115200.0));
        let found = bit_length(&line).unwrap();
        assert!((found / bit - 1.0).abs() < 0.02, "{found}");
        let items = uart(&line, found, &Uart::default());
        assert_eq!(bytes(&items), b"Hello, owolol!");
        assert!(items.iter().all(|item| !item.error));
        // each byte spans its ten bits
        assert!((items[0].end - items[0].start) as f64 > 9.0 * bit);
    }

    #[test]
    fn uart_with_parity_and_inverted() {
        let even = Uart {
            parity: Parity::Even,
            ..Default::default()
        };
        let line = uart_line(&[0x31, 0xFE], 10.0, Parity::Even);
        let items = uart(&line, 10.0, &even);
        assert_eq!(bytes(&items), [0x31, 0xFE]);
        assert!(items.iter().all(|item| !item.error));
        // read with the wrong parity, every byte is flagged
        let odd = Uart {
            parity: Parity::Odd,
            ..Default::default()
        };
        assert!(uart(&line, 10.0, &odd).iter().all(|item| item.error));

        let inverted: Vec<bool> = uart_line(b"ok", 10.0, Parity::None)
            .iter()
            .map(|level| !level)
            .collect();
        let settings = Uart {
            inverted: true,
            ..Default::default()
        };
        assert_eq!(bytes(&uart(&inverted, 10.0, &settings)), b"ok");
    }

    #[test]
    fn uart_flags_a_missing_stop_bit() {
        // a break: the line stays low
        let mut line = Line::default();
        line.add(true, 20.0).add(false, 150.0).add(true, 50.0);
        let items = uart(&line.levels, 10.0, &Uart::default());
        assert_eq!(bytes(&items), [0x00]);
        assert!(items[0].error);
    }

    #[test]
    fn a_square_wave_has_no_bit_length_below_two_samples() {
        let fast: Vec<bool> = (0..100).map(|i| i % 2 == 0).collect();
        assert_eq!(bit_length(&fast), None);
        assert_eq!(bit_length(&[true; 50]), None);
    }

    /// Clock and data of an I2C transfer; `None` in `bytes` is a repeated start.
    fn i2c_lines(bytes: &[Option<(u8, bool)>]) -> (Vec<bool>, Vec<bool>) {
        let (mut scl, mut sda) = (Line::default(), Line::default());
        let mut both = |clock: bool, data: bool| {
            scl.add(clock, 5.0);
            sda.add(data, 5.0);
        };
        both(true, true);
        both(true, false); // start
        for byte in bytes {
            match byte {
                Some((value, ack)) => {
                    for bit in msb_first(*value as u32, 8).chain([!ack]) {
                        both(false, bit);
                        both(true, bit);
                    }
                }
                None => {
                    both(false, true);
                    both(true, true);
                    both(true, false);
                }
            }
        }
        both(false, false);
        both(true, false);
        both(true, true); // stop
        (scl.levels, sda.levels)
    }

    #[test]
    fn i2c_reads_a_register() {
        // write register 0x0F to device 0x68, then read one byte from it
        let (scl, sda) = i2c_lines(&[
            Some((0x68 << 1, true)),
            Some((0x0F, true)),
            None,
            Some((0x68 << 1 | 1, true)),
            Some((0x71, false)),
        ]);
        let items = i2c(&scl, &sda);
        assert_eq!(
            texts(&items),
            ["S", "68 W", "0F", "Sr", "68 R", "71 NAK", "P"]
        );
        assert_eq!(bytes(&items), [0x0F, 0x71]);
    }

    #[test]
    fn spi_reads_bytes_in_both_modes_and_restarts_after_a_pause() {
        let mut clock = Line::default();
        let mut data = Line::default();
        // three bits, then a pause, then two bytes: the three bits are dropped
        let stream = msb_first(0b101, 3)
            .map(Some)
            .chain([None])
            .chain(msb_first(0xA53C, 16).map(Some));
        for bit in stream {
            match bit {
                Some(bit) => {
                    // data changes on the falling edge and is read on the rising one
                    clock.add(false, 4.0).add(true, 4.0);
                    data.add(bit, 8.0);
                }
                None => {
                    clock.add(false, 60.0);
                    data.add(false, 60.0);
                }
            }
        }
        clock.add(false, 10.0);
        data.add(false, 10.0);
        let items = spi(&clock.levels, &data.levels, &Clocked::default());
        assert_eq!(bytes(&items), [0xA5, 0x3C]);

        let lsb = Clocked {
            msb_first: false,
            ..Default::default()
        };
        let items = spi(&clock.levels, &data.levels, &lsb);
        assert_eq!(bytes(&items), [0xA5, 0x3C_u8.reverse_bits()]);
    }

    #[test]
    fn ps2_reads_a_key_and_checks_the_parity() {
        let frame = |value: u8, parity: bool| {
            let (mut clock, mut data) = (Line::default(), Line::default());
            clock.add(true, 20.0);
            data.add(true, 20.0);
            let bits = [false]
                .into_iter()
                .chain(lsb_first(value))
                .chain([parity, true]);
            for bit in bits {
                // the device sets the data while the clock is high; the host reads as it falls
                data.add(bit, 8.0);
                clock.add(true, 4.0).add(false, 4.0);
            }
            clock.add(true, 20.0);
            data.add(true, 20.0);
            ps2(&clock.levels, &data.levels)
        };
        // 0x1C ("A") has three ones, so the odd parity bit is 0
        let good = frame(0x1C, false);
        assert_eq!((bytes(&good), good[0].error), (vec![0x1C], false));
        assert!(frame(0x1C, true)[0].error);
    }

    /// A CAN frame as bits on the bus (true is recessive), with stuff bits.
    fn can_frame(id: u32, extended: bool, data: &[u8]) -> Vec<bool> {
        let mut bits = vec![false];
        if extended {
            bits.extend(msb_first(id >> 18, 11));
            bits.extend([true, true]);
            bits.extend(msb_first(id, 18));
            bits.extend([false, false, false]);
        } else {
            bits.extend(msb_first(id, 11));
            bits.extend([false, false, false]);
        }
        bits.extend(msb_first(data.len() as u32, 4));
        for &byte in data {
            bits.extend(msb_first(byte as u32, 8));
        }
        let crc = can_crc(&bits);
        bits.extend(msb_first(crc as u32, 15));
        let mut stuffed = Vec::new();
        let mut same = 0;
        for bit in bits {
            if same == 5 {
                let last: bool = *stuffed.last().unwrap();
                stuffed.push(!last);
                same = 1;
            }
            same = if stuffed.last() == Some(&bit) {
                same + 1
            } else {
                1
            };
            stuffed.push(bit);
        }
        // delimiter, acknowledge (dominant: somebody heard it), delimiter, end of frame
        stuffed.extend([true, false, true]);
        stuffed.extend([true; 10]);
        stuffed
    }

    #[test]
    fn the_can_crc_matches_the_published_check_value() {
        // CRC-15/CAN of the text "123456789" is 0x059E in the catalogues of CRCs
        let bits: Vec<bool> = b"123456789"
            .iter()
            .flat_map(|&byte| msb_first(byte as u32, 8))
            .collect();
        assert_eq!(can_crc(&bits), 0x059E);
    }

    #[test]
    fn can_reads_standard_and_extended_frames() {
        // 500 kbit/s at 5 MSa/s would be 10 samples; a bit off, as a real bus is
        let bit = 10.3;
        let mut line = Line::default();
        line.add(true, 150.0);
        line.bits(can_frame(0x123, false, &[0x00, 0x00, 0xFF, 0xFF]), bit);
        line.add(true, 60.0);
        line.bits(can_frame(0x18DAF110, true, &[0x02, 0x10, 0x03]), bit);
        line.add(true, 60.0);
        let found = bit_length(&line.levels).unwrap();
        assert!((found / bit - 1.0).abs() < 0.03, "{found}");
        // as on the receive pin of a transceiver: dominant is low
        let items = can(&line.levels, found, false);
        assert_eq!(
            texts(&items),
            ["ID 123 00 00 FF FF", "ID 18DAF110 02 10 03"]
        );
        assert!(items.iter().all(|item| !item.error));

        // the same on CAN-H: dominant is high
        let high: Vec<bool> = line.levels.iter().map(|level| !level).collect();
        assert_eq!(texts(&can(&high, found, true)).len(), 2);
    }

    #[test]
    fn can_flags_a_damaged_frame() {
        let mut bits = can_frame(0x123, false, &[0x11, 0x22]);
        // a data bit flipped (well inside the frame, away from stuff bits at its start)
        bits[22] ^= true;
        let mut line = Line::default();
        line.add(true, 150.0).bits(bits, 10.0).add(true, 60.0);
        let items = can(&line.levels, 10.0, false);
        assert!(items.iter().all(|item| item.error), "{items:?}");
    }

    #[test]
    fn one_wire_reads_a_reset_and_bytes() {
        // 1 MSa/s: a sample is 1 µs
        let mut line = Line::default();
        line.add(true, 100.0).add(false, 480.0).add(true, 30.0);
        line.add(false, 120.0).add(true, 300.0); // presence
        for bit in lsb_first(0xCC).chain(lsb_first(0x44)) {
            // a one is a short low pulse, a zero a long one, in slots of 70 µs
            let low = if bit { 6.0 } else { 60.0 };
            line.add(false, low).add(true, 70.0 - low);
        }
        line.add(true, 100.0);
        let items = one_wire(&line.levels, 1e-6);
        assert_eq!(texts(&items), ["Reset + presence", "CC", "44"]);
    }

    #[test]
    fn nec_reads_a_key_and_a_repeat() {
        // 20 kSa/s: a sample is 50 µs; idle high, as a receiver gives it
        let dt = 50e-6;
        let mut line = Line::default();
        let ms = |ms: f64| ms * 1e-3 / dt;
        line.add(true, ms(5.0))
            .add(false, ms(9.0))
            .add(true, ms(4.5));
        for byte in [0x00, 0xFF, 0x45, 0xBA] {
            for bit in lsb_first(byte) {
                line.add(false, ms(0.56))
                    .add(true, ms(if bit { 1.69 } else { 0.56 }));
            }
        }
        line.add(false, ms(0.56)).add(true, ms(40.0));
        line.add(false, ms(9.0)).add(true, ms(2.25));
        line.add(false, ms(0.56)).add(true, ms(5.0));
        let items = nec(&line.levels, dt);
        assert_eq!(texts(&items), ["Addr 00 Cmd 45", "Repeat"]);
        assert!(!items[0].error);
    }

    #[test]
    fn ws2812_reads_colours() {
        // 20 MSa/s: a sample is 50 ns
        let dt = 50e-9;
        let mut line = Line::default();
        line.add(false, 2000.0);
        // green, red, blue on the wire
        for colour in [0x80FF00u32, 0x000001] {
            for bit in msb_first(colour, 24) {
                let high = if bit { 0.8e-6 } else { 0.4e-6 };
                line.add(true, high / dt).add(false, (1.25e-6 - high) / dt);
            }
        }
        line.add(false, 2000.0);
        assert_eq!(texts(&ws2812(&line.levels, dt)), ["#FF8000", "#000001"]);
    }

    #[test]
    fn dht_reads_humidity_and_temperature() {
        // 500 kSa/s: a sample is 2 µs
        let dt = 2e-6;
        let us = |us: f64| us * 1e-6 / dt;
        let reply = |bytes: [u8; 5]| {
            let mut line = Line::default();
            line.add(true, us(200.0))
                .add(false, us(80.0))
                .add(true, us(80.0));
            for byte in bytes {
                for bit in msb_first(byte as u32, 8) {
                    line.add(false, us(50.0))
                        .add(true, us(if bit { 70.0 } else { 27.0 }));
                }
            }
            line.add(false, us(50.0)).add(true, us(200.0));
            dht(&line.levels, dt)
        };
        // DHT22: 65.2 %RH and -10.1 °C, in tenths
        let items = reply([0x02, 0x8C, 0x80, 0x65, 0x73]);
        assert_eq!(texts(&items), ["65.2 %RH -10.1 °C"]);
        assert!(!items[0].error);
        // DHT11: whole numbers, and here a wrong checksum
        let items = reply([45, 0, 23, 0, 99]);
        assert_eq!(texts(&items), ["45.0 %RH 23.0 °C"]);
        assert!(items[0].error);
    }
}
