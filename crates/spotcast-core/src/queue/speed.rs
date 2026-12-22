//! How fast the queue really works, measured from the jobs it has finished, so that the time
//! left can be estimated.
//!
//! Pure: the caller times the work and passes the durations in, and nothing here reads a
//! clock. Only time spent working or resting is recorded, never idle time, so a long gap
//! with no work changes nothing. On battery the rest counts, because the wall-clock speed
//! is what the user sees.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use crate::jobs::JobKind;

/// The estimate looks at the last this much work...
pub const WINDOW_WORK: Duration = Duration::from_secs(5 * 60);
/// ...or the last this many jobs, whichever is less.
pub const WINDOW_JOBS: u64 = 500;
/// No estimate until this many jobs of a kind have finished since start.
pub const MIN_FINISHED: u64 = 20;

#[derive(Debug, Clone, Copy)]
struct Sample {
    jobs: u64,
    work: Duration,
}

/// The measured speed of one kind of job.
#[derive(Debug, Default, Clone)]
pub struct Speed {
    /// Batches in the window, oldest first.
    samples: VecDeque<Sample>,
    jobs: u64,
    work: Duration,
    /// Jobs finished since start. Not limited by the window.
    finished: u64,
}

impl Speed {
    /// Records a batch of `jobs` jobs that took `work` of wall-clock time.
    pub fn record(&mut self, jobs: u64, work: Duration) {
        if jobs == 0 {
            return;
        }
        self.samples.push_back(Sample { jobs, work });
        self.jobs += jobs;
        self.work += work;
        self.finished += jobs;
        self.trim();
    }

    /// Adds time spent resting after the last recorded batch.
    pub fn add_rest(&mut self, rest: Duration) {
        if let Some(last) = self.samples.back_mut() {
            last.work += rest;
            self.work += rest;
            self.trim();
        }
    }

    /// Records time spent on work that finished no job, such as a run that stopped early.
    /// The time counts towards the speed, the job count does not change.
    pub fn record_time(&mut self, work: Duration) {
        if work.is_zero() {
            return;
        }
        self.samples.push_back(Sample { jobs: 0, work });
        self.work += work;
        self.trim();
    }

    pub fn finished(&self) -> u64 {
        self.finished
    }

    /// Seconds for `left` more jobs at the measured speed, rounded up. None until
    /// `MIN_FINISHED` jobs have finished, when nothing is measured, or when nothing is left.
    pub fn seconds_for(&self, left: u64) -> Option<u64> {
        if left == 0 || self.finished < MIN_FINISHED || self.jobs == 0 {
            return None;
        }
        let per_job = self.work.as_secs_f64() / self.jobs as f64;
        let seconds = (per_job * left as f64).ceil();
        // The value is finite and not negative, so the conversion is exact enough.
        Some(seconds as u64)
    }

    /// Drops the oldest batches until the window fits. The newest batch always stays.
    fn trim(&mut self) {
        while self.samples.len() > 1 && (self.jobs > WINDOW_JOBS || self.work > WINDOW_WORK) {
            if let Some(old) = self.samples.pop_front() {
                self.jobs -= old.jobs;
                self.work -= old.work;
            }
        }
    }
}

/// The speed of each kind of job.
#[derive(Debug, Default)]
pub struct Meters {
    by_kind: HashMap<JobKind, Speed>,
    /// The kind of the last batch, which the rest after it belongs to.
    last: Option<JobKind>,
}

impl Meters {
    pub fn record(&mut self, kind: JobKind, jobs: u64, work: Duration) {
        self.by_kind.entry(kind).or_default().record(jobs, work);
        self.last = Some(kind);
    }

    pub fn record_time(&mut self, kind: JobKind, work: Duration) {
        self.by_kind.entry(kind).or_default().record_time(work);
        self.last = Some(kind);
    }

    pub fn add_rest(&mut self, rest: Duration) {
        if let Some(kind) = self.last {
            self.by_kind.entry(kind).or_default().add_rest(rest);
        }
    }

