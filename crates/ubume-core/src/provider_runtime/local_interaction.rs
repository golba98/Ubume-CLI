//! The interaction mode of a local route, shared by the runtime and its status display so
//! both agree.

use crate::provider_launcher::types::ProviderInteractionMode;

/// The mode a local route runs in: chat when configured so, or when the model is known to
/// lack tools and agent mode was not asked for explicitly; agent otherwise.
pub fn local_interaction_mode(
    configured: Option<ProviderInteractionMode>,
    supports_tools: Option<bool>,
) -> ProviderInteractionMode {
    let chat = configured == Some(ProviderInteractionMode::Chat)
        || (configured != Some(ProviderInteractionMode::Agent) && supports_tools == Some(false));
    if chat {
        ProviderInteractionMode::Chat
    } else {
        ProviderInteractionMode::Agent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProviderInteractionMode::{Agent, Chat};

    #[test]
    fn an_explicit_mode_wins_and_only_a_known_lack_of_tools_means_chat() {
        assert_eq!(local_interaction_mode(Some(Chat), Some(true)), Chat);
        assert_eq!(local_interaction_mode(Some(Agent), Some(false)), Agent);
        assert_eq!(local_interaction_mode(None, Some(false)), Chat);
        assert_eq!(local_interaction_mode(None, None), Agent);
        assert_eq!(local_interaction_mode(None, Some(true)), Agent);
    }
}
