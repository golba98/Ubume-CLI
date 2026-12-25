//! The tools a model is offered.

pub mod browser;
pub mod files;
pub mod goal;
pub mod jobs;
pub mod plan;
pub mod ralph;
pub mod read_image;
pub mod shell;
pub mod skill;
pub mod subagent;
pub mod todo;
pub mod workflow;

use crate::runtime::{Kit, Shared};

/// The tools of this profile. The companions are told of everything in this order.
pub fn kits(shared: &Shared) -> Vec<Kit> {
    vec![
        files::kit(),
        read_image::kit(shared),
        shell::kit(shared),
        todo::kit(),
        plan::kit(shared),
        goal::kit(shared),
        workflow::kit(shared),
        ralph::kit(shared),
        subagent::kit(shared),
        skill::kit(shared),
        jobs::kit(shared),
    ]
}
