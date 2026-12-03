//! Tracks a submitted ChatGPT message from the composer to a settled answer.

use std::time::{Duration, Instant};

const COMPOSER_PAUSE: Duration = Duration::from_millis(300);
const EARLY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const EARLY_POLL_WINDOW: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(400);
const QUIET_PERIOD: Duration = Duration::from_millis(1200);

pub(crate) struct Observation {
    pub(crate) logged_in: bool,
    pub(crate) generating: bool,
    pub(crate) assistant_count: i64,
    pub(crate) text: String,
}

pub(crate) trait Conversation {
    fn wait_for_composer(&self) -> Result<(), String>;
    fn observe(&self) -> Result<Observation, String>;
    fn type_prompt(&self, prompt: &str) -> Result<(), String>;
    fn submit(&self) -> Result<(), String>;
}

pub(crate) trait Clock {
    fn elapsed(&self) -> Duration;
    fn pause(&self, duration: Duration);
}

pub(crate) struct RealClock(Instant);

impl RealClock {
    pub(crate) fn start() -> Self {
        Self(Instant::now())
    }
}

impl Clock for RealClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn pause(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

pub(crate) fn send(
    page: &impl Conversation,
    clock: &impl Clock,
    prompt: &str,
    timeout: Duration,
    mut progress: Option<&mut dyn FnMut(&str)>,
) -> Result<String, String> {
    page.wait_for_composer()
        .map_err(|_| "no ChatGPT message box on the page (are you signed in?)".to_owned())?;
    let before = page.observe()?;
    if !before.logged_in {
        return Err("ChatGPT is not signed in in this browser".into());
    }
    if before.generating {
        return Err("ChatGPT is still answering. Wait or run `hrafn chatgpt stop`.".into());
    }

    page.type_prompt(prompt)?;
    clock.pause(COMPOSER_PAUSE);
    page.submit()?;

    let started = clock.elapsed();
    let mut last_text = String::new();
    let mut last_changed = started;
    let mut quiet_until: Option<Duration> = None;
    let mut streamed = String::new();
    loop {
        let now = clock.elapsed();
        let elapsed = now - started;
        let remaining = timeout.saturating_sub(elapsed);
        if remaining.is_zero() {
            return Err(format!(
                "no complete answer after {}s (the partial answer is in `hrafn chatgpt read`)",
                timeout.as_secs()
            ));
        }
        let interval = if elapsed < EARLY_POLL_WINDOW {
            EARLY_POLL_INTERVAL
        } else {
            POLL_INTERVAL
        };
        let pause = quiet_until
            .map(|deadline| interval.min(deadline.saturating_sub(now)))
            .unwrap_or(interval);
        clock.pause(remaining.min(pause));

        let observed = page.observe()?;
        if observed.assistant_count <= before.assistant_count {
            quiet_until = None;
            continue;
        }
        let text = observed.text;
        // Send only append-only progress to the CLI. The outcome can still
        // include earlier text that the page rewrote between observations.
        if let Some(emit) = progress.as_mut()
            && let Some(suffix) = text.strip_prefix(&streamed)
            && !suffix.is_empty()
        {
            emit(suffix);
            streamed.clone_from(&text);
        }

        let now = clock.elapsed();
        if text != last_text {
            last_text = text;
            last_changed = now;
        }
        quiet_until =
            (!observed.generating && !last_text.is_empty()).then_some(last_changed + QUIET_PERIOD);
        if quiet_until.is_some_and(|deadline| now >= deadline) {
            return Ok(last_text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    #[derive(Default)]
    struct ManualClock(Cell<Duration>);

    impl Clock for ManualClock {
        fn elapsed(&self) -> Duration {
            self.0.get()
        }

        fn pause(&self, duration: Duration) {
            self.0.set(self.0.get() + duration);
        }
    }

    struct Script {
        observations: RefCell<VecDeque<Observation>>,
        calls: RefCell<Vec<&'static str>>,
        submit_error: Option<&'static str>,
    }

    impl Script {
        fn new(observations: impl IntoIterator<Item = Observation>) -> Self {
            Self {
                observations: RefCell::new(observations.into_iter().collect()),
                calls: RefCell::default(),
                submit_error: None,
            }
        }
    }

    impl Conversation for Script {
        fn wait_for_composer(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("wait");
            Ok(())
        }

        fn observe(&self) -> Result<Observation, String> {
            self.calls.borrow_mut().push("observe");
            Ok(self
                .observations
                .borrow_mut()
                .pop_front()
                .expect("unexpected page observation"))
        }

        fn type_prompt(&self, prompt: &str) -> Result<(), String> {
            assert_eq!(prompt, "fixture prompt");
            self.calls.borrow_mut().push("type");
            Ok(())
        }

        fn submit(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("submit");
            self.submit_error.map_or(Ok(()), |error| Err(error.into()))
        }
    }

    fn answer(assistant_count: i64, generating: bool, text: &str) -> Observation {
        Observation {
            logged_in: true,
            generating,
            assistant_count,
            text: text.into(),
        }
    }

    #[test]
    fn composing_is_skipped_while_the_page_is_already_answering() {
        let page = Script::new([answer(1, true, "previous")]);
        let result = send(
            &page,
            &ManualClock::default(),
            "fixture prompt",
            Duration::from_secs(5),
            None,
        );
        assert!(result.unwrap_err().contains("still answering"));
        assert_eq!(*page.calls.borrow(), ["wait", "observe"]);
    }

    #[test]
    fn streams_a_ready_answer_promptly_and_wakes_at_the_quiet_deadline() {
        let page = Script::new(
            [answer(0, false, "")]
                .into_iter()
                .chain(std::iter::repeat_with(|| answer(1, false, "Complete")).take(20)),
        );
        let clock = ManualClock::default();
        let mut streamed_at = None;
        let result = send(
            &page,
            &clock,
            "fixture prompt",
            Duration::from_secs(5),
            Some(&mut |chunk| {
                assert_eq!(chunk, "Complete");
                assert!(streamed_at.replace(clock.elapsed()).is_none());
            }),
        );
        assert_eq!(result.unwrap(), "Complete");
        let streamed_at = streamed_at.unwrap();
        assert_eq!(streamed_at - COMPOSER_PAUSE, Duration::from_millis(100));
        assert_eq!(clock.elapsed() - streamed_at, QUIET_PERIOD);
    }

    #[test]
    fn waits_for_a_new_answer_and_returns_the_rewritten_final_text() {
        let page = Script::new(
            [
                answer(1, false, "previous"),
                answer(1, false, "previous"),
                answer(2, true, "Draft"),
                answer(2, true, "Draft text"),
                answer(2, false, "Final ✨"),
            ]
            .into_iter()
            .chain(std::iter::repeat_with(|| answer(2, false, "Final ✨")).take(8)),
        );
        let clock = ManualClock::default();
        let mut chunks = Vec::new();
        let result = send(
            &page,
            &clock,
            "fixture prompt",
            Duration::from_secs(5),
            Some(&mut |chunk| chunks.push(chunk.to_owned())),
        );
        assert_eq!(result.unwrap(), "Final ✨");
        assert_eq!(chunks, ["Draft", " text"]);
        assert_eq!(
            clock.elapsed(),
            COMPOSER_PAUSE + EARLY_POLL_INTERVAL * 4 + QUIET_PERIOD
        );
        assert!(page.observations.borrow().is_empty());
    }

    #[test]
    fn times_out_without_a_new_answer_and_never_resubmits() {
        let page = Script::new(std::iter::repeat_with(|| answer(1, false, "previous")).take(8));
        let clock = ManualClock::default();
        let timeout = Duration::from_millis(650);
        let result = send(&page, &clock, "fixture prompt", timeout, None);
        assert!(result.unwrap_err().contains("no complete answer"));
        assert_eq!(clock.elapsed(), COMPOSER_PAUSE + timeout);
        let calls = page.calls.borrow();
        assert_eq!(&calls[..4], ["wait", "observe", "type", "submit"]);
        assert_eq!(&calls[4..], ["observe"; 7]);
    }

    #[test]
    fn reports_an_uncertain_submission_without_trying_again() {
        let mut page = Script::new([answer(0, false, "")]);
        page.submit_error = Some("click outcome could not be confirmed");
        let result = send(
            &page,
            &ManualClock::default(),
            "fixture prompt",
            Duration::from_secs(5),
            None,
        );
        assert_eq!(result, Err("click outcome could not be confirmed".into()));
        assert_eq!(*page.calls.borrow(), ["wait", "observe", "type", "submit"]);
    }
}
