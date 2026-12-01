use super::head::Channel;
use arrayvec::ArrayVec;

mod data;
use crate::scaled_number::ScaledNumber;
pub use data::*;

#[derive(Debug, Default, Clone)]
pub struct Measurements {
    pub peak_to_peak: PeakToPeak,
    pub amplitude: Amplitude,
    pub average: Average,
    pub frequency: Frequency,
    pub period: Period,
    pub rise_time: RiseTime,
    pub peak_width: PeakWidth,
    // frequency is derived from period
    // trough width is derived from peak width
}

impl Measurements {
    pub const MEASUREMENT_COUNT: usize = 8;

    pub fn with_parsed(&mut self, buf: &str) {
        if let Ok(peak_to_peak) = buf.parse() {
            self.peak_to_peak = peak_to_peak;
        }
        if let Ok(amplitude) = buf.parse() {
            self.amplitude = amplitude;
        }
        if let Ok(average) = buf.parse() {
            self.average = average;
        }
        if let Ok(period) = buf.parse() {
            self.period = period;
        }
        if let Ok(rise_time) = buf.parse() {
            self.rise_time = rise_time;
        }
        if let Ok(peak_width) = buf.parse() {
            self.peak_width = peak_width;
        }
    }

    /// Newer firmware (seen on a HDS272S with V11.1.2) replies with a bare number like
    /// `8.0000e-02`, so the value belongs to the command it answers: `command_index` is the
    /// position in [`Self::channel_to_measurement_commands`]. A time of 0 means there is none.
    pub fn with_plain(&mut self, command_index: usize, value: f64) {
        let voltage = Some(ScaledNumber(value));
        let time = (value > 0.0).then_some(ScaledNumber(value));
        match command_index {
            0 => self.peak_to_peak = PeakToPeak(voltage),
            1 => self.amplitude = Amplitude(voltage),
            2 => self.average = Average(voltage),
            3 => self.period = Period(time),
            4 => self.rise_time = RiseTime(time),
            5 => self.peak_width = PeakWidth(time),
            _ => {}
        }
    }

    pub fn for_display(&self) -> ArrayVec<String, { Self::MEASUREMENT_COUNT }> {
        let mut out = ArrayVec::new();
        out.push(self.peak_to_peak.to_string());
        out.push(self.amplitude.to_string());
        out.push(Frequency(self.period.0.map(|s| ScaledNumber(s.0.powi(-1)))).to_string());
        out.push(self.period.to_string());

        out.push(self.rise_time.to_string());
        out.push(self.peak_width.to_string());

        out.push(
            TroughWidth(
                self.period
                    .0
                    .zip(self.peak_width.0)
                    .map(|(period, peak)| ScaledNumber(period.0 - peak.0)),
            )
            .to_string(),
        );

        out.push(self.average.to_string());
        out
    }

    pub fn channel_to_measurement_commands(ch: Channel) -> &'static [&'static [u8]] {
        // :MEASuremen (older FW)
        // :MEASurement (newer FW)
        if ch == Channel::Ch1 {
            &[
                b":MEAS:CH1:PKPK?",
                b":MEAS:CH1:VAMP?",
                b":MEAS:CH1:AVER?",
                b":MEAS:CH1:PER?",
                b":MEAS:CH1:RT?",
                b":MEAS:CH1:PWID?",
            ]
        } else {
            &[
                b":MEAS:CH2:PKPK?",
                b":MEAS:CH2:VAMP?",
                b":MEAS:CH2:AVER?",
                b":MEAS:CH2:PER?",
                b":MEAS:CH2:RT?",
                b":MEAS:CH2:PWID?",
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_firmware_labels_its_values() {
        let mut m = Measurements::default();
        m.with_parsed("Vpp=3.720V\n");
        m.with_parsed("T=1000.0us\n");
        m.with_parsed("RT=?\n");
        m.with_parsed("PW=garbage");
        assert_eq!(m.peak_to_peak.0, Some(ScaledNumber(3.72)));
        assert_eq!(m.period.0, Some(ScaledNumber(1000.0e-6)));
        assert_eq!(m.rise_time.0, None);
        assert_eq!(m.peak_width.0, None);
    }

    #[test]
    fn new_firmware_sends_bare_numbers_in_command_order() {
        let mut m = Measurements::default();
        for (index, value) in [8.0e-2, 7.0e-2, -1.33e-3, 1.0e-3, 0.0, 5.0e-4]
            .into_iter()
            .enumerate()
        {
            m.with_plain(index, value);
        }
        assert_eq!(m.peak_to_peak.0, Some(ScaledNumber(0.08)));
        assert_eq!(m.amplitude.0, Some(ScaledNumber(0.07)));
        assert_eq!(m.average.0, Some(ScaledNumber(-1.33e-3)));
        assert_eq!(m.period.0, Some(ScaledNumber(1.0e-3)));
        assert_eq!(m.rise_time.0, None);
        assert_eq!(m.peak_width.0, Some(ScaledNumber(5.0e-4)));
    }
}
