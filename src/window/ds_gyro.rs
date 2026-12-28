// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// SDL measures angular velocity in radians per second. Add only to the
// look stick. Never synthesize a button, a tilt, or a shake sample.
use sdl2::{controller::GameController, sensor::SensorType};

pub(super) fn requested() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("TOUCHHLE_DS_PAD_GYRO").as_deref() == Ok("1"))
}

pub(super) fn connect(pad: &GameController) {
    if !requested() { return; }
    let gyro = SensorType::Gyroscope;
    let ready = pad.has_sensor(gyro) && pad.sensor_set_enabled(gyro, true).is_ok();
    echo!("[DSgyro] controller={} ready={}", pad.instance_id(), ready);
}

fn fine(stick: (f32, f32), yaw: f32, pitch: f32, aiming: bool) -> (f32, f32) {
    if !aiming || !yaw.is_finite() || !pitch.is_finite() { return stick; }
    let axis = |raw: f32| {
        // No accumulated angle. Keep drift and abrupt swings out of aim.
        ((raw.abs() - 0.035).max(0.0) * 0.37).min(0.58).copysign(raw)
    };
    let (dx,dy) = (axis(yaw),axis(pitch));
    let add = |old:f32,delta:f32| if delta == 0.0 { old } else { (old + delta).clamp(-1., 1.) };
    (add(stick.0,dx),add(stick.1,dy))
}

pub(super) fn active() -> bool {
    requested() && super::DS_AIM_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn sample(pad: &GameController, stick: (f32, f32)) -> Option<(f32, f32)> {
    if !active() || !pad.attached() || !pad.sensor_enabled(SensorType::Gyroscope) { return None; }
    let mut v = [0.; 3];
    pad.sensor_get_data(SensorType::Gyroscope, &mut v).ok()?;
    Some(fine(stick, -v[1], -v[0], true))
}

#[cfg(target_os = "android")]
pub(super) fn phone(stick:(f32,f32), sensor: Option<&sdl2::sensor::Sensor>, video:&sdl2::VideoSubsystem) -> (f32,f32) {
    if !active() { return stick; }
    let Some(sdl2::sensor::SensorData::Gyro([x,y,_])) = sensor.and_then(|s| s.get_data().ok()) else {return stick;};
    use sdl2::video::Orientation;
    let (yaw, pitch) = match video.display_orientation(0) {
        Orientation::LandscapeFlipped => (-x,y),
        Orientation::Portrait => (-y,-x),
        Orientation::PortraitFlipped => (y,x),
        _ => (x,-y),
    };
    fine(stick,yaw,pitch,true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_aim_drift_or_invalid_sample_preserves_stick() {
        let stick = (0.34, -0.2);
        for (x,y,aim) in [(1.,1.,false),(0.034,-0.01,true),(0.,f32::NAN,true),(f32::INFINITY,1.,true)] {
            assert_eq!(fine(stick,x,y,aim),stick);
        }
        assert_eq!(fine((0.,0.),0.,0.,true),(0.,0.));
    }
    #[test]
    fn bounded_symmetric_without_carry() {
        let a=fine((0.,0.),-1.,1.,true);
        assert!(a.0<0.0 && a.0 == -a.1);
        assert_eq!(fine((0.97,-0.98),20.,-30.,true),(1.,-1.));
        assert_eq!(fine((0.,0.),1.,1.,false),(0.,0.));
    }
}
