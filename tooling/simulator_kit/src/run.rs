//! A run for some simulated time, for an agent.
//!
//! It works in short slices, so that a canvas with the same design still gets
//! its frames. The slices never change the result, because only the simulation
//! decides how long its steps are.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::Result;

const SLICE: Duration = Duration::from_millis(40);
const SAMPLES: usize = 40;
/// A run that nobody went on with for this long is given up.
const LONGEST_BREAK: Duration = Duration::from_secs(1);
const LONGEST_LIMIT: f64 = 3600.;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields, bound = "W: Deserialize<'de>")]
pub struct Advance<W> {
    pub seconds: f64,
    pub from_start: bool,
    pub time_limit: f64,
    pub watch: Vec<W>,
}

impl<W> Default for Advance<W> {
    fn default() -> Self {
        Self {
            seconds: 5.,
            from_start: false,
            time_limit: 60.,
            watch: Vec::new(),
        }
    }
}

pub struct Run<W> {
    pub watch: Vec<W>,
    from: f64,
    until: f64,
    now: f64,
    every: f64,
    sample_times: Vec<f64>,
    series: Vec<Series>,
    limit: Duration,
    spent: Duration,
    slice: Instant,
    stopped: Option<String>,
}

#[derive(Clone)]
struct Series {
    last: f64,
    lowest: f64,
    highest: f64,
    area: f64,
    square_area: f64,
    samples: Vec<f64>,
}

impl<W> Run<W> {
    /// Begins a run at the time that the simulation has now.
    pub fn new(request: Advance<W>, now: f64) -> Result<Self> {
        if !request.seconds.is_finite() || request.seconds <= 0. {
            return Err("The run needs a time of more than zero seconds.".into());
        }
        if !(0. ..=LONGEST_LIMIT).contains(&request.time_limit) {
            return Err(format!(
                "The time limit is at most {LONGEST_LIMIT} seconds."
            ));
        }
        let empty = Series {
            last: 0.,
            lowest: f64::INFINITY,
            highest: f64::NEG_INFINITY,
            area: 0.,
            square_area: 0.,
            samples: Vec::new(),
        };
        Ok(Self {
            series: vec![empty; request.watch.len()],
            watch: request.watch,
            from: now,
            until: now + request.seconds,
            now,
            every: request.seconds / SAMPLES as f64,
            sample_times: Vec::new(),
            limit: Duration::from_secs_f64(request.time_limit),
            spent: Duration::ZERO,
            slice: Instant::now(),
            stopped: None,
        })
    }

    /// An error while somebody goes on with this run, because another one would
    /// take its place.
    pub fn check_is_free(&self) -> Result<()> {
        if self.slice.elapsed() < SLICE + LONGEST_BREAK {
            return Err("Another run is going on. Try again when it is done.".into());
        }
        Ok(())
    }

    /// Begins to count the time of a slice.
    pub fn begin_slice(&mut self) {
        self.slice = Instant::now();
    }

    /// Whether to go on in this slice.
    pub fn has_time(&mut self) -> bool {
        if self.is_over() {
            return false;
        }
        let elapsed = self.slice.elapsed();
        if elapsed < SLICE {
            return true;
        }
        self.spent += elapsed;
        if self.spent >= self.limit {
            let limit = self.limit.as_secs_f64();
            self.stop(format!(
                "The run took longer than its limit of {limit} seconds."
            ));
        }
        false
    }

    /// The time that is left, in seconds.
    pub fn rest(&self) -> f64 {
        self.until - self.now
    }

    pub fn is_over(&self) -> bool {
        // Many small steps do not add up to exactly the whole time.
        self.stopped.is_some() || self.rest() <= (self.until - self.from) * 1e-9
    }

    pub fn stop(&mut self, reason: String) {
        self.stopped.get_or_insert(reason);
    }

    /// Notes the watched values after a step that ended at a time.
    pub fn record(&mut self, time: f64, values: impl Iterator<Item = f64>) {
        let step = (time - self.now).max(0.);
        self.now = time;
        let next = self.from + self.every * (self.sample_times.len() + 1) as f64;
        let is_sample = time >= next - self.every * 1e-6;
        if is_sample {
            self.sample_times.push(time);
        }
        for (series, value) in self.series.iter_mut().zip(values) {
            series.last = value;
            series.lowest = series.lowest.min(value);
            series.highest = series.highest.max(value);
            series.area += value * step;
            series.square_area += value * value * step;
            if is_sample {
                series.samples.push(value);
            }
        }
    }

    /// The results of a run that is over. Each watched thing is described by an
    /// object.
    pub fn results(self, describe: impl Fn(&W) -> Value) -> Value {
        let length = self.now - self.from;
        let watched = self.watch.iter().zip(&self.series).map(|(watch, series)| {
            let mut result = describe(watch);
            if length > 0. {
                result["last"] = digits(series.last);
                result["lowest"] = digits(series.lowest);
                result["highest"] = digits(series.highest);
                result["average"] = digits(series.area / length);
                result["rms"] = digits((series.square_area / length).sqrt());
                result["samples"] = series.samples.iter().copied().map(digits).collect();
            }
            result
        });
        let watched: Vec<_> = watched.collect();
        let times = self.sample_times.iter().copied().map(digits);
        json!({
            "is_done": true,
            "is_complete": self.stopped.is_none(),
            "stopped_because": self.stopped,
            "from_time": digits(self.from),
            "to_time": digits(self.now),
            "sample_times": if watched.is_empty() { Vec::new() } else { times.collect() },
            "watched": watched,
        })
    }
}

/// Six digits, which is more than a simulation is right by.
fn digits(value: f64) -> Value {
    let rounded = format!("{value:.5e}").parse().unwrap_or(value);
    json!(rounded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_measures_over_the_simulated_time() {
        let request = Advance {
            seconds: 1.,
            watch: vec!["sine"],
            ..Advance::default()
        };
        let mut run = Run::new(request, 2.).unwrap();
        let mut steps = 0;
        while !run.is_over() {
            run.begin_slice();
            while run.has_time() {
                steps += 1;
                let time = 2. + f64::from(steps) * 1e-3;
                let value = (time * std::f64::consts::TAU).sin();
                run.record(time, [value].into_iter());
            }
        }
        assert_eq!(steps, 1000);
        let results = run.results(|name| json!({ "name": name }));
        let sine = &results["watched"][0];
        let number = |name: &str| sine[name].as_f64().unwrap();
        assert!((number("rms") - 0.5f64.sqrt()).abs() < 1e-4);
        assert!(number("average").abs() < 1e-4);
        assert!((number("highest") - 1.).abs() < 1e-4);
        assert_eq!(sine["samples"].as_array().unwrap().len(), SAMPLES);
        assert_eq!(results["to_time"], 3.);
    }

    #[test]
    fn test_gives_up_at_its_limit() {
        let request = Advance::<()> {
            time_limit: 0.,
            ..Advance::default()
        };
        let mut run = Run::new(request, 0.).unwrap();
        run.begin_slice();
        while run.has_time() {}
        assert!(run.is_over());
        assert_eq!(run.results(|_| Value::Null)["is_complete"], false);
        let backwards = Advance::<()> {
            seconds: -1.,
            ..Advance::default()
        };
        assert!(Run::new(backwards, 0.).is_err());
    }
}
