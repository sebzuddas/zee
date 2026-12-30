//! Work that takes long and that agents let run in the background. All of them
//! share one queue.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use engineering_engine::EngineSession;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, SharedString, Subscription,
    Task, WeakEntity,
};
use project::Project;
use serde_json::Value;
use settings::{Settings as _, SettingsStore};

use crate::{AgentRules, BackgroundDesigns};

/// Results of finished jobs stay for the agents that started them, up to this
/// many.
const FINISHED_JOBS: usize = 50;

struct GlobalJobs(Entity<Jobs>);

impl Global for GlobalJobs {}

pub struct Jobs {
    jobs: Vec<Job>,
    last_id: u64,
    _settings: Subscription,
}

type Work = Box<dyn FnOnce(JobHandle, &mut App) -> Task<JobOutcome>>;

pub struct NewJob {
    pub title: SharedString,
    /// The name of the design in the project.
    pub design: SharedString,
    /// The conversation that it belongs to.
    pub conversation: SharedString,
    pub steps: usize,
    pub project: Entity<Project>,
    pub session: Entity<EngineSession>,
    pub work: Work,
}

pub struct JobOutcome {
    pub result: Value,
    /// Why the work ended early, unless somebody stopped it.
    pub problem: Option<String>,
}

pub struct Job {
    pub id: u64,
    pub title: SharedString,
    pub design: SharedString,
    pub conversation: SharedString,
    pub status: JobStatus,
    pub steps_done: usize,
    pub steps: usize,
    pub result: Option<Value>,
    project: WeakEntity<Project>,
    session: EntityId,
    started: Option<Instant>,
    took: Option<Duration>,
    /// Taken when it starts.
    work: Option<Work>,
    _running: Option<Task<()>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JobStatus {
    Waiting,
    Running,
    /// It ends after the step that it is at.
    Stopping,
    Stopped,
    Done,
    Failed(String),
}

impl JobStatus {
    pub fn is_finished(&self) -> bool {
        !self.is_running() && *self != Self::Waiting
    }

    fn is_running(&self) -> bool {
        matches!(self, Self::Running | Self::Stopping)
    }
}

impl Job {
    pub fn is_of(&self, project: &Entity<Project>) -> bool {
        self.project.entity_id() == project.entity_id()
    }

    /// How long it has run, without the time that it waited.
    pub fn duration(&self, cx: &App) -> Duration {
        let running = || Some(cx.background_executor().now() - self.started?);
        self.took.or_else(running).unwrap_or_default()
    }
}

/// How the work of a job reports to the queue.
pub struct JobHandle {
    id: u64,
    jobs: WeakEntity<Jobs>,
}

impl JobHandle {
    pub fn finish_step(&self, cx: &mut AsyncApp) -> Result<()> {
        self.jobs.update(cx, |jobs, cx| {
            if let Some(job) = jobs.jobs.iter_mut().find(|job| job.id == self.id) {
                job.steps_done += 1;
                cx.notify();
            }
        })
    }

    pub fn is_stopping(&self, cx: &AsyncApp) -> bool {
        let is_running = self.jobs.read_with(cx, |jobs, _| {
            let job = jobs.job(self.id);
            job.is_some_and(|job| job.status == JobStatus::Running)
        });
        !is_running.unwrap_or(false)
    }

    pub fn duration(&self, cx: &AsyncApp) -> Result<Duration> {
        self.jobs.read_with(cx, |jobs, cx| {
            let job = jobs.job(self.id).context("the job is gone")?;
            Ok(job.duration(cx))
        })?
    }
}

impl Jobs {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(jobs) = cx.try_global::<GlobalJobs>() {
            return jobs.0.clone();
        }
        let jobs = cx.new(|cx| Self {
            jobs: Vec::new(),
            last_id: 0,
            _settings: cx.observe_global::<SettingsStore>(Self::start_waiting),
        });
        cx.set_global(GlobalJobs(jobs.clone()));
        jobs
    }

