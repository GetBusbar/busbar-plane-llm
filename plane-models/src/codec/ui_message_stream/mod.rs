//! ui-message-stream caller protocol. Only a configured provider can serve the other leg.
use crate::codec::ir::{
    caller::{self, Caller, PoolPath},
    chat_handle::ChatOperation,
    proto_codec::DialectEntry,
    protocol::ProtocolDecl,
    surface::{data, POST},
};
mod reader;
mod stream;
use stream::Stream;
const NAME: &str = "ui-message-stream";
static PATH: PoolPath = PoolPath("/v1/ui-message-stream/", ChatOperation(NAME));
static DECL: ProtocolDecl = caller::declaration(
    &PATH,
    dialect_codec!(NAME),
    |_, p| PATH.claim(p),
    |p| PATH.claim(p),
    true,
);
static ENTRY: DialectEntry = caller::entry::<Stream>(&DECL);
pub(crate) const CALLER: Caller = Caller {
    entry: &ENTRY,
    path: &PATH,
    route: data(33, POST, "/v1/ui-message-stream/{pool}"),
    headers: &[("x-vercel-ai-ui-message-stream", "v1")],
};

#[cfg(test)]
mod tests;
