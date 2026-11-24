//! ag-ui caller protocol. Only a configured provider can serve the other leg.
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
const NAME: &str = "ag-ui";
static PATH: PoolPath = PoolPath("/v1/ag-ui/", ChatOperation(NAME));
static DECL: ProtocolDecl = caller::declaration(
    &PATH,
    dialect_codec!(NAME),
    |_, p| PATH.claim(p),
    |p| PATH.claim(p),
    false,
);
static ENTRY: DialectEntry = caller::entry::<Stream>(&DECL);
pub(crate) const CALLER: Caller = Caller {
    entry: &ENTRY,
    path: &PATH,
    route: data(32, POST, "/v1/ag-ui/{pool}"),
    headers: &[],
};

#[cfg(test)]
mod tests;
