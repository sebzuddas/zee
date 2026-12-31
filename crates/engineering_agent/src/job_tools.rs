//! Commands that take long, as jobs in the background.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use context_server::{
    listener::{Caller, McpServerTool, ToolResponse},
    types::ToolAnnotations,
};
use engineering_engine::Author;
use engineering_workbench::{Job, JobHandle, JobOutcome, JobStatus, Jobs, NewJob};
use futures::{FutureExt as _, StreamExt as _, channel::mpsc, select_biased};
use gpui::{App, AsyncApp, Entity, WeakEntity};
use project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AgentServer,
    command_tools::{
        Approved, CommandInput, annotations, approve, find_editable, json_response, outcome,
        run_command,
    },
    holds::HoldCheck,
    tools::conversation,
};

const DEFAULT_TIME_LIMIT: u64 = 10 * 60;
const LONGEST_TIME_LIMIT: u64 = 60 * 60;
/// Agents give up on a tool that does not answer for longer.
const LONGEST_WAIT: u64 = 50;

#[derive(Serialize, JsonSchema)]
pub(crate) struct JobSummary {
    job: u64,
    title: String,
    design: String,
    /// waiting, running, stopping, stopped, done, or failed
    status: &'static str,
    commands_done: usize,
    commands: usize,
    /// How long it has run.
    seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

impl JobSummary {
    fn new(job: &Job, cx: &App) -> Self {
        let (status, problem) = match &job.status {
            JobStatus::Waiting => ("waiting", None),
            JobStatus::Running => ("running", None),
            JobStatus::Stopping => ("stopping", None),
            JobStatus::Stopped => ("stopped", None),
            JobStatus::Done => ("done", None),
            JobStatus::Failed(problem) => ("failed", Some(problem.clone())),
        };
        Self {
            job: job.id,
            title: job.title.to_string(),
            design: job.design.to_string(),
            status,
            commands_done: job.steps_done,
            commands: job.steps,
            seconds: job.duration(cx).as_secs(),
            problem,
        }
    }
}

pub(crate) fn unfinished_jobs(project: &Entity<Project>, cx: &mut App) -> Vec<JobSummary> {
    let jobs = Jobs::global(cx).read(cx).iter();
    jobs.filter(|job| job.is_of(project) && !job.status.is_finished())
        .map(|job| JobSummary::new(job, cx))
        .collect()
}

#[derive(Clone)]
pub(crate) struct StartJob(pub WeakEntity<AgentServer>);

/// Runs commands on an open design in the background and returns at once. Use
/// it for work that takes more than a few seconds, such as routing a board, or
/// to work on several designs at the same time. All agents share one queue, and
/// only a few jobs run at once. Follow it with `job`. The commands are the same
/// as in `run_commands`, with the same questions to the person before it starts.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct StartJobInput {
    /// The design, as `overview` names it.
    design: String,
    commands: Vec<CommandInput>,
    /// No further command starts after this many seconds of running. 600 if it
    /// is missing, and 3600 at most.
    #[serde(default)]
    time_limit: Option<u64>,
}

impl McpServerTool for StartJob {
    type Input = StartJobInput;
    type Output = ();

    const NAME: &'static str = "start_job";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Start Job", false)
    }

    async fn run(
        &self,
        StartJobInput {
            design,
            commands,
            time_limit,
        }: StartJobInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let approved = approve(&self.0, &design, commands, &caller, cx).await?;
        let Author::Agent(request) = &approved.author else {
            anyhow::bail!("only agents start jobs");
        };
        let time_limit = time_limit.unwrap_or(DEFAULT_TIME_LIMIT);
        let time_limit = Duration::from_secs(time_limit.min(LONGEST_TIME_LIMIT));
        let title = match approved.commands.as_slice() {
            [only] => only.command.clone(),
            [first, rest @ ..] => format!("{} and {} more", first.command, rest.len()),
            [] => String::new(),
        };
        let new = NewJob {
            title: title.into(),
            design: design.clone().into(),
            conversation: request.conversation.clone(),
            steps: approved.commands.len(),
            project: approved.project.clone(),
            session: approved.session.clone(),
            work: Box::new(move |handle, cx| {
                cx.spawn(async move |cx| work(approved, design, time_limit, handle, cx).await)
            }),
        };
        let summary = cx.update(|cx| {
            let jobs = Jobs::global(cx);
            let id = jobs.update(cx, |jobs, cx| jobs.add(new, cx));
            let job = jobs.read(cx).job(id).context("The job is gone.")?;
            anyhow::Ok(JobSummary::new(job, cx))
        })?;
        json_response(&summary)
    }
}

