//! Native scrub gesture: one transaction; authored typing remains Controls' path.
use crate::{
    Id, Surface,
    binding::{BindingSink, Bindings, Scrub, gain, scrub},
};
use pm_design::Tokens;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NumberFacts {
    pub value: f64,
    pub step: f64,
    pub speed: f64,
    pub min: f64,
    pub max: f64,
    pub precision: Option<u32>,
}
impl NumberFacts {
    /// Unbounded property drag with the editor's default half-step per pixel.
    pub const PROPERTY: Self = Self {
        value: 0.,
        step: 1.,
        speed: 0.5,
        min: -f64::MAX,
        max: f64::MAX,
        precision: None,
    };

    /// Respect declared precision. Otherwise show two places for fine steps,
    /// one for values below ten and no decimal places above ten.
    pub fn text(self, value: f64) -> String {
        let mut places = self.precision.map_or(
            if self.step > 0. && self.step < 1. {
                2
            } else if value.abs() < 10. {
                1
            } else {
                0
            },
            |digits| digits as usize,
        );
        // A field without a declared precision keeps two significant digits
        // of a small value (fog density 0.002, not "0").
        if self.precision.is_none()
            && value != 0.
            && value.is_finite()
            && value.abs() * 10f64.powi(places as i32) < 10.
        {
            places = places.max(((-value.abs().log10()).ceil() as usize + 1).min(6));
        }
        let mut text = format!("{value:.places$}");
        if places > 0 && text.contains('.') {
            text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
        }
        if text == "-0" {
            text.remove(0);
        }
        text
    }
}

