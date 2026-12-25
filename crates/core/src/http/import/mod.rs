//! Import of saved requests from a curl command or a Postman collection (v2.x JSON).
//!
//! Parsing is pure: no keychain, no store, no I/O. [`parse_curl`] and [`parse_postman`] return
//! an [`Imported`] the interface previews; [`apply`] writes it. A literal credential found in
//! the source (a bearer token, a password, a sensitive header or parameter) never lands in a
//! request: the request holds a `${name}` reference to a secret variable, and the literal stays
//! in the preview's memory until the user confirms it goes to the keychain.

mod apply;
mod curl;
mod names;
mod postman;
#[cfg(test)]
mod tests;

use secrecy::SecretString;

use crate::config::{TreeNode, VariableKind};

pub use apply::{Applied, ApplyOptions, apply, scope_variables};
pub use curl::parse_curl;
pub(crate) use names::is_sensitive_name;
pub use postman::parse_postman;

/// A pasted curl command above this size is refused.
pub const MAX_CURL_BYTES: usize = 256 * 1024;
/// A Postman file above this size is refused (the cap of a Carapace data file).
pub const MAX_POSTMAN_BYTES: usize = 8 * 1024 * 1024;
/// Folders nested deeper than this are skipped.
pub const MAX_FOLDER_DEPTH: usize = 16;
/// The preview lists this many notices; the rest are counted.
pub const MAX_NOTICES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    Empty,
    TooLarge,
    NotCurl,
    NoUrl,
    UnbalancedQuote,
    UnsupportedMethod(String),
    /// The request does not pass the checks of a saved request.
    InvalidRequest,
    NotJson,
    NotPostman,
    UnsupportedVersion,
    TooManyItems,
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "nothing to import",
            Self::TooLarge => "the input is too large",
            Self::NotCurl => "not a curl command",
            Self::NoUrl => "the command has no URL",
            Self::UnbalancedQuote => "a quote is not closed",
            Self::UnsupportedMethod(_) => "unsupported method",
            Self::InvalidRequest => "the request is not valid",
            Self::NotJson => "not valid JSON",
            Self::NotPostman => "not a Postman collection",
            Self::UnsupportedVersion => "unsupported Postman collection version",
            Self::TooManyItems => "too many items",
        })
    }
}

impl std::error::Error for ImportError {}

/// What was left out or needs a look. `detail` is a flag, header, auth type or variable name,
/// never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    PreRequestScript,
    TestScript,
    FileBody,
    FilePart,
    UnsupportedAuth,
    UnsupportedBody,
    /// `-k`: TLS stays verified.
    InsecureTls,
    DynamicVariable,
    IgnoredOption,
    IgnoredHeader,
    MultipleUrls,
    TooDeep,
    UnsupportedMethod,
    InvalidRequest,
    VariableConflict,
    VariableDuplicate,
    VariableDropped,
    PossibleSecretInBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    /// "Folder / Request", empty for the whole import.
    pub place: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarState {
    /// Will be added.
    New,
    /// The scope already has it, same kind: left as it is.
    Exists,
    /// The scope has it as the other kind: left as it is, the requests may not send.
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    Bearer,
    BasicPassword,
    Header,
    Query,
    Form,
    Part,
    Cookie,
    /// A variable of the collection that is secret by type, name or use.
    Variable,
}

/// A variable the import adds. A secret never carries a plain value; `secret` is the literal
/// found in the source, stored only when the user confirms.
#[derive(Debug)]
pub struct ImportedVariable {
    pub name: String,
    pub kind: VariableKind,
    pub value: Option<String>,
    pub secret: Option<SecretString>,
    pub state: VarState,
    /// The request path that first needed it, or empty.
    pub place: String,
    pub source: CredentialSource,
    /// The header, parameter or field the credential came from.
    pub field: String,
}

#[derive(Debug, Default)]
pub struct Imported {
    pub tree: Vec<TreeNode>,
    pub variables: Vec<ImportedVariable>,
    pub notices: Vec<Notice>,
    /// Notices beyond [`MAX_NOTICES`].
    pub notices_more: usize,
    /// Variables the requests use that neither the file nor the scope defines.
    pub undefined: Vec<String>,
    pub requests: usize,
    pub folders: usize,
}

impl Imported {
    /// The literal credentials waiting for the user's yes.
    pub fn credentials(&self) -> impl Iterator<Item = &ImportedVariable> {
        self.variables.iter().filter(|v| {
            v.state == VarState::New && v.kind == VariableKind::Secret && v.secret.is_some()
        })
    }

    pub fn new_variables(&self) -> usize {
        self.variables
            .iter()
            .filter(|v| v.state == VarState::New)
            .count()
    }
}