async fn work(
    approved: Approved,
    design: String,
    time_limit: Duration,
    handle: JobHandle,
    cx: &mut AsyncApp,
) -> JobOutcome {
    let Approved {
        commands,
        project,
        session,
        author,
        conversation,
    } = approved;
    let holds = HoldCheck::new(&project, &session, cx).await;
    let mut replies = Vec::new();
    let mut problem = None;
    for command in commands {
        if handle.is_stopping(cx) {
            break;
        }
        let may_run = handle.duration(cx).and_then(|duration| {
            ensure!(duration < time_limit, "The job reached its time limit.");
            // The person can close the design in the meantime, or edit its file
            // as text.
            let open = cx.update(|cx| find_editable(&project, &design, cx))?;
            ensure!(open == session, "The design was closed and opened again.");
            Ok(())
        });
        if let Err(error) = may_run {
            problem = Some(error.to_string());
            break;
        }
        let is_stopped = |cx: &AsyncApp| handle.is_stopping(cx);
        let ran = run_command(&session, &author, command, is_stopped, cx).await;
        problem = ran.error.clone();
        replies.push(ran);
        if problem.is_some() {
            break;
        }
        if let Err(error) = handle.finish_step(cx) {
            problem = Some(error.to_string());
            break;
        }
    }
    if let Author::Agent(request) = &author
        && let Err(broken) = holds.finish(&conversation, &session, request, cx).await
    {
        problem = Some(format!("{broken:#}"));
    }
    JobOutcome {
        result: outcome(&replies, &session, cx),
        problem,
    }
}

#[derive(Clone)]
pub(crate) struct ReadJob(pub WeakEntity<AgentServer>);

/// Tells how a background job of yours is doing, and gives its replies once it
/// has ended. It can also wait for the end, or stop the job.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ReadJobInput {
    /// The number that `start_job` gave.
    job: u64,
    /// Wait up to this many seconds for the job to end. 50 at most.
    #[serde(default)]
    wait: u64,
    /// Stop the job. A command that runs already is finished first, and what was
    /// done stays. `undo` takes it back.
    #[serde(default)]
    stop: bool,
}

#[derive(Serialize)]
struct JobReply {
    #[serde(flatten)]
    summary: JobSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
}

impl McpServerTool for ReadJob {
    type Input = ReadJobInput;
    type Output = ();

    const NAME: &'static str = "job";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Job", false)
    }

    async fn run(
        &self,
        ReadJobInput { job, wait, stop }: ReadJobInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let own = conversation(&self.0, &caller, cx)?
            .request(cx)?
            .conversation;
        let jobs = cx.update(Jobs::global);
        let read = |cx: &mut AsyncApp| {
            jobs.read_with(cx, |jobs, cx| {
                let found = jobs.job(job).filter(|job| job.conversation == own);
                let found = found.with_context(|| format!("You have no job {job}."))?;
                anyhow::Ok(JobReply {
                    summary: JobSummary::new(found, cx),
                    result: found.result.clone(),
                })
            })
        };
        read(cx)?;
        if stop {
            jobs.update(cx, |jobs, cx| jobs.stop(job, cx))?;
        }
        let (sender, mut changes) = mpsc::unbounded();
        let _changes = cx.update(|cx| {
            cx.observe(&jobs, move |_, _| {
                if let Err(closed) = sender.unbounded_send(()) {
                    log::debug!("nobody waits for the job any more: {closed}");
                }
            })
        });
        let wait = Duration::from_secs(wait.min(LONGEST_WAIT));
        let mut timeout = cx.background_executor().timer(wait).fuse();
        loop {
            let reply = read(cx)?;
            let is_finished = !matches!(reply.summary.status, "waiting" | "running" | "stopping");
            if is_finished || wait.is_zero() {
                return json_response(&reply);
            }
            select_biased! {
                _ = changes.next() => {}
                _ = timeout => return json_response(&read(cx)?),
            }
        }
    }
}
