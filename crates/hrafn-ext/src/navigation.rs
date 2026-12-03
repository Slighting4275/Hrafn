//! Wait for the browser to finish a tab load.

use serde_json::Value;

pub(crate) trait ObservedTab {
    async fn snapshot(&self) -> Result<Value, String>;
    fn load_revision(&self) -> u64;
    fn now(&self) -> f64;
    async fn pause(&self, ms: i32);
}

pub(crate) async fn wait_for_load(
    tab: &impl ObservedTab,
    before_navigation: Option<u64>,
    timeout_ms: f64,
) -> Result<Value, String> {
    const UNOBSERVED_GRACE_MS: f64 = 150.0;
    const EARLY_POLL_WINDOW_MS: f64 = 250.0;
    const FAST_POLL_WINDOW_MS: f64 = 1000.0;
    let started_at = tab.now();
    let deadline = started_at + timeout_ms;
    let mut observed_load = before_navigation.is_none();
    while tab.now() < deadline {
        let revision = tab.load_revision();
        let info = tab.snapshot().await?;
        // The browser can deliver a load event while an older snapshot is in flight.
        if tab.load_revision() != revision {
            continue;
        }
        let now = tab.now();
        if now >= deadline {
            break;
        }
        let pending = info["pendingUrl"]
            .as_str()
            .is_some_and(|url| !url.is_empty());
        observed_load |= pending
            || info["status"] == "loading"
            || before_navigation.is_some_and(|before| revision != before);

        // Some actions may have no observable transition. Preserve the grace
        // period in that case so a stale complete status cannot return early.
        if !pending
            && info["status"] == "complete"
            && (observed_load || now - started_at >= UNOBSERVED_GRACE_MS)
        {
            return Ok(info);
        }

        let elapsed = now - started_at;
        let interval: f64 = if elapsed < EARLY_POLL_WINDOW_MS {
            10.0
        } else if elapsed < FAST_POLL_WINDOW_MS {
            25.0
        } else {
            100.0
        };
        let remaining = (deadline - now).max(1.0);
        tab.pause(interval.min(remaining).ceil() as i32).await;
    }
    Err("the page did not finish loading in time".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use serde_json::json;
    use std::cell::Cell;

    struct ScriptedTab {
        time: Cell<i32>,
        navigated_at: i32,
        snapshots: Vec<(i32, Value)>,
    }

    impl ObservedTab for ScriptedTab {
        async fn snapshot(&self) -> Result<Value, String> {
            let next = self
                .snapshots
                .iter()
                .rev()
                .find(|(at, _)| *at <= self.time.get())
                .unwrap();
            Ok(next.1.clone())
        }

        fn load_revision(&self) -> u64 {
            u64::from(self.time.get() >= self.navigated_at)
        }

        fn now(&self) -> f64 {
            self.time.get().into()
        }

        async fn pause(&self, ms: i32) {
            self.time.set(self.time.get() + ms);
        }
    }

    fn complete(title: &str) -> Value {
        json!({"status": "complete", "title": title})
    }

    #[test]
    fn ready_blank_tabs_and_observed_loads_return_without_a_grace_period() {
        for before in [None, Some(0)] {
            let tab = ScriptedTab {
                time: Cell::new(0),
                navigated_at: 0,
                snapshots: vec![(0, complete("ready"))],
            };
            assert_eq!(
                wait_for_load(&tab, before, 1000.0).now_or_never(),
                Some(Ok(complete("ready")))
            );
            assert_eq!(
                tab.now(),
                0.0,
                "an observed load should not wait for the old grace period"
            );
        }
    }

    #[test]
    fn quick_navigation_is_seen_before_the_first_slow_poll() {
        let tab = ScriptedTab {
            time: Cell::new(0),
            navigated_at: 1,
            snapshots: vec![
                (0, complete("previous")),
                (1, json!({"status": "loading", "title": "next"})),
                (12, complete("next")),
            ],
        };
        assert_eq!(
            wait_for_load(&tab, Some(0), 1000.0).now_or_never(),
            Some(Ok(complete("next")))
        );
        assert!(tab.now() <= 20.0, "quick navigation took {} ms", tab.now());
    }

    #[test]
    fn pending_navigation_cannot_return_the_previous_document() {
        let tab = ScriptedTab {
            time: Cell::new(0),
            navigated_at: 30,
            snapshots: vec![
                (0, complete("previous")),
                (
                    25,
                    json!({"status": "complete", "title": "previous", "pendingUrl": "http://127.0.0.1/next"}),
                ),
                (50, json!({"status": "loading", "title": "next"})),
                (75, complete("next")),
            ],
        };
        assert_eq!(
            wait_for_load(&tab, Some(0), 1000.0).now_or_never(),
            Some(Ok(complete("next")))
        );
        assert!(tab.now() < 120.0);
    }

    #[test]
    fn a_loading_event_during_a_snapshot_cannot_validate_the_old_document() {
        struct RacyTab(ScriptedTab);

        impl ObservedTab for RacyTab {
            async fn snapshot(&self) -> Result<Value, String> {
                let snapshot = self.0.snapshot().await;
                if self.0.time.get() == 0 {
                    self.0.time.set(1);
                }
                snapshot
            }

            fn load_revision(&self) -> u64 {
                self.0.load_revision()
            }

            fn now(&self) -> f64 {
                self.0.now()
            }

            async fn pause(&self, ms: i32) {
                self.0.pause(ms).await;
            }
        }

        let tab = RacyTab(ScriptedTab {
            time: Cell::new(0),
            navigated_at: 1,
            snapshots: vec![
                (0, complete("previous")),
                (1, json!({"status": "loading", "title": "next"})),
                (40, complete("next")),
            ],
        });
        assert_eq!(
            wait_for_load(&tab, Some(0), 1000.0).now_or_never(),
            Some(Ok(complete("next")))
        );
    }

    #[test]
    fn an_unobserved_navigation_keeps_a_bounded_grace_period() {
        let tab = ScriptedTab {
            time: Cell::new(0),
            navigated_at: i32::MAX,
            snapshots: vec![(0, complete("previous"))],
        };
        assert_eq!(
            wait_for_load(&tab, Some(0), 1000.0).now_or_never(),
            Some(Ok(complete("previous")))
        );
        assert_eq!(tab.now(), 150.0);
    }

    #[test]
    fn a_loading_tab_respects_the_deadline() {
        let tab = ScriptedTab {
            time: Cell::new(0),
            navigated_at: 0,
            snapshots: vec![(0, json!({"status": "loading"}))],
        };
        assert_eq!(
            wait_for_load(&tab, Some(0), 65.0).now_or_never(),
            Some(Err("the page did not finish loading in time".into()))
        );
        assert_eq!(tab.now(), 65.0);
    }
}