pub fn number_facts(node: &crate::Node) -> NumberFacts {
    let number = |key: &str, default| {
        node.props
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(default)
    };
    let defaults = NumberFacts::PROPERTY;
    NumberFacts {
        value: number("value", 0.),
        step: number("step", defaults.step),
        speed: number("speed", defaults.speed),
        min: number("min", defaults.min),
        max: number("max", defaults.max),
        precision: node
            .props
            .get("precision")
            .and_then(Value::as_u64)
            .map(|n| n.min(9) as u32),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrubEffect {
    Pending,
    CapturePointer,
    Value(f64),
    EditText,
    ReleasePointer,
}
#[derive(Debug)]
pub struct NumericScrub {
    id: Id,
    binding: String,
    origin: (f64, f64),
    number: NumberFacts,
    threshold: f64,
    active: bool,
    capture_requested: bool,
    finished: bool,
    last: Option<f64>,
}
impl NumericScrub {
    pub fn new(
        surface: &Surface,
        id: Id,
        origin: (f64, f64),
        tokens: &Tokens,
    ) -> Result<Self, String> {
        let node = surface.node(id).ok_or("missing numeric target")?;
        if node.props.get("control").and_then(Value::as_str) != Some("number")
            || node.props.get("disabled").and_then(Value::as_bool) == Some(true)
        {
            return Err("not an enabled numeric control".into());
        }
        let number = number_facts(node);
        let threshold = f64::from(tokens.metrics.drag_threshold);
        if node.props.get("value").and_then(Value::as_f64).is_none()
            || ![
                origin.0,
                origin.1,
                number.value,
                number.step,
                number.speed,
                number.min,
                number.max,
                threshold,
            ]
            .iter()
            .all(|v| v.is_finite())
            || number.step <= 0.
            || number.speed <= 0.
            || threshold < 0.
            || number.min > number.max
        {
            return Err("invalid numeric descriptor".into());
        }
        Ok(Self {
            id,
            binding: node
                .props
                .get("binding")
                .and_then(Value::as_str)
                .ok_or("missing numeric binding")?
                .into(),
            origin,
            number,
            threshold,
            active: false,
            capture_requested: false,
            finished: false,
            last: None,
        })
    }
    pub fn sample(
        &mut self,
        surface: &Surface,
        position: (f64, f64),
        shift: bool,
        alt: bool,
        bindings: &mut Bindings,
        sink: &mut impl BindingSink,
    ) -> Result<Vec<ScrubEffect>, String> {
        if self.finished {
            return Err("numeric gesture already finished".into());
        }
        if !surface.node(self.id).is_some_and(|n| {
            n.props.get("binding").and_then(Value::as_str) == Some(&self.binding)
                && n.props.get("disabled").and_then(Value::as_bool) != Some(true)
        }) {
            return Err("retired numeric descriptor; cancel original gesture".into());
        }
        let delta = (position.0 - self.origin.0, position.1 - self.origin.1);
        let value = scrub(Scrub {
            start: self.number.value,
            delta,
            step: self.number.step,
            speed: self.number.speed,
            shift,
            alt,
            bounds: (self.number.min, self.number.max),
        })?;
        if !self.active && delta.0.hypot(delta.1) < self.threshold {
            return Ok(vec![ScrubEffect::Pending]);
        }
        let mut effects = vec![];
        if !self.active {
            bindings.begin(surface, self.id, sink)?;
            self.active = true;
        }
        if self.last != Some(value) {
            bindings.write(self.id, json!(value), sink)?;
            self.last = Some(value);
            effects.push(ScrubEffect::Value(value));
        }
        if !self.capture_requested {
            self.capture_requested = true;
            effects.insert(0, ScrubEffect::CapturePointer);
        }
        Ok(effects)
    }
    /// Host executes pointer effects without a JS round trip. Failed queue writes
    /// leave the gesture retryable. On retire/disable use cancel before reconcile.
    pub fn finish(
        &mut self,
        cancel: bool,
        bindings: &mut Bindings,
        sink: &mut impl BindingSink,
    ) -> Result<Vec<ScrubEffect>, String> {
        if self.finished {
            return Ok(vec![]);
        }
        if self.active {
            bindings.finish(self.id, cancel, sink)?;
            self.active = false;
            self.finished = true;
            Ok(vec![ScrubEffect::ReleasePointer])
        } else {
            self.finished = true;
            Ok(if cancel {
                vec![]
            } else {
                vec![ScrubEffect::EditText]
            })
        }
    }
}
/// Electron horizontal-scrub.ts: pixel gain, dominant-axis admission and 300ms rest.
/// Values accumulate without rounding so fractional trackpad samples are preserved.
#[derive(Debug)]
pub struct HorizontalScrub {
    pub current: f64,
    pub active: bool,
}
impl HorizontalScrub {
    pub fn new(value: f64) -> Self {
        Self {
            current: value,
            active: false,
        }
    }
    pub fn accepts(&self, dx: f64, dy: f64, control: bool) -> bool {
        !control
            && dx.is_finite()
            && dy.is_finite()
            && (self.active || (dx != 0. && dx.abs() > dy.abs()))
    }
    pub fn sample(
        &mut self,
        dx: f64,
        step: f64,
        speed: f64,
        shift: bool,
        alt: bool,
        bounds: (f64, f64),
    ) -> f64 {
        self.active = true;
        self.current =
            (self.current + dx * 0.25 * step * speed * gain(shift, alt)).clamp(bounds.0, bounds.1);
        let scaled = self.current * 10_000.;
        if scaled.is_finite() {
            scaled.round() / 10_000.
        } else {
            self.current
        }
    }
}
pub const HORIZONTAL_SCRUB_REST: std::time::Duration = std::time::Duration::from_millis(300);

#[cfg(test)]
mod horizontal_scrub_tests {
    use super::*;
    #[test]
    fn electron_pixel_gain_modifiers_and_fractional_accumulation() {
        for (shift, alt, expected) in [
            (false, false, 3.),
            (true, false, 30.),
            (false, true, 0.3),
            (true, true, 30.),
        ] {
            let mut w = HorizontalScrub::new(0.);
            assert_eq!(w.sample(24., 1., 0.5, shift, alt, (-100., 100.)), expected);
        }
        let mut w = HorizontalScrub::new(0.);
        for _ in 0..100 {
            w.sample(0.001, 1., 0.5, false, false, (-100., 100.));
        }
        assert!((w.current - 0.0125).abs() < 1e-10);
    }
    #[test]
    fn vertical_scroll_hands_off_until_horizontal_intent() {
        let mut w = HorizontalScrub::new(0.);
        assert!(!w.accepts(0., 20., false));
        assert!(!w.accepts(2., 20., false));
        assert!(!w.accepts(20., 20., false));
        assert!(!w.accepts(20., 0., true));
        assert!(w.accepts(20., 2., false));
        w.sample(20., 1., 0.5, false, false, (-100., 100.));
        assert!(w.accepts(0., 20., false));
    }
    #[test]
    fn clamp_accumulator_before_reversing_and_keep_angles_unwrapped() {
        let mut w = HorizontalScrub::new(99.);
        assert_eq!(w.sample(100., 1., 0.5, false, false, (0., 100.)), 100.);
        assert_eq!(w.sample(-8., 1., 0.5, false, false, (0., 100.)), 99.);
        let mut angle = HorizontalScrub::new(359.);
        assert_eq!(
            angle.sample(24., 1., 0.5, false, false, (-f64::MAX, f64::MAX)),
            362.
        );
    }
}

/// Horizontal mouse travel. Accumulate each segment at the speed in effect
/// when it arrives, including the segment that crosses the drag threshold.
#[derive(Clone, Debug)]
pub struct NumericMotion {
    previous_x: f64,
    travel: f64,
    active: bool,
    current: f64,
}

impl NumericMotion {
    pub fn new(x: f64, value: f64) -> Self {
        Self {
            previous_x: x,
            travel: 0.,
            active: false,
            current: value,
        }
    }

    /// Pointer lock reports relative motion beyond the screen edges.
    /// The absolute position stays parked until ordinary events resume.
    pub fn sample(
        &mut self,
        x: f64,
        relative: Option<f64>,
        threshold: f64,
        number: NumberFacts,
        shift: bool,
        alt: bool,
    ) -> Option<f64> {
        let delta = match relative {
            Some(delta) => delta,
            None if x.is_finite() => {
                let delta = x - self.previous_x;
                self.previous_x = x;
                delta
            }
            None => return None,
        };
        let NumberFacts {
            step,
            speed,
            min,
            max,
            ..
        } = number;
        if !delta.is_finite() {
            return None;
        }
        self.travel += delta;
        self.current = (self.current + delta * step * speed * gain(shift, alt)).clamp(min, max);
        self.active |= self.travel.abs() >= threshold;
        let scaled = self.current * 1000.;
        self.active.then(|| {
            if scaled.is_finite() {
                (scaled.round() / 1000.).clamp(min, max)
            } else {
                self.current
            }
        })
    }
}

#[cfg(test)]
mod numeric_motion_tests {
    use super::*;

    fn sample(motion: &mut NumericMotion, x: f64, shift: bool, alt: bool) -> Option<f64> {
        motion.sample(
            x,
            None,
            3.,
            NumberFacts {
                min: -100.,
                max: 100.,
                ..NumberFacts::PROPERTY
            },
            shift,
            alt,
        )
    }

    #[test]
    fn horizontal_threshold_decides_once_in_either_direction() {
        for direction in [-1., 1.] {
            let mut motion = NumericMotion::new(20., 0.);
            assert_eq!(sample(&mut motion, 20., false, false), None);
            assert_eq!(
                sample(&mut motion, 20. + direction * 2., false, false),
                None
            );
            assert_eq!(
                sample(&mut motion, 20. + direction * 3., false, false),
                Some(direction * 1.5)
            );
            assert_eq!(
                sample(&mut motion, 20. + direction * 5., false, false),
                Some(direction * 2.5)
            );
            assert_eq!(sample(&mut motion, 20., false, false), Some(0.));
        }
    }

    #[test]
    fn modifiers_change_only_the_speed_of_new_travel() {
        let mut motion = NumericMotion::new(0., 0.);
        assert_eq!(sample(&mut motion, 2., false, false), None);
        assert_eq!(sample(&mut motion, 4., true, false), Some(11.));
        assert_eq!(sample(&mut motion, 4., false, true), Some(11.));
        assert_eq!(sample(&mut motion, 8., false, true), Some(11.2));
        assert_eq!(sample(&mut motion, 8., false, false), Some(11.2));
        assert_eq!(sample(&mut motion, 12., false, false), Some(13.2));
    }

    #[test]
    fn sample_delta_accumulates_without_screen_bounds() {
        let mut motion = NumericMotion::new(1440., 0.);
        assert_eq!(
            motion.sample(1444., None, 3., NumberFacts::PROPERTY, false, false),
            Some(2.)
        );
        // Pointer locked at screen edge: repeated relative deltas keep advancing.
        for _ in 0..10 {
            motion.sample(1444., Some(200.), 3., NumberFacts::PROPERTY, false, false);
        }
        assert_eq!(
            motion.sample(1444., Some(0.), 3., NumberFacts::PROPERTY, false, false),
            Some(1002.)
        );
        // Fine modifier applies only to new relative motion.
        assert_eq!(
            motion.sample(1444., Some(-100.), 3., NumberFacts::PROPERTY, false, true),
            Some(997.)
        );
    }
}
