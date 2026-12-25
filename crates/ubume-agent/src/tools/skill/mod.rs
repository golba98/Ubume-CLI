//! `skill`, the catalog of skills and the skills a person asks for with `/name`. Reference:
//! `dsh-tool-skill`, and `dsh-skill` for the text of a loaded skill.

mod catalog;
mod files;
mod header;

use std::sync::Arc;

use ubume_core::CancelToken;
use ubume_json::{Object, Value};

use super::jobs::tool_schema;
use crate::agent::companion::{Companion, NextStep};
use crate::agent::{Agent, Agents};
use crate::message::{ContentBlock, Message, MessageSource, Role, ToolSchema};
use crate::runtime::{Kit, Shared};
use crate::tool::{Tool, ToolCall, ToolError, ToolOutput};

pub use catalog::{CatalogEntry, entry, invoked_names, message as catalog_message};
pub use files::{Skill, Snapshot, Sources};
pub use header::{Header, is_skill_name, parse as parse_header};

const SCHEMA: &str = r#"{"name":"skill","description":"Load the full instructions for an available skill. Call this with the exact skill name from the session skill catalog before acting on a task that names or clearly matches that skill.","parameters":{"type":"object","properties":{"name":{"type":"string","description":"The exact skill name from the available skills list."}},"required":["name"]}}"#;

struct SkillTool {
    schema: ToolSchema,
    sources: Arc<Sources>,
    agents: Arc<Agents>,
}

/// Tells each agent which skills there are, and adds those its person asks for.
struct SkillCatalog(Arc<Sources>);

pub fn kit(shared: &Shared) -> Kit {
    let sources = Arc::new(Sources::new(&shared.host, &shared.config.home));
    let tool = SkillTool {
        schema: tool_schema(SCHEMA),
        sources: Arc::clone(&sources),
        agents: Arc::clone(&shared.agents),
    };
    Kit {
        tools: vec![Arc::new(tool)],
        companions: vec![Arc::new(SkillCatalog(sources))],
        ..Kit::default()
    }
}

/// The folder a session was started in, as its log says.
fn folder_of(agent: &Agent) -> Option<String> {
    agent.session().with_log(|log| log.header().cwd.clone())
}

/// A loaded skill as the model reads it, the same for the tool and for `/name`.
pub fn render_content(name: &str, directory: Option<&str>, content: &str) -> String {
    let name_attribute = name
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;");
    let resources = match directory {
        Some(path) => format!(
            "Base directory for this skill: {}\nResolve relative paths mentioned by this skill \
             against the base directory before using them. Load referenced resources only as \
             needed.",
            catalog::escape_text(path)
        ),
        None => "Resources for this skill are managed by provider \"filesystem\".\nLoad \
                 referenced resources only as needed."
            .to_string(),
    };
    format!(
        "<skill_content name=\"{name_attribute}\">\n<skill_resources>\n{resources}\n\
         </skill_resources>\n\n<skill_instructions>\n{content}\n</skill_instructions>\n\
         </skill_content>"
    )
}

fn render(skill: &Skill) -> String {
    let header = &skill.header;
    render_content(&header.name, Some(&skill.directory), &header.content)
}

impl Tool for SkillTool {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let name = arguments.get("name").and_then(Value::as_str);
        let name = name.unwrap_or_default();
        if !is_skill_name(name) {
            return Err(ToolError::new(format!("invalid skill name \"{name}\"")));
        }
        let cwd = match self.agents.get(&call.session.id) {
            Some(agent) => folder_of(&agent),
            None => Some(call.session.cwd.clone()),
        };
        let skills = self.sources.snapshot(cwd.as_deref()).skills;
        let Some(skill) = skills.iter().find(|skill| skill.header.name == name) else {
            return Err(ToolError::new(format!(
                "skill \"{name}\" is unknown or no longer available"
            )));
        };
        if !skill.header.model_invocable {
            return Err(ToolError::new(format!(
                "skill \"{name}\" is not available for model invocation"
            )));
        }
        Ok(ToolOutput::text(render(skill)))
    }
}

impl Companion for SkillCatalog {
    /// The two handlers of the reference: the catalog is the inner one, so the skills that were
    /// asked for by name come after it.
    fn prepares(
        &self,
        agent: &Arc<Agent>,
        claimed: &[Message],
        step: &mut NextStep,
        _cancel: &CancelToken,
    ) -> bool {
        let offered = agent.tools().get("skill").is_some();
        let asked = invoked_names(claimed);
        if !offered && asked.is_empty() {
            // The catalog of an agent without the tool is empty.
            list(agent, &[], step);
            return true;
        }
        let snapshot = self.0.snapshot(folder_of(agent).as_deref());
        if !offered {
            list(agent, &[], step);
        } else if snapshot.complete {
            let skills = snapshot.skills.iter();
            let entries: Vec<CatalogEntry> = skills
                .filter(|skill| skill.header.model_invocable)
                .map(|skill| entry(&skill.header.name, &skill.header.description))
                .collect();
            list(agent, &entries, step);
        }
        for name in asked {
            let found = snapshot
                .skills
                .iter()
                .find(|skill| skill.header.name == name);
            let Some(skill) = found.filter(|skill| skill.header.user_invocable) else {
                continue;
            };
            let mut source = Object::new();
            source.insert("kind".into(), "skill-invocation".into());
            source.insert("name".into(), name.as_str().into());
            source.insert("form".into(), "instructions".into());
            step.messages.push(Message::new(
                Role::User,
                vec![ContentBlock::text(render(skill))],
                MessageSource::Other(source),
            ));
        }
        true
    }
}

/// Puts the catalog of `entries` into the step when the model does not have it, and takes out
/// one that would repeat what it has.
fn list(agent: &Agent, entries: &[CatalogEntry], step: &mut NextStep) {
    let (published, seen) = agent.session().with_log(catalog::told);
    let waiting = step.messages.iter().enumerate().find_map(|(at, message)| {
        let entries = catalog::entries_of(&message.source.to_value())?;
        Some((at, entries))
    });
    let remove = |step: &mut NextStep| {
        if let Some((at, _)) = &waiting {
            step.messages.remove(*at);
        }
    };
    if seen.as_deref() == Some(entries) {
        return remove(step);
    }
    if waiting
        .as_ref()
        .is_some_and(|(_, listed)| listed == entries)
    {
        return;
    }
    if !published && entries.is_empty() {
        return remove(step);
    }
    let catalog = catalog_message(entries, published);
    match waiting {
        Some((at, _)) => step.messages[at] = catalog,
        None => step.messages.push(catalog),
    }
}
