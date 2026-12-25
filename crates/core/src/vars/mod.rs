mod request;
mod resolve;
mod template;

pub use request::{
    Piece, RequestResolveError, ResolvedBody, ResolvedRequest, ResolvedRequestAuth, ResolvedRow,
    Value, api_key_name, replaces_api_key, request_references, resolve_request,
};
pub use resolve::{
    Layers, Level, Resolution, ResolveError, ResolvedAuth, ResolvedHost, SecretRef,
    resolve_forward, resolve_host,
};
pub use template::{
    MAX_NAME_CHARS, MAX_TEMPLATE_CHARS, Segment, TemplateError, has_references, is_valid_name,
    parse, parse_capped, single_reference,
};
