//! Bounded, volatile per-route counters. Count deltas only between adjacent
//! reports from the same process. Missing coverage must never look like zero load.
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

#[derive(Default, Serialize)]
struct Hour {
    start: u64,
    seconds: u64,
    requests: u64,
    failures: u64,
}
#[derive(Default)]
struct Series {
    last: (u64, u64),
    hours: VecDeque<Hour>,
}
#[derive(Default)]
pub struct History {
    last: u64,
    process: String,
    routes: HashMap<String, Series>,
}
impl History {
    pub fn update(&mut self, now: u64, s: &Value) {
        let Some(rows) = s["routes"].as_array() else {
            return;
        };
        let process = s["revision"]
            .as_str()
            .unwrap_or_default()
            .split('-')
            .next()
            .unwrap_or_default();
        let elapsed = now.saturating_sub(self.last);
        let contiguous = self.process == process && elapsed <= 10;
        let hour = now - now % 3600;
        let mut next = HashMap::with_capacity(rows.len());
        for row in rows {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let totals = (
                row["requests"].as_u64().unwrap_or(0),
                row["failures"].as_u64().unwrap_or(0),
            );
            let mut series = match self.routes.remove(id) {
                None => Series::default(),
                Some(mut prior) => {
                    prior
                        .hours
                        .retain(|h| h.start + 86400 > hour && h.start <= hour);
                    if contiguous && totals.0 >= prior.last.0 && totals.1 >= prior.last.1 {
                        if prior.hours.back().is_none_or(|h| h.start != hour) {
                            prior.hours.push_back(Hour {
                                start: hour,
                                ..Hour::default()
                            });
                        }
                        let h = prior.hours.back_mut().unwrap();
                        h.seconds += elapsed;
                        h.requests += totals.0 - prior.last.0;
                        h.failures += totals.1 - prior.last.1;
                    }
                    prior
                }
            };
            series.last = totals;
            next.insert(id.to_owned(), series);
        }
        self.last = now;
        self.process = process.to_owned();
        self.routes = next;
    }

    // The caller supplies only rows already filtered by the principal's domain grants.
    pub fn append(&self, s: &mut Value) {
        for row in s["routes"].as_array_mut().into_iter().flatten() {
            if let Some(series) = row["id"].as_str().and_then(|id| self.routes.get(id)) {
                row["hours"] = serde_json::json!(series.hours);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn deltas_skip_restarts_and_gaps() {
        let data = |revision: &str, count: u64| json!({"revision":revision,"routes":[{"id":"route","requests":count}]});
        let mut h = History::default();
        h.update(3700, &data("a-1", 30));
        h.update(3702, &data("a-2", 42));
        h.update(3704, &data("b-1", 50));
        h.update(3904, &data("b-1", 100));
        h.update(3906, &data("b-1", 102));
        assert_eq!(h.routes["route"].hours[0].requests, 14);
        assert_eq!(h.routes["route"].hours[0].seconds, 4);
        h.update(100000, &data("b-1", 150));
        assert!(h.routes["route"].hours.is_empty());
    }
}
