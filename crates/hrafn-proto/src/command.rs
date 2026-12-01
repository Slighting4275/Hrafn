//! Shared wire arguments for pointer actions and waits.

use serde_json::{Value, json};

const DEFAULT_TIMEOUT_MS: f64 = 15_000.0;

pub struct TargetPoint<'a> {
    target_key: &'static str,
    target: Option<&'a str>,
    coordinates: Option<&'a [Value]>,
}

impl<'a> TargetPoint<'a> {
    pub fn decode(args: &'a Value, target_key: &'static str, coordinate_key: &str) -> Self {
        Self {
            target_key,
            target: args[target_key].as_str(),
            coordinates: args[coordinate_key].as_array().map(Vec::as_slice),
        }
    }

    pub fn coordinates(&self) -> Result<Option<[f64; 2]>, String> {
        let Some(at) = self.coordinates else {
            return Ok(None);
        };
        let x = at.first().and_then(Value::as_f64).ok_or("bad x")?;
        let y = at.get(1).and_then(Value::as_f64).ok_or("bad y")?;
        Ok(Some([x, y]))
    }

    pub fn target(&self) -> Result<&'a str, String> {
        self.target.ok_or_else(|| format!("missing `{}`", self.target_key))
    }
}

pub struct Click<'a> {
    pub point: TargetPoint<'a>,
    count: u64,
    pub button: &'a str,
}

impl<'a> Click<'a> {
    pub const NAME: &'static str = "click";
    pub const LEFT: &'static str = "left";
    const SINGLE: u64 = 1;

    pub fn decode(args: &'a Value) -> Self {
        Self {
            point: TargetPoint::decode(args, "target", "at"),
            count: args["count"].as_u64().unwrap_or(Self::SINGLE),
            button: args["button"].as_str().unwrap_or(Self::LEFT),
        }
    }

    pub fn args(target: Option<&str>, at: Option<[f64; 2]>, count: u64, button: &str) -> Value {
        json!({"target": target, "at": at, "count": count, "button": button})
    }

    pub fn at(point: [f64; 2]) -> Value {
        Self::args(None, Some(point), Self::SINGLE, Self::LEFT)
    }

    pub fn on(target: &str) -> Value {
        Self::args(Some(target), None, Self::SINGLE, Self::LEFT)
    }

    pub fn count(&self) -> u32 {
        self.count.clamp(1, 3) as u32
    }

    pub fn is_single_left(&self) -> bool {
        self.button == Self::LEFT && self.count() == Self::SINGLE as u32
    }

    pub fn allows_css_fallback(&self) -> bool {
        self.point.coordinates.is_none() && self.button == Self::LEFT && self.count == Self::SINGLE
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition<'a> {
    Selector(&'a str),
    Text(&'a str),
}

impl<'a> Condition<'a> {
    fn fields(self) -> (Option<&'a str>, Option<&'a str>) {
        match self {
            Self::Selector(selector) => (Some(selector), None),
            Self::Text(text) => (None, Some(text)),
        }
    }
}

pub struct WaitFor<'a> {
    pub condition: Condition<'a>,
    pub gone: bool,
    pub timeout_ms: f64,
}

impl<'a> WaitFor<'a> {
    pub const NAME: &'static str = "wait_for";

    pub fn decode(args: &'a Value) -> Result<Self, String> {
        let condition = match (args["selector"].as_str(), args["text"].as_str()) {
            (Some(selector), _) => Condition::Selector(selector),
            (None, Some(text)) => Condition::Text(text),
            _ => return Err("give a selector or --text".into()),
        };
        Ok(Self {
            condition,
            gone: args["gone"].as_bool().unwrap_or(false),
            timeout_ms: args["timeout_ms"].as_f64().unwrap_or(DEFAULT_TIMEOUT_MS),
        })
    }

    pub fn args(condition: Condition<'_>, gone: bool, timeout_ms: Option<u64>) -> Value {
        let (selector, text) = condition.fields();
        json!({"selector": selector, "text": text, "gone": gone, "timeout_ms": timeout_ms})
    }

    pub fn probe_args(&self) -> Value {
        let (selector, text) = self.condition.fields();
        json!({"selector": selector, "text": text})
    }
}

pub struct WaitStable {
    pub quiet_ms: f64,
    pub timeout_ms: f64,
}

impl WaitStable {
    pub const NAME: &'static str = "wait_stable";

    pub fn decode(args: &Value) -> Self {
        Self {
            quiet_ms: args["quiet_ms"].as_f64().unwrap_or(500.0).max(0.0),
            timeout_ms: args["timeout_ms"].as_f64().unwrap_or(DEFAULT_TIMEOUT_MS),
        }
    }

    pub fn args(quiet_ms: Option<u64>, timeout_ms: Option<u64>) -> Value {
        json!({"quiet_ms": quiet_ms, "timeout_ms": timeout_ms})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Request;

    fn round_trip(cmd: &str, args: Value) -> Request {
        let request = Request {
            id: 1,
            cmd: cmd.into(),
            args,
            tab: None,
        };
        serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap()
    }

    #[test]
    fn click_preserves_defaults_for_legacy_wire_payloads() {
        for args in [
            json!({"at": [10, 20]}),
            json!({"at": [10, 20], "count": null, "button": null}),
            Click::at([10.0, 20.0]),
        ] {
            let request = round_trip(Click::NAME, args);
            let click = Click::decode(&request.args);
            assert_eq!(click.point.coordinates().unwrap(), Some([10.0, 20.0]));
            assert!(click.is_single_left());
            assert!(!click.allows_css_fallback());
        }
        let request = round_trip(Click::NAME, json!({"at": [10, "bad"]}));
        assert_eq!(Click::decode(&request.args).point.coordinates(), Err("bad y".into()));
        let request = round_trip(Click::NAME, Click::on("#go"));
        assert!(Click::decode(&request.args).allows_css_fallback());
    }

    #[test]
    fn wait_preserves_legacy_defaults_and_selector_precedence() {
        let request = round_trip(
            WaitFor::NAME,
            json!({"selector": "#done", "text": "new", "gone": null, "timeout_ms": null}),
        );
        let wait = WaitFor::decode(&request.args).unwrap();
        assert_eq!(wait.condition, Condition::Selector("#done"));
        assert_eq!(
            wait.probe_args(),
            json!({"selector": "#done", "text": null})
        );
        assert!(!wait.gone);
        assert_eq!(wait.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert!(WaitFor::decode(&json!({"selector": null})).is_err());

        let request = round_trip(
            WaitFor::NAME,
            WaitFor::args(Condition::Text("done"), true, Some(250)),
        );
        let wait = WaitFor::decode(&request.args).unwrap();
        assert_eq!(wait.condition, Condition::Text("done"));
        assert!(wait.gone);
        assert_eq!(wait.timeout_ms, 250.0);

        let request = round_trip(
            WaitStable::NAME,
            json!({"quiet_ms": -1, "timeout_ms": null}),
        );
        let wait = WaitStable::decode(&request.args);
        assert_eq!(wait.quiet_ms, 0.0);
        assert_eq!(wait.timeout_ms, DEFAULT_TIMEOUT_MS);
    }
}
