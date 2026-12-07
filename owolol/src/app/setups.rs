//! Saved set-ups: the scales, positions and trigger settings under a name.

use owowon::{
    data::{
        head::{
            Channel, ChannelCoupling, DataHeader, MemoryDepth, SampleType, TriggerCoupling,
            TriggerEdge, TriggerSweep,
        },
        units::{ProbeAttenuation, Time, Voltage},
    },
    OscilloscopeCommand,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ChannelSetup {
    on: bool,
    /// 0 = DC, 1 = AC, 2 = ground
    coupling: u8,
    probe: u32,
    /// volts per division, without the probe
    scale: f64,
    /// screen units
    offset: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Setup {
    pub name: String,
    time_base: f64,
    h_offset: i64,
    channels: [ChannelSetup; 2],
    trigger_on_ch2: bool,
    trigger_level: f64,
    trigger_falling: bool,
    trigger_ac: bool,
    /// 0 = auto, 1 = normal, 2 = single
    trigger_sweep: u8,
    peak_detect: bool,
    depth_8k: bool,
}

impl Setup {
    pub fn of(name: String, head: &DataHeader) -> Self {
        let trigger = &head.trigger.items;
        Self {
            name,
            time_base: head.time_base.scale.0,
            h_offset: head.time_base.h_offset,
            channels: head.channels.map(|channel| ChannelSetup {
                on: channel.display.into(),
                coupling: match channel.coupling {
                    ChannelCoupling::Dc => 0,
                    ChannelCoupling::Ac => 1,
                    ChannelCoupling::Gnd => 2,
                },
                probe: channel.probe.0,
                scale: channel.scale.0,
                offset: channel.offset,
            }),
            trigger_on_ch2: trigger.channel == Channel::Ch2,
            trigger_level: trigger.level.0,
            trigger_falling: trigger.edge == TriggerEdge::Falling,
            trigger_ac: trigger.coupling == TriggerCoupling::Ac,
            trigger_sweep: match trigger.sweep {
                TriggerSweep::Auto => 0,
                TriggerSweep::Normal => 1,
                TriggerSweep::Single => 2,
            },
            peak_detect: head.sample.sample_type == SampleType::Peak,
            depth_8k: head.sample.depmem == MemoryDepth::EightK,
        }
    }

    /// What to send to the oscilloscope to get this set-up back.
    pub fn commands(&self) -> Vec<OscilloscopeCommand> {
        use OscilloscopeCommand::*;
        let divisions = |units: i64| units as f64 / owowon::consts::GRID_DIV_SIZE;
        let mut commands = vec![
            SetAcquisitionMode(if self.peak_detect {
                SampleType::Peak
            } else {
                SampleType::Sample
            }),
            SetAcquisitionDepth(if self.depth_8k {
                MemoryDepth::EightK
            } else {
                MemoryDepth::FourK
            }),
            SetTimeScale(Time(self.time_base)),
            SetHorizontalOffset(divisions(self.h_offset)),
        ];
        for (channel, setup) in [Channel::Ch1, Channel::Ch2].into_iter().zip(&self.channels) {
            commands.extend([
                SetChannelDisplay(channel, setup.on.into()),
                SetChannelCoupling(
                    channel,
                    match setup.coupling {
                        1 => ChannelCoupling::Ac,
                        2 => ChannelCoupling::Gnd,
                        _ => ChannelCoupling::Dc,
                    },
                ),
                // the probe first: the scale is sent as what the screen shows with it
                SetChannelAttenuation(channel, ProbeAttenuation(setup.probe)),
                SetChannelVScale(channel, Voltage(setup.scale * setup.probe as f64)),
                SetChannelVOffset(channel, divisions(setup.offset)),
            ]);
        }
        commands.extend([
            SetTriggerSource(if self.trigger_on_ch2 {
                Channel::Ch2
            } else {
                Channel::Ch1
            }),
            SetTriggerEdge(if self.trigger_falling {
                TriggerEdge::Falling
            } else {
                TriggerEdge::Rising
            }),
            SetTriggerCoupling(if self.trigger_ac {
                TriggerCoupling::Ac
            } else {
                TriggerCoupling::Dc
            }),
            SetTriggerSweep(match self.trigger_sweep {
                1 => TriggerSweep::Normal,
                2 => TriggerSweep::Single,
                _ => TriggerSweep::Auto,
            }),
            // last: the oscilloscope keeps the level within the screen of the scale at that time
            SetTriggerLevel(Voltage(self.trigger_level)),
        ]);
        commands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_brings_the_settings_back() {
        let mut head = DataHeader::default();
        head.time_base.scale = Time(2e-3);
        head.time_base.h_offset = -50;
        head.channels[1].scale = Voltage(0.5);
        head.channels[1].probe = ProbeAttenuation(10);
        head.channels[1].offset = 75;
        head.channels[1].coupling = ChannelCoupling::Ac;
        head.trigger.items.channel = Channel::Ch2;
        head.trigger.items.level = Voltage(1.5);
        head.trigger.items.edge = TriggerEdge::Falling;
        head.trigger.items.sweep = TriggerSweep::Normal;
        head.sample.sample_type = SampleType::Peak;
        let setup = Setup::of("test".into(), &head);

        // applied to other settings, it gives the saved ones again
        let mut restored = DataHeader::default();
        restored.channels[1].probe = ProbeAttenuation(1);
        for command in setup.commands() {
            command.apply_to(&mut restored);
        }
        assert_eq!(Setup::of("test".into(), &restored), setup);
        assert_eq!(restored.channels[1].scale, Voltage(0.5));
        assert_eq!(restored.time_base.h_offset, -50);
    }
}
