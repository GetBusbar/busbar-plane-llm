use crate::codec::ir::surface::*;

pub(crate) const CHAT: Route = data(id::CHAT, POST, "/v1/chat/completions");

// The one-shot operations of the OpenAI and Cohere dialects. Each names a model in its body
// (or its multipart form), walks core's pools and opens a unit, exactly as chat does.
pub(crate) const EMBEDDINGS: Route = data(id::EMBEDDINGS, POST, "/v1/embeddings");

pub(crate) const MODERATIONS: Route = data(id::MODERATIONS, POST, "/v1/moderations");

pub(crate) const IMAGES: Route = data(id::IMAGES, POST, "/v1/images/generations");

pub(crate) const TRANSCRIPTIONS: Route = data(id::TRANSCRIPTIONS, POST, "/v1/audio/transcriptions");

pub(crate) const TRANSLATIONS: Route = data(id::TRANSLATIONS, POST, "/v1/audio/translations");

pub(crate) const SPEECH: Route = data(id::SPEECH, POST, "/v1/audio/speech");
