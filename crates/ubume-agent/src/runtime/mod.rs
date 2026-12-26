//! What all agents of this process share, and how one is put together. In the harness this is
//! the profile with its plugins.

pub mod child;
mod structured;

use std::sync::{Arc, Weak};

use ubume_core::{Clock, Host};

use crate::agent::approval::LoggedApprover;
use crate::agent::companion::Companion;
use crate::agent::{Agent, AgentParts, Agents, Front, Route, permission};
use crate::config::{ApprovalPolicy, RuntimeConfig};
use crate::context::instructions::Instructions;
use crate::context::prompt::{self, Section, order};
use crate::context::spill::SpillFiles;
use crate::fs::{self, Observations};
use crate::jobs::JobRegistry;
use crate::model::ModelClient;
use crate::sandbox::{Approver, SandboxMode, SandboxPolicy};
use crate::session::{JsonlStore, LiveSession, SessionError};
use crate::tool::{SessionContext, SpillStore, Tool, ToolSet};
use crate::tools;

/// Tools, with what the system prompt says about them and what accompanies the agents that
/// have them.
#[derive(Default)]
pub struct Kit {
    pub tools: Vec<Arc<dyn Tool>>,
    pub sections: Vec<Section>,
    pub companions: Vec<Arc<dyn Companion>>,
    /// Ends the work the tools have left running, and returns when it has ended. Called once,
    /// after Ubume's own sessions have been closed.
    pub close: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Kit {
    /// Tools the system prompt has one section about.
    pub fn new(tools: Vec<Arc<dyn Tool>>, name: &'static str, order: i32, text: &str) -> Kit {
        Kit {
            tools,
            sections: vec![Section {
                name,
                order,
                text: text.to_string(),
            }],
            ..Kit::default()
        }
    }
}

/// What a kit may be made from.
pub struct Shared {
    pub host: Host,
    pub config: RuntimeConfig,
    /// The absolute path of this program, which confines shell commands itself on some
    /// systems.
    pub program: String,
    pub clock: Arc<dyn Clock>,
    pub store: Arc<JsonlStore>,
    pub jobs: Arc<JobRegistry>,
    pub agents: Arc<Agents>,
    /// For tools that start agents. It is there as soon as any agent is.
    pub runtime: Weak<Runtime>,
}

/// What an agent is made of besides its session. [`Runtime::blueprint`] is the one Ubume's
/// sessions get; whoever starts other agents changes a copy of it.
#[derive(Clone)]
pub struct Blueprint {
    pub route: Route,
    pub sandbox: SandboxMode,
    pub approvals: ApprovalPolicy,
    pub tools: ToolSet,
    pub sections: Vec<Section>,
    /// Parts of the runtime context besides those about permissions.
    pub notes: Vec<Section>,
    pub companions: Vec<Arc<dyn Companion>>,
}

/// Whom the agents of this process work for.
pub struct Connections {
    pub front: Arc<dyn Front>,
    /// Asks the person.
    pub person: Arc<dyn Approver>,
    pub model: Arc<dyn ModelClient>,
}

/// The parts every agent is built from.
pub struct Runtime {
    host: Host,
    config: RuntimeConfig,
    connections: Connections,
    clock: Arc<dyn Clock>,
    store: Arc<JsonlStore>,
    spill: Arc<SpillFiles>,
    jobs: Arc<JobRegistry>,
    agents: Arc<Agents>,
    kits: Vec<Kit>,
}

impl Runtime {
    /// `program` is the absolute path of this program.
    pub fn new(
        host: Host,
        config: RuntimeConfig,
        connections: Connections,
        clock: Arc<dyn Clock>,
        program: String,
    ) -> Arc<Runtime> {
        Arc::new_cyclic(|runtime| {
            let shared = Shared {
                program,
                store: Arc::new(JsonlStore::new(&host, &config.home)),
                jobs: Arc::new(JobRegistry::new(Arc::clone(&clock))),
                agents: Arc::default(),
                clock,
                runtime: Weak::clone(runtime),
                host,
                config,
            };
            let kits = tools::kits(&shared);
            Runtime {
                spill: Arc::new(SpillFiles::new(&shared.host)),
                host: shared.host,
                config: shared.config,
                connections,
                clock: shared.clock,
                store: shared.store,
                jobs: shared.jobs,
                agents: shared.agents,
                kits,
            }
        })
    }

    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn store(&self) -> &Arc<JsonlStore> {
        &self.store
    }