    pub fn finished(&self, kind: JobKind) -> u64 {
        self.by_kind.get(&kind).map_or(0, Speed::finished)
    }

    pub fn seconds_for(&self, kind: JobKind, left: u64) -> Option<u64> {
        self.by_kind.get(&kind).and_then(|s| s.seconds_for(left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn steady_speed_gives_the_time_left() {
        let mut speed = Speed::default();
        for _ in 0..30 {
            speed.record(1, secs(2));
        }
        assert_eq!(speed.seconds_for(10), Some(20));
        assert_eq!(speed.seconds_for(0), None);
    }

    #[test]
    fn nothing_is_estimated_until_twenty_jobs_have_finished() {
        let mut speed = Speed::default();
        for _ in 0..19 {
            speed.record(1, secs(1));
        }
        assert_eq!(speed.seconds_for(100), None);
        speed.record(1, secs(1));
        assert_eq!(speed.seconds_for(100), Some(100));
    }

    #[test]
    fn a_change_of_speed_shows_once_the_old_jobs_leave_the_window() {
        let mut speed = Speed::default();
        for _ in 0..40 {
            speed.record(1, secs(4));
        }
        assert_eq!(speed.seconds_for(100), Some(400));
        for _ in 0..WINDOW_JOBS {
            speed.record(1, secs(1));
        }
        // Only the last 500 jobs count now, all of them at one second each.
        assert_eq!(speed.seconds_for(100), Some(100));
        assert_eq!(speed.finished(), 40 + WINDOW_JOBS);
    }

    #[test]
    fn the_window_is_also_limited_by_work() {
        let mut speed = Speed::default();
        // Ten jobs of a minute each, then fast ones. Five minutes of work is the most the
        // window keeps, so once 300 fast jobs have run, the slow minutes have all left.
        for _ in 0..10 {
            speed.record(1, secs(60));
        }
        for _ in 0..400 {
            speed.record(1, secs(1));
        }
        assert_eq!(speed.seconds_for(10), Some(10));
    }

    #[test]
    fn idle_gaps_are_not_counted_because_only_work_is_recorded() {
        // Two runs of work with a ten minute gap between them: the gap is never passed in.
        let mut with_gap = Speed::default();
        let mut without = Speed::default();
        for _ in 0..20 {
            with_gap.record(1, secs(1));
            without.record(1, secs(1));
        }
        assert_eq!(with_gap.seconds_for(50), without.seconds_for(50));
        assert_eq!(with_gap.seconds_for(50), Some(50));
    }

    #[test]
    fn rest_on_battery_counts_towards_the_speed() {
        let mut speed = Speed::default();
        for _ in 0..20 {
            speed.record(1, secs(1));
            speed.add_rest(secs(3));
        }
        assert_eq!(speed.seconds_for(10), Some(40));
    }

    #[test]
    fn kinds_are_kept_apart() {
        let mut meters = Meters::default();
        for _ in 0..20 {
            meters.record(JobKind::Text, 1, secs(1));
            meters.record(JobKind::Image, 1, secs(10));
        }
        assert_eq!(meters.seconds_for(JobKind::Text, 5), Some(5));
        assert_eq!(meters.seconds_for(JobKind::Image, 5), Some(50));
        assert_eq!(meters.finished(JobKind::Text), 20);
        assert_eq!(meters.seconds_for(JobKind::Image, 0), None);
    }

    #[test]
    fn a_batch_counts_all_its_jobs_and_rest_goes_to_the_last_kind() {
        let mut meters = Meters::default();
        meters.record(JobKind::Text, 16, secs(8));
        meters.record(JobKind::Text, 16, secs(8));
        meters.add_rest(secs(16));
        assert_eq!(meters.finished(JobKind::Text), 32);
        // 32 jobs in 16 seconds of work and 16 of rest: one second each.
        assert_eq!(meters.seconds_for(JobKind::Text, 2), Some(2));
        assert_eq!(meters.seconds_for(JobKind::Image, 2), None);
    }
}
