//! Tells an agent that one of its background jobs ended. Reference: `dsh-tool-jobs`
//! (`apply`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use ubume_json::Object;

use super::companion::Companion;
use super::{Agent, Agents};
use crate::jobs::{JobRegistry, JobSnapshot, completion_notice, completion_summary};
use crate::message::{ContentBlock, Message, MessageSource, Role};

/// How often in a row the ends of jobs may start a turn; after that they wait until the person
/// says something.
const MAX_WAKES: u32 = 3;

/// The notices of all agents.
pub struct JobNotices {
    jobs: Arc<JobRegistry>,
    agents: Arc<Agents>,
    /// The turns started for each agent since the person last wrote. Locked inside an agent's
    /// lock, never around it.
    wakes: Mutex<HashMap<String, u32>>,
}

impl JobNotices {
    /// Listens to `jobs` from now on.
    pub fn new(jobs: Arc<JobRegistry>, agents: Arc<Agents>) -> Arc<JobNotices> {
        let notices = Arc::new(JobNotices {
            jobs,
            agents,
            wakes: Mutex::default(),
        });
        let listener: Weak<JobNotices> = Arc::downgrade(&notices);
        notices.jobs.on_done(Arc::new(move |job| {
            if let Some(notices) = listener.upgrade() {
                notices.ended(job);
            }
        }));
        notices
    }

    fn wakes(&self) -> MutexGuard<'_, HashMap<String, u32>> {
        self.wakes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ended(&self, job: &JobSnapshot) {
        let Some(agent) = self.agents.get(&job.owner).filter(|_| !job.reported) else {
            return;
        };
        let mut rest = Object::new();
        rest.insert("summary".into(), completion_summary(job).into());
        let message = Message::new(
            Role::User,
            vec![ContentBlock::text(completion_notice(job))],
            MessageSource::plugin("tool-jobs", Some("notice"), rest),
        );
        let may_wake = || {
            let mut wakes = self.wakes();
            let count = wakes.entry(job.owner.clone()).or_default();
            let may = *count < MAX_WAKES;
            *count += u32::from(may);
            may
        };
        // An agent that is being closed takes no more messages, and needs none.
        let _ = agent.notify(message, may_wake);
    }
}

impl Companion for JobNotices {
    fn claimed(&self, agent: &Arc<Agent>, message: &Message) {
        if message.source == MessageSource::User {
            self.wakes().remove(agent.id());
        }
    }

    fn closed(&self, agent: &Arc<Agent>) {
        self.jobs.close_owner(agent.id());
        self.wakes().remove(agent.id());
    }
}
