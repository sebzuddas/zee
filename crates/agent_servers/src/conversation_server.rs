use std::rc::Rc;

use acp_thread::AcpThread;
use anyhow::Result;
use gpui::{App, Entity, Global, Task};
use project::{Project, context_server_store::ContextServerConfiguration};

/// What agents call Zee's own server.
pub const CONVERSATION_SERVER_NAME: &str = "zee";

/// An MCP server that is told apart by conversation. The servers in the
/// settings are the same for all conversations of a project.
pub struct ConversationServer {
    pub name: String,
    pub configuration: ContextServerConfiguration,
    /// Learns which conversation has got the server.
    pub opened: ConversationOpened,
}

pub type ConversationOpened = Box<dyn FnOnce(&Entity<AcpThread>, &mut App)>;

type Provider = Rc<dyn Fn(&Entity<Project>, &mut App) -> Option<ConversationServer>>;

struct ConversationServerProvider(Provider);

impl Global for ConversationServerProvider {}

/// Gives every conversation with an external agent one more server.
pub fn provide_conversation_server(
    provide: impl Fn(&Entity<Project>, &mut App) -> Option<ConversationServer> + 'static,
    cx: &mut App,
) {
    cx.set_global(ConversationServerProvider(Rc::new(provide)));
}

pub(crate) fn conversation_server(
    project: &Entity<Project>,
    cx: &mut App,
) -> Option<ConversationServer> {
    let provide = cx.try_global::<ConversationServerProvider>()?.0.clone();
    provide(project, cx)
}

pub(crate) fn when_opened(
    opened: Option<ConversationOpened>,
    conversation: Task<Result<Entity<AcpThread>>>,
    cx: &mut App,
) -> Task<Result<Entity<AcpThread>>> {
    let Some(opened) = opened else {
        return conversation;
    };
    cx.spawn(async move |cx| {
        let conversation = conversation.await?;
        cx.update(|cx| opened(&conversation, cx));
        Ok(conversation)
    })
}