    pub fn iter(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter()
    }

    pub fn job(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|job| job.id == id)
    }

    /// Whether a design has work to come, so that it must stay open.
    pub(crate) fn needs(session: EntityId, cx: &App) -> bool {
        cx.try_global::<GlobalJobs>().is_some_and(|jobs| {
            let mut jobs = jobs.0.read(cx).jobs.iter();
            jobs.any(|job| job.session == session && !job.status.is_finished())
        })
    }

    pub fn add(&mut self, new: NewJob, cx: &mut Context<Self>) -> u64 {
        self.last_id += 1;
        let finished = self.jobs.iter().filter(|job| job.status.is_finished());
        let mut surplus = (finished.count() + 1).saturating_sub(FINISHED_JOBS);
        self.jobs.retain(|job| {
            let is_dropped = surplus > 0 && job.status.is_finished();
            surplus -= usize::from(is_dropped);
            !is_dropped
        });
        self.jobs.push(Job {
            id: self.last_id,
            title: new.title,
            design: new.design,
            conversation: new.conversation,
            status: JobStatus::Waiting,
            steps_done: 0,
            steps: new.steps,
            result: None,
            project: new.project.downgrade(),
            session: new.session.entity_id(),
            started: None,
            took: None,
            work: Some(new.work),
            _running: None,
        });
        self.start_waiting(cx);
        cx.notify();
        self.last_id
    }

    /// Takes a job out of the queue, or lets it end after its current step. An
    /// engine cannot be relied on to give up a command that it has begun.
    pub fn stop(&mut self, id: u64, cx: &mut Context<Self>) -> Result<()> {
        let job = self.jobs.iter_mut().find(|job| job.id == id);
        let job = job.context("There is no such job.")?;
        ensure!(!job.status.is_finished(), "The job has ended already.");
        if job.status == JobStatus::Waiting {
            job.status = JobStatus::Stopped;
            job.work = None;
        } else {
            job.status = JobStatus::Stopping;
        }
        cx.notify();
        Ok(())
    }

    fn start_waiting(&mut self, cx: &mut Context<Self>) {
        let limit = AgentRules::get_global(cx).parallel_jobs();
        loop {
            let running = self.jobs.iter().filter(|job| job.status.is_running());
            let busy: Vec<_> = running.map(|job| job.session).collect();
            if busy.len() >= limit {
                return;
            }
            let background = BackgroundDesigns::global(cx);
            let background = background.read(cx);
            // Two jobs on one design would only wait for each other. A design
            // that the person has in a tab goes first.
            let waiting = self
                .jobs
                .iter_mut()
                .filter(|job| job.status == JobStatus::Waiting && !busy.contains(&job.session));
            let next = waiting.min_by_key(|job| background.has(job.session, cx));
            let Some(job) = next else {
                return;
            };
            let Some(work) = job.work.take() else {
                return;
            };
            job.status = JobStatus::Running;
            job.started = Some(cx.background_executor().now());
            let id = job.id;
            let handle = JobHandle {
                id,
                jobs: cx.weak_entity(),
            };
            let work = work(handle, cx);
            let running = cx.spawn(async move |this, cx| {
                let outcome = work.await;
                if let Err(error) = this.update(cx, |this, cx| this.finish(id, outcome, cx)) {
                    log::debug!("the queue closed before job {id} ended: {error}");
                }
            });
            if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
                job._running = Some(running);
            }
            cx.notify();
        }
    }

    fn finish(&mut self, id: u64, outcome: JobOutcome, cx: &mut Context<Self>) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            job.took = Some(job.duration(cx));
            job.status = match outcome.problem {
                Some(problem) => JobStatus::Failed(problem),
                None if job.steps_done < job.steps => JobStatus::Stopped,
                None => JobStatus::Done,
            };
            job.result = Some(outcome.result);
        }
        self.start_waiting(cx);
        cx.notify();
    }
}
