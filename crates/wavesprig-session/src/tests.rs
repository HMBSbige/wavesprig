use std::time::Duration;

use wavesprig_core::OutputLayout;
use wavesprig_settings::{LimiterSettings, RouteSettings, VolumeFollow};

use crate::control::follow_gain;
use crate::{MixGains, mix_config};
use wavesprig_win::VolumeLevel;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-5
}

#[test]
fn route_settings_convert_to_mix_config() {
    let route = RouteSettings {
        output_layout: OutputLayout::Surround51,
        center_gain_db: -6.0,
        surround_gain_db: 0.0,
        lfe_gain_db: Some(-20.0),
        output_gain_db: 6.0,
        limiter: LimiterSettings {
            enabled: false,
            ceiling_db: -3.0,
        },
        latency_ms: 80,
        volume_follow: VolumeFollow::Mute,
    };
    let mix = mix_config(&route);
    assert_eq!(mix.layout, OutputLayout::Surround51);
    assert_eq!(mix.gains.front, MixGains::default().front);
    assert!(close(mix.gains.center, 0.501_187));
    assert!(close(mix.gains.surround, 1.0));
    assert!(close(mix.gains.lfe, 0.1));
    assert!(close(mix.output_gain, 1.995_262));
    assert!(!mix.limiter);
    assert!(close(mix.ceiling, 0.707_946));
    assert_eq!(mix.latency, Duration::from_millis(80));

    assert_eq!(
        mix_config(&RouteSettings {
            lfe_gain_db: None,
            ..route
        })
        .gains
        .lfe,
        0.0
    );
}

#[test]
fn volume_follow_uses_db_relative_to_range_top() {
    use VolumeFollow::{Ignore, Mute, MuteAndVolume};
    let level = |db, max_db, muted| Some(VolumeLevel { db, max_db, muted });
    for (mode, input, gain) in [
        (Ignore, level(-20.0, 0.0, true), 1.0),
        (Mute, level(-20.0, 0.0, false), 1.0),
        (Mute, level(-20.0, 0.0, true), 0.0),
        (MuteAndVolume, level(-20.0, 0.0, true), 0.0),
        (MuteAndVolume, level(-20.0, 0.0, false), 0.1),
        (MuteAndVolume, level(12.0, 12.0, false), 1.0),
        (MuteAndVolume, level(6.0, 12.0, false), 0.501_187),
        (MuteAndVolume, None, 1.0),
    ] {
        assert!(close(follow_gain(mode, input), gain), "{mode:?} {input:?}");
    }
}
