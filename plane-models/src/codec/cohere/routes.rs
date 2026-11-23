use crate::codec::ir::surface::*;

pub(crate) const COHERE: Route = data(id::COHERE, POST, "/v2/chat");

pub(crate) const COHERE_EMBED: Route = data(id::COHERE_EMBED, POST, "/v2/embed");

pub(crate) const COHERE_RERANK: Route = data(id::COHERE_RERANK, POST, "/v2/rerank");