    pub fn jobs(&self) -> &Arc<JobRegistry> {
        &self.jobs
    }

    pub fn agents(&self) -> &Arc<Agents> {
        &self.agents
    }

    /// What an agent that talks to the model on `route` is made of.
    pub fn blueprint(&self, route: Route) -> Blueprint {
        let kits = &self.kits;
        let tools = kits.iter().flat_map(|kit| kit.tools.iter().cloned());
        let sections = kits.iter().flat_map(|kit| kit.sections.iter().cloned());
        let companions = kits.iter().flat_map(|kit| kit.companions.iter().cloned());
        let own = [prompt::identity(), prompt::persona(self.config.model.tools)];
        Blueprint {
            route,
            sandbox: self.config.sandbox,
            approvals: self.config.approvals,
            tools: ToolSet::new(tools.collect()),
            sections: own.into_iter().chain(sections).collect(),
            notes: Vec::new(),
            companions: companions.collect(),
        }
    }

    /// Puts an agent together that works on `session`, and makes it known. It rests until it is
    /// sent a message.
    pub fn build(
        &self,
        session: Arc<LiveSession>,
        blueprint: Blueprint,
        resumed: bool,
    ) -> Result<Arc<Agent>, SessionError> {
        let (mode, approvals) =
            permission::settle(&session, blueprint.sandbox, blueprint.approvals)?;
        let header = session.with_log(|log| log.header().clone());
        // The folder of the session, not of this process, is the one it may write in.
        let cwd = header.cwd.unwrap_or_else(|| self.host.cwd.clone());
        let policy = SandboxPolicy {
            mode,
            workspace_root: fs::real_path(&cwd).unwrap_or_else(|_| cwd.clone()),
        };
        let mut notes = vec![
            Section {
                name: "sandbox:policy",
                order: order::SANDBOX_POLICY,
                text: prompt::sandbox_context(&policy),
            },
            Section {
                name: "approval:policy",
                order: order::APPROVAL_POLICY,
                text: prompt::approval_context(approvals),
            },
        ];
        notes.extend(blueprint.notes);
        let person = Arc::clone(&self.connections.person);
        let approver = LoggedApprover::new(Arc::clone(&session), approvals, person);
        let context = SessionContext {
            id: header.id,
            host: self.host.clone(),
            cwd: cwd.clone(),
            policy,
            observations: Observations::default(),
            vision: self.config.model.vision,
            approver: Arc::new(approver),
            log: Arc::clone(&session) as Arc<dyn crate::tool::EventLog>,
            spill: Arc::clone(&self.spill) as Arc<dyn SpillStore>,
        };
        let mut sections = blueprint.sections;
        if blueprint.tools.get("subagent").is_none() {
            sections.retain(|section| section.name != "tool:subagent");
        }
        let agent = Agent::new(AgentParts {
            session,
            context,
            route: blueprint.route,
            model: Arc::clone(&self.connections.model),
            tools: blueprint.tools,
            sections,
            notes,
            instructions: Instructions::new(&self.host, &cwd, &self.config.home),
            companions: blueprint.companions,
            front: Arc::clone(&self.connections.front),
        })?;
        self.agents.insert(&agent);
        agent.announce(resumed);
        Ok(agent)
    }

    /// Stops an agent and everything it started, and returns when it has.
    pub fn dispose(&self, agent: &Arc<Agent>) {
        agent.close();
        self.agents.remove(agent.id());
        if let Err(error) = agent.session().flush() {
            eprintln!("The session {} was not saved: {error}.", agent.id());
        }
    }

    /// Deletes the long results that earlier runs saved and nobody needs any more.
    pub fn sweep_spills(&self) {
        self.spill.sweep(self.clock.now_ms());
    }

    /// Ends what is left of all background work.
    pub fn close(&self) {
        for close in self.kits.iter().filter_map(|kit| kit.close.as_ref()) {
            close();
        }
        self.jobs.close();
    }
}
